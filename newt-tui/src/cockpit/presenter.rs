//! The presenter: the one writer to the real terminal, and the one reader of
//! the keyboard, for the whole session.
//!
//! # Geometry
//!
//! The screen is `rows` high. The bottom `block_h` rows are the cockpit's:
//! an optional status row (the session's in-progress line — the spinner —
//! plus a `queued` chip), then the ratatui viewport holding the header,
//! palette, editor and tab bar. Everything above `top` is transcript, and it
//! is real scrollback: rows are written with `\r\n` from a known position, so
//! when they push past the bottom the terminal scrolls them into history
//! exactly as a plain `println!` would have.
//!
//! **Measure at startup, resize and terminal handoff.** Once fd 1 is on the pty, a plain
//! `ESC[6n` would go to the pty and its answer would never come — so the viewport is
//! [`Viewport::Fixed`], placed by arithmetic, and the position query happens in
//! [`Presenter::open`] before the capture is installed. After a foreground command the
//! position identifies the end of the child's output. On resize (#3014) terminals
//! disagree on what a grow does to the screen, so the
//! block's new top is MEASURED, by asking the real terminal where its cursor is
//! ([`PtyCapture::query_cursor`] writes the query to the saved terminal handle, not fd 1) and
//! subtracting where the caret sits in the block. No answer means the old guess
//! ([`resize_new_top`]) and no second question. (A grow pins the block to the new bottom either
//! way; the measurement then tells the resize where the OLD block was, so it can erase it.) Two consequences follow and are enforced
//! here rather than remembered:
//! [`ScrollbackSink`] is implemented by hand (ratatui's `insert_before` is a
//! silent no-op on `Fixed`), and autowrap is OFF while the cockpit owns the
//! terminal with every row pre-wrapped to `cols` — so a row is a row, and the
//! block can never be repainted over a wrapped tail.
//!
//! # Threads and stdin
//!
//! Keys are read here, under the arbiter's watcher token, exactly as the
//! turn-time keyboard watcher used to. That is what lets a mid-turn
//! permission prompt keep working unchanged: `PromptWindow` takes stdin, the
//! token is refused, this loop backs off; when the window closes the modal's
//! raw-mode guard has restored cooked mode, so raw mode is re-asserted on the
//! `suspended` false edge.
//!
//! # Who owns Esc
//!
//! Ctrl-C during a turn interrupts, and so does **Esc** — every press is
//! counted and acknowledged on screen (#2010), matching the watcher. This
//! file used to say *"(Esc belongs to
//! vi)"*, and that sentence was the whole of #2005: the classic surface had
//! shipped Esc-interrupt with the same tiers since `lib.rs`'s watcher, and the
//! cockpit deliberately declined to port it, leaving vi the one newt surface
//! where the conventional interrupt key did nothing. vim's own definition of
//! NORMAL-mode Esc, once nothing is pending, is a harmless no-op, so rung 7
//! costs the vi operator nothing they had.
//!
//! The order is a TABLE, not a call chain: `assets/esc_ladder.toml`, resolved
//! by [`Presenter::escapes`]. vi INSERT still owns Esc (it is an editing
//! transition), and so does a half-typed operator or count — that rung is
//! where newt beats codex, which kills the turn on a mid-turn `d` then Esc.

use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossterm::cursor::MoveTo;
use crossterm::event::{Event, KeyEventKind};
use crossterm::style::{
    Attribute, Color as CColor, ResetColor, SetAttribute, SetBackgroundColor, SetForegroundColor,
};
use crossterm::terminal::{Clear, ClearType, EnableLineWrap};
use crossterm::{execute, queue};
use ratatui::backend::{Backend, ClearType as BackendClearType, CrosstermBackend, WindowSize};
use ratatui::buffer::Cell;
use ratatui::layout::Rect;
use ratatui::layout::{Position, Size};
use ratatui::style::Modifier;
use ratatui::text::Line;
use ratatui::{Terminal, TerminalOptions, Viewport};

use super::ansi::{clip_to_width, visible_width, wrap_row, Row, TranscriptStream};
use super::pty::PtyCapture;
use super::session::{Phase, Session, Signal};
use crate::rich_input::{Chrome, EditorOutcome, MountedEditor, RichSurface, ScrollbackSink};
use crate::session_worker::{PanelMode, SurfaceRequest};
use crate::{InputSurface, ReadOutcome};

/// How long the loop sleeps in `poll` when nothing is happening. Bounds the
/// latency of a transcript byte, a keystroke, and a surface request alike.
const IDLE_POLL: Duration = Duration::from_millis(20);
/// The live clock in the header ticks at this cadence when idle (as before).
const CLOCK_TICK: Duration = Duration::from_millis(250);
/// After the session drops its end, keep draining the pty until it has been
/// quiet this long — the last lines it printed may still be in flight.
const DRAIN_QUIET: Duration = Duration::from_millis(120);

/// The real terminal, with autowrap switched off only while the cockpit writes.
///
/// A terminal decides whether to reflow its screen from the autowrap mode in
/// force *at the moment it resizes*. Left off at rest, every shrink truncates
/// the transcript for good (alacritty_terminal-based hosts such as herdr drop
/// the clipped cells), so the view crops smaller with each resize. Off during a
/// write keeps a miscounted glyph from wrapping the bottom-row footer and
/// scrolling the screen. Every write batch here ends in a flush, so fencing on
/// write/flush covers all of them without a per-site toggle.
struct WrapFence<W = File> {
    file: W,
    /// Shared by every clone: the mode belongs to the terminal, not a handle.
    state: Arc<FenceState>,
}

#[derive(Default)]
struct FenceState {
    wrap_off: AtomicBool,
    /// The reader may have borrowed the primary scrollbar column. Keep
    /// autowrap on through the first paint, across every cloned writer,
    /// so a host reflow cannot truncate earlier lines in scrollback.
    reflowing: AtomicBool,
    /// A lent-out modal or panel is writing; keep autowrap off until released.
    held: AtomicBool,
    /// An open frame (#3011): every clone's bytes collect here and reach the
    /// terminal as ONE synchronized write, so no compositor can paint the
    /// half-drawn state between `Hide` and ratatui's `Show`.
    frame: std::sync::Mutex<Option<Vec<u8>>>,
}

const WRAP_OFF: &[u8] = b"\x1b[?7l";
const WRAP_ON: &[u8] = b"\x1b[?7h";
const SYNC_BEGIN: &[u8] = b"\x1b[?2026h";
const SYNC_END: &[u8] = b"\x1b[?2026l";

impl<W: Write> WrapFence<W> {
    fn new(file: W) -> Self {
        Self {
            file,
            state: Arc::default(),
        }
    }

    fn turn_off(&mut self) -> io::Result<()> {
        if !self.state.wrap_off.swap(true, Ordering::Relaxed) {
            self.emit(WRAP_OFF)?;
        }
        Ok(())
    }

    fn frame(&self) -> std::sync::MutexGuard<'_, Option<Vec<u8>>> {
        self.state.frame.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn emit(&mut self, bytes: &[u8]) -> io::Result<()> {
        // Disjoint fields: the lock borrows `state`, the write borrows `file`.
        let mut frame = self.state.frame.lock().unwrap_or_else(|p| p.into_inner());
        match frame.as_mut() {
            Some(frame) => {
                frame.extend_from_slice(bytes);
                Ok(())
            }
            None => self.file.write_all(bytes),
        }
    }

    fn begin_frame(&self) {
        *self.frame() = Some(SYNC_BEGIN.to_vec());
    }

    /// Send the open frame in one write, then flush as any batch would.
    fn end_frame(&mut self) -> io::Result<()> {
        let Some(mut frame) = self.frame().take() else {
            return Ok(());
        };
        frame.extend_from_slice(SYNC_END);
        self.file.write_all(&frame)?;
        self.flush()
    }

    fn hold(&mut self) -> io::Result<()> {
        self.state.held.store(true, Ordering::Relaxed);
        self.turn_off()?;
        self.file.flush()
    }

    fn release(&mut self) -> io::Result<()> {
        self.state.held.store(false, Ordering::Relaxed);
        self.flush()
    }
}

impl WrapFence {
    /// A plain handle for another surface. It writes outside this fence.
    fn try_clone(&self) -> io::Result<File> {
        self.file.try_clone()
    }

    fn fenced_clone(&self) -> io::Result<Self> {
        Ok(Self {
            file: self.file.try_clone()?,
            state: Arc::clone(&self.state),
        })
    }
}

impl<W: Write> Write for WrapFence<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if !self.state.reflowing.load(Ordering::Relaxed) {
            self.turn_off()?;
        }
        if self.frame().is_some() {
            self.emit(buf)?;
            return Ok(buf.len());
        }
        self.file.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.frame().is_some() {
            // Deferred to `end_frame`, which flushes once for the whole frame.
            return Ok(());
        }
        if !self.state.held.load(Ordering::Relaxed)
            && self.state.wrap_off.swap(false, Ordering::Relaxed)
        {
            self.file.write_all(WRAP_ON)?;
        }
        self.file.flush()
    }
}

impl std::os::fd::AsRawFd for WrapFence {
    fn as_raw_fd(&self) -> std::os::fd::RawFd {
        self.file.as_raw_fd()
    }
}

/// The caret ratatui last placed, as `y << 16 | x`, or [`NO_CARET`].
type CaretCell = Arc<std::sync::atomic::AtomicU32>;
const NO_CARET: u32 = u32::MAX;

/// A backend that remembers where ratatui last put the caret (#3014). A resize needs the
/// caret's row to turn the terminal's cursor reply back into the block's top, and ratatui
/// keeps that position private; this is the one place every draw reports it.
struct CaretBackend<W: Write = File> {
    inner: CrosstermBackend<WrapFence<W>>,
    caret: CaretCell,
}

impl<W: Write> Backend for CaretBackend<W> {
    fn draw<'a, I>(&mut self, content: I) -> io::Result<()>
    where
        I: Iterator<Item = (u16, u16, &'a Cell)>,
    {
        self.inner.draw(content)
    }
    fn hide_cursor(&mut self) -> io::Result<()> {
        self.caret.store(NO_CARET, Ordering::Relaxed);
        self.inner.hide_cursor()
    }
    fn show_cursor(&mut self) -> io::Result<()> {
        self.inner.show_cursor()
    }
    fn get_cursor_position(&mut self) -> io::Result<Position> {
        self.inner.get_cursor_position()
    }
    fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> io::Result<()> {
        let position = position.into();
        self.caret.store(
            (u32::from(position.y) << 16) | u32::from(position.x),
            Ordering::Relaxed,
        );
        self.inner.set_cursor_position(position)
    }
    fn clear(&mut self) -> io::Result<()> {
        self.inner.clear()
    }
    fn clear_region(&mut self, clear_type: BackendClearType) -> io::Result<()> {
        self.inner.clear_region(clear_type)
    }
    fn append_lines(&mut self, n: u16) -> io::Result<()> {
        self.inner.append_lines(n)
    }
    fn size(&self) -> io::Result<Size> {
        self.inner.size()
    }
    fn window_size(&mut self) -> io::Result<WindowSize> {
        self.inner.window_size()
    }
    fn flush(&mut self) -> io::Result<()> {
        Backend::flush(&mut self.inner)
    }
}

/// Where the caret was the last time the block was fully drawn, and the geometry that draw
/// had. It answers a resize only while that geometry still holds (#3014).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CaretFrame {
    top: u16,
    block_h: u16,
    cols: u16,
    rows: u16,
    /// The caret's absolute row at that draw.
    y: u16,
    /// The caret's column: a narrower terminal may wrap the caret's own row before it.
    x: u16,
}

/// The screen: the real terminal, and where the block is on it.
///
/// Split from [`Presenter`] so the editor can be handed `&mut Screen` as its
/// [`ScrollbackSink`] while the presenter still borrows the editor.
struct Screen<W: Write = File> {
    /// Declared first so unwinding releases the inspector before the
    /// underlying terminal, its region or its raw-mode guard.
    inspection: Option<session_rows::Inspection>,
    /// A changed reader viewport must be cleared and repainted in one frame.
    inspection_dirty: bool,
    tty: WrapFence<W>,
    term: Terminal<CaretBackend<W>>,
    caret: CaretCell,
    /// The caret at the last complete draw; see [`CaretFrame`].
    caret_frame: Option<CaretFrame>,
    /// Cleared the first time the terminal fails to answer a cursor query, so a terminal
    /// without DSR support pays for one wait, not one per resize.
    can_query_cursor: bool,
    /// The session frame reserves a footer at the bottom through reflow.
    anchor_footer: bool,
    banner: banner::Banner,
    /// Empty rows we inserted just below the banner to anchor the footer.
    /// Consume them with DL before any line feed can archive them.
    padding: u16,
    /// Whole transcript lines temporarily covered by the session window.
    covered: Vec<Row>,
    cols: u16,
    rows: u16,
    /// First row of the block (0-based).
    top: u16,
    /// Rows the block occupies: `status_rows + viewport rows`.
    block_h: u16,
    /// 0 or 1: the row above the viewport carrying the session's in-progress
    /// line and the queued chip.
    status_rows: u16,
    /// The status row is allocated but blank: the status went while the block sat on
    /// the bottom row, and `relayout` kept the block's height rather than slide the
    /// transcript down (#3144). The next `insert_rows` writes over the row.
    status_lingers: bool,
    /// The in-progress line as last fed by the stream.
    status: Row,
    /// Submits made while a turn ran, not yet consumed by a `ReadLine`.
    queued: usize,
    /// **The rows this block owns (#1980).** Replaces nothing — `top` and
    /// `block_h` stay, because the presenter needs them for its own arithmetic
    /// — but they are no longer PRIVATE bookkeeping: every move is reported to
    /// the arbiter, so another surface can no longer be handed these rows.
    region: newt_core::tty::RegionLease,
    /// Painted width of each block row in the last draw, top to bottom. A
    /// resize that narrows the terminal reflows any row wider than the new
    /// width onto extra rows, lifting the old block's top above `top`.
    painted_widths: Vec<usize>,
    /// The last [`TAIL_ROWS`] rows inserted into the transcript, oldest first. A terminal
    /// cannot scroll back down, so this is what [`reveal_bytes`] repaints from.
    tail: VecDeque<Row>,
    /// Rows that have left the front of `tail`: `tail[i]` is row `tail_base + i` of
    /// every row this screen has inserted.
    tail_base: u64,
    pending_view: Option<PendingView>,
    /// Spill excerpts unfolded on the screen; see `presenter_folds.rs`.
    #[cfg(feature = "live-spill")]
    open: Vec<folds_on_screen::OpenFold>,
    /// Absolute transcript rows with genuine session disclosures. Text
    /// printed by an assistant or tool cannot create a click target.
    #[cfg(feature = "live-spill")]
    disclosures: Vec<(u64, super::session::Disclosure)>,
    /// Hover and selection highlights; see `presenter_pointer.rs`.
    #[cfg(feature = "live-spill")]
    pointer: pointer_on_screen::Pointer,
    #[cfg(feature = "live-spill")]
    scrollback: reader::Scrollback,
}

/// Transcript rows kept for [`reveal_bytes`]: more than any screen is tall.
pub(super) const TAIL_ROWS: usize = 512;

/// The block's rows, as the arbiter names them.
fn block_region(top: u16, block_h: u16) -> newt_core::tty::Region {
    newt_core::tty::Region::Rows {
        top,
        height: block_h,
    }
}

/// Erasing from home with ED 0 makes some terminals save the entire screen
/// into scrollback, including the draft. Erase the first line separately.
fn erase_block(buf: &mut Vec<u8>, top: u16, rows: u16) -> io::Result<()> {
    if top == 0 {
        queue!(buf, MoveTo(0, 0), Clear(ClearType::CurrentLine))?;
        if rows > 1 {
            queue!(
                buf,
                MoveTo(0, 1),
                Clear(ClearType::FromCursorDown),
                MoveTo(0, 0)
            )?;
        }
    } else {
        queue!(buf, MoveTo(0, top), Clear(ClearType::FromCursorDown))?;
    }
    Ok(())
}

/// The rows a blocking window holds, bottom-anchored. It is a value the screen hands back
/// only through [`Screen::release_modal`], which clears the panel's rows and reclaims the
/// ones the panel scrolled the transcript out of in one step (#3012).
#[derive(Debug, PartialEq, Eq)]
#[must_use = "release a reservation with Screen::release_modal"]
struct ModalReservation {
    start: u16,
    rows: u16,
    chat_visible: bool,
    /// The first row below the transcript on opening: the block's top when the
    /// panel opened, or `start` if the panel scrolled the transcript up to make room.
    /// Releasing moves the block back here, so the next transcript insert fills the rows
    /// the panel covered instead of leaving them blank in scrollback.
    transcript_end: u16,
    /// First row the review may repaint. Restore history from here
    /// on close, leaving any shell output above Newt untouched.
    redraw_from: Option<u16>,
}

/// The rows a blocking window holds until [`Presenter::finish_modal`] gives them back.
struct ModalRows {
    /// The height asked for; `u16::MAX` for a caller's own alternate screen, which takes it all.
    requested: u16,
    /// Rows reserved under the transcript; `None` in the frame and on the alternate screen.
    reservation: Option<ModalReservation>,
    /// The alternate screen entered for the window. Dropping it leaves, on every exit path.
    alternate: Option<crate::transcript_pager::AltScreenGuard>,
}

struct DecisionHost<'a> {
    presenter: &'a mut Presenter,
    rows: &'a mut ModalRows,
}

impl crate::interaction_view::DialogHost for DecisionHost<'_> {
    fn refit(&mut self, height: u16) -> io::Result<crate::inline_viewport::InlineTerm> {
        self.presenter.resized_window(self.rows, height)
    }

    #[cfg(feature = "live-spill")]
    fn has_history(&self) -> bool {
        self.presenter.screen.scrollback.review_bar().is_some()
    }

    #[cfg(feature = "live-spill")]
    fn scroll_history(&mut self, event: &Event) -> io::Result<bool> {
        self.presenter.screen.review_scroll(event)
    }
}

/// Plan a bottom-anchored reservation of `requested` rows. `transcript_end` is the first row
/// below the transcript before the reservation (the block's top when a panel opens).
fn plan_modal_reservation(
    transcript_end: u16,
    screen_rows: u16,
    requested: u16,
) -> ModalReservation {
    let rows = requested.min(screen_rows);
    let start = screen_rows.saturating_sub(rows);
    ModalReservation {
        start,
        rows,
        chat_visible: false,
        transcript_end: transcript_end.min(start),
        redraw_from: None,
    }
}

/// Where the block's top returns to when a reservation is released: the end of the
/// transcript, clamped so the block still fits.
fn reclaimed_top(reservation: &ModalReservation, block_h: u16, screen_rows: u16) -> u16 {
    reservation
        .transcript_end
        .min(screen_rows.saturating_sub(block_h))
}

/// The bytes that reserve `plan` for a modal over a block at `top`: erase from the block
/// down, scroll the transcript rows the plan covers (`top - plan.start`) into scrollback,
/// and clear the modal's own rows.
fn modal_reserve_bytes(top: u16, screen_rows: u16, plan: &ModalReservation) -> io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    queue!(buf, crossterm::cursor::Hide)?;
    erase_block(&mut buf, top, screen_rows)?;
    let covered_transcript = top.saturating_sub(plan.start);
    if covered_transcript > 0 {
        queue!(buf, MoveTo(0, screen_rows.saturating_sub(1)))?;
        buf.extend(std::iter::repeat_n(b'\n', covered_transcript as usize));
    }
    erase_block(&mut buf, plan.start, screen_rows)?;
    Ok(buf)
}

/// Clear the window's whole reservation, including rows above the editor's
/// fixed viewport, while retaining the transcript above it.
fn modal_cleanup_bytes(start: u16, rows: u16) -> io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    erase_block(&mut buf, start, rows)?;
    Ok(buf)
}

#[path = "presenter_activity.rs"]
mod activity;
#[path = "presenter_banner.rs"]
mod banner;
#[path = "presenter_session_rows.rs"]
mod session_rows;

impl Screen {
    fn terminal_size(&self) -> io::Result<(u16, u16)> {
        use std::os::fd::AsRawFd;
        let mut size: libc::winsize = unsafe { std::mem::zeroed() };
        // fd 1 is the capture PTY; query the saved real terminal instead.
        if unsafe { libc::ioctl(self.tty.as_raw_fd(), libc::TIOCGWINSZ, &mut size) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok((size.ws_col.max(1), size.ws_row.max(1)))
    }
}

impl<W: Write> Screen<W> {
    fn viewport_rect(&self) -> Rect {
        Rect::new(
            0,
            self.top + self.status_rows,
            self.cols,
            self.block_h - self.status_rows,
        )
    }

    /// Output other than a draw has moved, or is about to move, the cursor off the caret: the
    /// last draw's [`CaretFrame`] no longer says where it is, and unchanged geometry does not
    /// either (a full screen scrolls under `insert_rows` with `top` and `block_h` intact).
    /// Only a fresh draw makes the frame trustworthy again (#3014). Every caller also erases
    /// the block or redraws it at once, so its painted rows are gone too: a resize before the
    /// next draw has no block of its own to lift, and lifting by the old one erased transcript
    /// rows (#3041).
    ///
    /// Anything about to change the screen says so here first, so this is also where a hover
    /// or selection highlight is put back (#3474), while its rows are still where it was
    /// painted: scrollback must never receive a highlighted row.
    fn moved_cursor(&mut self) -> io::Result<()> {
        #[cfg(feature = "live-spill")]
        self.unpaint_pointer()?;
        self.forget_caret();
        Ok(())
    }

    /// The caret half of [`Self::moved_cursor`], for a draw that may leave every row where it
    /// is: a highlight on those rows stays.
    fn forget_caret(&mut self) {
        self.caret_frame = None;
        self.painted_widths.clear();
    }

    fn rebuild_term(&mut self) -> io::Result<()> {
        self.moved_cursor()?;
        self.inspection_dirty = false;
        // Fixed viewports can resize their existing backend, including an
        // in-memory writer. resize also clears the new viewport and buffers.
        self.term.resize(self.viewport_rect())
    }

    /// Give the blocking window the composer's rows. Erase the editor first,
    /// then preserve any covered transcript in scrollback. The draft stays in
    /// memory and is painted again only after this window releases input.
    fn reserve_modal_rows(&mut self, requested: u16) -> io::Result<ModalReservation> {
        self.primary()?;
        self.uncover()?;
        #[cfg(feature = "live-spill")]
        self.make_room(requested.min(self.rows))?;
        self.moved_cursor()?;
        let mut plan = plan_modal_reservation(self.top, self.rows, requested);
        self.tty.hold()?;
        // On a bottom-anchored screen, scrolling to open a question makes
        // the displaced rows irretrievable without duplicating native history.
        // Borrow our own rows just as a resized review does. A foreground
        // command or pre-session shell output still needs real scrolling.
        let from = self.review_start();
        if self.anchor_footer && plan.start < self.top && plan.start >= from {
            plan.transcript_end = self.top;
            plan.redraw_from = Some(from);
            self.paint_review_history(from, plan.start)?;
        } else {
            let buf = self.reserve_under_banner(&plan)?;
            self.tty.write_all(&buf)?;
            self.tty.flush()?;
        }
        self.term.clear()?;
        Ok(plan)
    }

    /// Park the cursor on a blocking window's top row. Not [`Self::moved_cursor`]: an inline
    /// reservation has already said so, and the alternate screen keeps the primary cursor
    /// where the last draw left it, which is what a resize measures after (#3056).
    fn place_cursor(&mut self, row: u16) -> io::Result<()> {
        execute!(self.tty, MoveTo(0, row))?;
        self.tty.flush()
    }

    /// Release a panel's rows: clear them, and move the block back to the end of the
    /// transcript so the rows the panel scrolled the transcript out of are reclaimed rather
    /// than left blank in scrollback (#3012). The only way to release a reservation.
    fn release_modal(&mut self, reservation: &ModalReservation) -> io::Result<()> {
        self.moved_cursor()?;
        if reservation.chat_visible {
            return Ok(());
        }
        if let Some(from) = reservation.redraw_from {
            self.paint_review_history(from, reservation.transcript_end)?;
        } else {
            self.tty
                .write_all(&modal_cleanup_bytes(reservation.start, self.rows)?)?;
            self.tty.flush()?;
        }
        if self.anchor_footer {
            self.restore_footer(reservation.transcript_end)?;
        } else if self.reclaim_modal_rows(reservation) {
            self.rebuild_term()?;
        }
        Ok(())
    }

    /// Move the block's top back to where the transcript ended. `true` when it moved.
    fn reclaim_modal_rows(&mut self, reservation: &ModalReservation) -> bool {
        let top = reclaimed_top(reservation, self.block_h, self.rows);
        if top == self.top {
            return false;
        }
        self.top = top;
        // FORCED: the rows were already given back on the terminal.
        self.region.relocate(
            block_region(self.top, self.block_h),
            newt_core::tty::OnCollision::SuspendHolder,
        );
        true
    }

    /// Keep `tail` to its bound, counting the rows that leave it.
    fn trim_tail(&mut self) {
        let excess = self.tail.len().saturating_sub(TAIL_ROWS);
        self.tail.drain(..excess);
        self.tail_base += excess as u64;
        #[cfg(feature = "live-spill")]
        {
            let older = &mut self.scrollback.older;
            let limit = TAIL_ROWS.saturating_sub(self.tail.len());
            older.drain(..older.len().saturating_sub(limit));
            let base = self.tail_base - older.len() as u64;
            self.disclosures.retain(|(at, _)| *at >= base);
            self.scrollback.trim(base);
        }
    }

    fn commit_session(&mut self, session: &mut Session, model: &str) -> io::Result<()> {
        // Capture the ready view before publishing the first summary
        // releases its layout region. Both enter native history together.
        let mut rows = session
            .launch_banner(model)
            .iter()
            .map(|line| Ok(clip_to_width(&line_to_ansi(line)?, usize::from(self.cols))))
            .collect::<io::Result<Vec<Row>>>()?;
        let lines = session.finished_lines();
        if !lines.is_empty() {
            #[cfg(feature = "live-spill")]
            let count = lines.len();
            rows.extend(lines.into_iter().map(String::into_bytes));
            self.insert_rows(rows)?;
            // Inserting output can fold an earlier excerpt. Anchor to
            // the end after the write, even when the tail was trimmed.
            #[cfg(feature = "live-spill")]
            for (index, entry) in session.take_disclosures() {
                if let Some(i) = self.tail.len().checked_sub(count - index) {
                    self.disclosures.push((self.tail_base + i as u64, entry));
                }
            }
            #[cfg(feature = "live-spill")]
            for mut doc in session.take_documents() {
                if let Some(i) = self.tail.len().checked_sub(count - doc.start as usize) {
                    doc.start = self.tail_base + i as u64;
                    self.scrollback.documents.push_back(doc);
                    self.scrollback.invalidate();
                }
            }
        }
        Ok(())
    }

    /// Insert finished rows into the transcript above the block.
    ///
    /// The byte plan is [`render_insert`] (pure, testable); this writes it and
    /// re-seats the block viewport at its new top. All arithmetic, no queries —
    /// see the module docs.
    fn insert_rows(&mut self, rows: Vec<Row>) -> io::Result<()> {
        // Keep a reader on its current page while output arrives. These
        // rows already have their final occurrence IDs. Publish them once
        // when returning to the primary screen, or before any can expire.
        #[cfg(feature = "live-spill")]
        if self.inspection.is_some()
            && self.scrollback.active
            && self.scrollback.pending + rows.len() <= TAIL_ROWS
        {
            self.scrollback.pending += rows.len();
            self.tail.extend(rows);
            self.trim_tail();
            self.scrollback.invalidate();
            return Ok(());
        }
        self.primary()?;
        self.uncover()?;
        self.write_rows(rows, TranscriptWrite::Append)
    }

    fn write_rows(&mut self, rows: Vec<Row>, action: TranscriptWrite) -> io::Result<()> {
        self.moved_cursor()?;
        let cols = self.cols as usize;
        let phys: Vec<Row> = rows.iter().flat_map(|r| wrap_row(r, cols)).collect();
        if phys.is_empty() {
            return Ok(());
        }
        // A report is no longer bounded by one PTY read. Only terminal
        // coordinates saturate. Keep every row and the closing summary.
        let height = u16::try_from(phys.len()).unwrap_or(u16::MAX);
        // An unfolded excerpt these rows would push off the screen is folded first.
        #[cfg(feature = "live-spill")]
        self.make_room(height)?;
        self.tail.extend(rows);
        self.trim_tail();
        // A blank status row left at the block's top (see `relayout`) is free space
        // for these rows: they are written over it, and it is no longer the block's.
        let lingering = self.status_lingers;
        let block_h = self.block_h - u16::from(lingering);
        let mut buf = Vec::new();
        self.release_startup_banner(&mut buf)?;
        let push = height.saturating_sub(self.rows - self.top - block_h);
        let new_top = if matches!(action, TranscriptWrite::Restore) && push == 0 {
            // The draft borrowed these rows. Restore just those cells, like
            // an inline approval, without scrolling or appending a new batch.
            let end = self.top + height;
            buf.extend(reveal_region(&self.tail, self.cols, self.top..end, 0)?);
            end
        } else {
            // A narrower terminal can rewrap a borrowed row past the bottom.
            // Use the ordinary scroll calculation for that overflow.
            let removed = self.consume_padding(&mut buf, self.banner.height(), push)?;
            let (insert, plan) =
                self.banner
                    .insert(self.top - removed, block_h, self.rows, &phys)?;
            buf.extend(insert);
            plan.new_top
        };
        self.tty.write_all(&buf)?;
        self.tty.flush()?;
        if lingering {
            self.block_h = block_h;
            self.status_rows = 0;
            self.status_lingers = false;
        }
        let moved = new_top != self.top;
        self.top = new_top;
        // FORCED: the scroll has already happened on the terminal. See
        // `RegionLease::relocate` — refusing here would not un-scroll it.
        self.region.relocate(
            block_region(self.top, self.block_h),
            newt_core::tty::OnCollision::SuspendHolder,
        );
        if moved {
            self.rebuild_term()?;
        } else {
            self.term.clear()?;
        }
        Ok(())
    }

    /// Change the block's height (the editor grew, the status row appeared…).
    /// Scrolls the transcript up if the taller block would not fit below it, and
    /// slides it back down when a block on the bottom row gets shorter.
    fn relayout(&mut self, editor_rows: u16, status_rows: u16) -> io::Result<()> {
        self.relayout_with_plan(editor_rows, status_rows, 0)
    }

    fn relayout_with_plan(
        &mut self,
        editor_rows: u16,
        status_rows: u16,
        plan_rows: u16,
    ) -> io::Result<()> {
        self.forget_caret();
        let new_h = (editor_rows + status_rows).clamp(1, self.rows.max(1));
        if new_h == self.block_h && status_rows == self.status_rows {
            // The status is back on its row, or nothing changed.
            self.status_lingers &= status_rows == 0;
            return Ok(());
        }
        // #3144: when only the status row goes (a turn ends: the spinner stops) on a
        // block on the bottom row, leave its row blank at the block's top instead of
        // sliding the transcript down. The slide repainted the rows above the block
        // from `tail`, but a terminal never takes scrollback back, so they were
        // already in scrollback and the next scroll added a second copy: a shrink of
        // n rows repeated n rows. The next insert writes over the blank row.
        if status_rows == 0
            && self.status_rows == 1
            && editor_rows == self.block_h - 1
            && self.top + self.block_h == self.rows
        {
            self.status_lingers = true;
            return Ok(());
        }
        // From here the rows move.
        self.uncover()?;
        self.moved_cursor()?;
        self.status_lingers = false;
        #[cfg(feature = "live-spill")]
        self.make_room(new_h.saturating_sub(self.block_h))?;
        // A plan can stay open across turns. Give its rows real space by
        // scrolling the transcript up, leaving the latest reply visible.
        // Only temporary growth such as a taller editor may borrow rows.
        self.cover(new_h.saturating_sub(plan_rows), status_rows);
        let mut buf = Vec::new();
        erase_block(&mut buf, self.top, self.rows)?;
        let held = self.banner.lift(&mut buf, self.top)?;
        if self.top + new_h > self.rows {
            let d = self.top + new_h - self.rows;
            // Delete only blanks we just inserted with ScrollDown. Ordinary
            // bottom-row line feeds would send them into native history.
            let remove = self.consume_padding(&mut buf, 0, d)?;
            if d > remove {
                queue!(buf, MoveTo(0, self.rows.saturating_sub(1)))?;
                buf.extend(std::iter::repeat_n(b'\n', usize::from(d - remove)));
            }
            self.top = self.rows - new_h;
        } else if new_h < self.block_h && self.top + self.block_h == self.rows {
            // A block on the bottom row stays there when it gets shorter (the palette
            // closed, the editor emptied): slide the transcript down onto the rows it gave
            // up. Left where it was, the prompt sat mid-screen over blank rows.
            let d = self.block_h - new_h;
            queue!(buf, crossterm::terminal::ScrollDown(d))?;
            if self.anchor_footer {
                self.padding += d;
            }
            self.clip_visible(self.top.saturating_sub(held));
            self.top += d;
            if !self.anchor_footer {
                buf.extend(reveal_bytes(&self.tail, self.cols, self.top, self.top - d)?);
            }
        }
        self.banner.restore(&mut buf, held.min(self.top))?;
        self.tty.write_all(&buf)?;
        self.tty.flush()?;
        self.block_h = new_h;
        // FORCED: a relayout is a redraw of a block that has already changed
        // height.
        self.region.relocate(
            block_region(self.top, self.block_h),
            newt_core::tty::OnCollision::SuspendHolder,
        );
        self.status_rows = status_rows;
        self.rebuild_term()?;
        Ok(())
    }

    /// The terminal changed size: a grow pins the block to the new bottom
    /// ([`resize_new_top`]); otherwise it stays where the content ends while it
    /// still fits. The transcript above is the terminal's to reflow.
    fn resize(
        &mut self,
        cols: u16,
        rows: u16,
        editor_rows: u16,
        status_rows: u16,
        measured_top: Option<u16>,
    ) -> io::Result<()> {
        if self.inspection.is_some() {
            return self.fit_inspection(cols.max(1), rows.max(1), editor_rows, status_rows);
        }
        #[cfg(feature = "live-spill")]
        {
            self.scrollback.resize();
            if cols != self.cols {
                self.scrollback.prior_targets.clear();
            }
        }
        // The terminal has reflowed every row already: a highlight cannot be put back where
        // it was painted, and repainting by the old geometry would scribble on the new one.
        #[cfg(feature = "live-spill")]
        self.forget_pointer();
        // Narrowing reflows any old block row wider than the new terminal onto extra rows.
        let growth = |widths: &[usize]| {
            if cols.max(1) < self.cols {
                reflow_growth(widths, cols.max(1))
            } else {
                0
            }
        };
        // Where the block WAS, once the terminal has had its say. Measured (#3014): the
        // reply already includes where the reflow put the block, so only rows reflowed
        // BEFORE the caret (the rows above it, and its own row's text left of it) are still
        // unaccounted for; erasing a further `growth` rows up would eat transcript.
        // Unmeasured: the painted block kept its bottom row (the new last row, if the screen
        // got shorter) and its reflow grew it upward, as tmux and libghostty-vt both do. The
        // erase and the new block start at its top; putting the block back at the old top left
        // the lifted rows blank above the prompt (#3041).
        let measured_top = measured_top.and_then(|top| {
            // A parked primary has no painted editor to reflow. Its cursor
            // already marks the first free row below the transcript.
            let Some(frame) = self.caret_frame else {
                return Some(top);
            };
            let row = usize::from(frame.y.saturating_sub(frame.top)).min(self.painted_widths.len());
            let own = caret_row_wrap(
                frame.x,
                self.painted_widths.get(row).copied().unwrap_or(0),
                cols,
            )?;
            Some(top.saturating_sub(growth(&self.painted_widths[..row]).saturating_add(own)))
        });
        let painted = self.painted_widths.len() as u16;
        let old_top = measured_top.unwrap_or_else(|| {
            // An erased session block leaves its cursor on the first
            // free row. A shorter terminal keeps that cursor on screen,
            // at most on its last row. A one-past-the-end estimate would
            // skip the lift below and wipe the last transcript rows.
            if self.anchor_footer && painted == 0 {
                return self.top.min(rows.saturating_sub(1));
            }
            (self.top.saturating_add(painted))
                .min(rows.max(1))
                .saturating_sub(painted.saturating_add(growth(&self.painted_widths)))
        });
        let mut buf = Vec::new();
        // Before the first prompt the reader parked the entire header and
        // spacer. Anything above the restored cursor came from scrollback.
        let pulled = self.anchor_footer && self.top == 0 && old_top > 0;
        let header = self.banner.height();
        if self.banner.height() > 0 || self.padding > 0 || pulled {
            erase_block(&mut buf, old_top, rows.max(1))?;
            self.detach_resized_banner(&mut buf, cols.max(1), rows.max(1), old_top)?;
        }
        let (old_cols, old_rows) = (self.cols, self.rows);
        self.cols = cols.max(1);
        self.rows = rows.max(1);
        let new_h = (editor_rows + status_rows).clamp(1, self.rows);
        self.block_h = new_h;
        self.status_rows = status_rows;
        self.status_lingers = false;
        self.top = if self.anchor_footer {
            self.rows.saturating_sub(new_h)
        } else {
            resize_new_top(old_top, old_rows, self.rows, new_h)
        };
        self.caret_frame = None;
        // FORCED: the TERMINAL resized; the block's new position is a
        // consequence, not a request.
        self.region.relocate(
            block_region(self.top, self.block_h),
            newt_core::tty::OnCollision::SuspendHolder,
        );
        // Erase from the topmost of the OLD and new block tops, not just the new
        // one (#4). Whichever top is higher, nothing but block chrome sits below
        // it (the block never moves past its own old or new position), so this
        // wipes every stale status/editor row without losing transcript.
        //
        // A block that no longer fits where the terminal left it moves UP, and the rows
        // it moves onto are transcript, not chrome: tmux shrinks by keeping the caret's
        // row on screen, which leaves a block with a row under the caret one row too
        // low. Erasing from the new top deleted the last transcript row. Erase the old
        // block only and scroll the screen up by the difference, as `relayout` does for
        // a block that grew.
        let lift = if old_top < self.rows {
            old_top.saturating_sub(self.top)
        } else {
            0
        };
        let erase_from = if lift > 0 {
            old_top
        } else {
            resize_erase_from(old_top, self.top, self.rows)
        };
        erase_block(&mut buf, erase_from, self.rows)?;
        if lift > 0 {
            let removed = self.consume_padding(&mut buf, 0, lift)?;
            queue!(buf, MoveTo(0, self.rows.saturating_sub(1)))?;
            buf.extend(std::iter::repeat_n(b'\n', usize::from(lift - removed)));
        }
        // A block that moved DOWN left blank rows between the transcript and itself.
        // Slide the transcript down onto them, so the blanks sit at the top of the screen
        // instead. A later shrink scrolls the top rows away: with the gap under the
        // transcript that was transcript, one row per row shrunk, until a drag of the pane
        // edge down and back left the screen empty above the prompt. Every row from
        // `erase_from` down is blank by now, so the rows this pushes off the bottom are too.
        let gap = self.top.saturating_sub(old_top);
        if gap > 0 {
            queue!(buf, crossterm::terminal::ScrollDown(gap))?;
            let shown = old_top.saturating_sub(self.padding);
            if self.anchor_footer {
                // Detaching the banner preserved the old spacer. The
                // shorter draft adds rows to it on this same resize.
                self.padding = self.padding.saturating_add(gap).min(self.top);
            }
            // A guessed position can count shell rows the terminal returned
            // as ours, so only a measured one may lead to a repaint.
            let revealed =
                measured_top.is_some() && self.reveal_grown(&mut buf, shown, header, old_cols)?;
            if !revealed {
                self.clip_visible(old_top);
            }
            if !self.anchor_footer {
                buf.extend(reveal_bytes(&self.tail, self.cols, self.top, old_top)?);
            }
        }
        self.tty.write_all(&buf)?;
        self.tty.flush()?;
        self.rebuild_term()?;
        // The terminal has moved the rows; an unfolded excerpt goes back to its
        // committed form rather than be scrolled by a model that may be off.
        #[cfg(feature = "live-spill")]
        self.fold_all()?;
        if !self.covered.is_empty() {
            self.uncover()?;
            self.relayout(editor_rows, status_rows)?;
        }
        Ok(())
    }

    /// Leave the terminal as a plain shell expects it: block erased, cursor
    /// at the block's top-left, wrap and cooked mode restored.
    fn shutdown(&mut self, trailing: &[u8]) -> io::Result<()> {
        self.primary()?;
        self.uncover()?;
        #[cfg(feature = "live-spill")]
        self.fold_all()?;
        self.moved_cursor()?;
        let mut buf = Vec::new();
        let removed = self.park_header(&mut buf)?;
        self.top -= removed;
        erase_block(&mut buf, self.top, self.rows)?;
        if !trailing.is_empty() {
            buf.extend_from_slice(trailing);
            buf.extend_from_slice(b"\x1b[0m\r\n");
        }
        queue!(
            buf,
            EnableLineWrap,
            crossterm::event::DisableBracketedPaste,
            crossterm::cursor::Show
        )?;
        self.tty.write_all(&buf)?;
        self.tty.flush()?;
        // Raw mode is NOT released here. The session guard's doc already says
        // "the MODES are this guard's job"; disabling here as well restored
        // crossterm's global early, while the capture was still installed, and
        // then the guard restored again. One owner, one restore (#1925).
        Ok(())
    }
}

impl<W: Write> Screen<W> {
    /// Paint the block as one frame (#3011): status row and viewport reach the
    /// terminal in a single synchronized write, sent even if drawing failed.
    fn draw(
        &mut self,
        editor: &MountedEditor,
        chrome: Chrome<'_>,
        chat_inactive: bool,
        session: Option<(&Session, bool)>,
    ) -> io::Result<()> {
        self.tty.begin_frame();
        let drawn = self.draw_frame(editor, chrome, chat_inactive, session);
        let sent = self.tty.end_frame();
        drawn.and(sent)
    }

    /// The status row (raw, clipped, with the queued chip at the right edge),
    /// then the ratatui viewport.
    fn draw_frame(
        &mut self,
        editor: &MountedEditor,
        chrome: Chrome<'_>,
        chat_inactive: bool,
        session: Option<(&Session, bool)>,
    ) -> io::Result<()> {
        if self.inspection_dirty {
            // The history painter already replaces every row above the editor.
            #[cfg(feature = "live-spill")]
            let needs_erase = !self.scrollback.active;
            #[cfg(not(feature = "live-spill"))]
            let needs_erase = true;
            if needs_erase {
                let mut bytes = Vec::new();
                erase_block(&mut bytes, 0, self.rows)?;
                self.tty.write_all(&bytes)?;
            }
            self.rebuild_term()?;
        }
        let mut widths = Vec::with_capacity(self.block_h as usize);
        if let Some((session, working)) = session {
            self.paint_banner(session, chrome.model, working)?;
            #[cfg(feature = "live-spill")]
            self.paint_scrollback(session, chrome.model, working)?;
        }
        if self.status_rows == 1 {
            let cols = self.cols as usize;
            let chip = queue_chip(self.queued, cols);
            let chip_w = newt_core::tty::str_width(&chip);
            let avail = cols.saturating_sub(chip_w + 1);
            let status = clip_to_width(&self.status, avail);
            widths.push(if chip.is_empty() {
                visible_width(&status)
            } else {
                cols
            });
            let mut buf = Vec::new();
            // Hidden across the two writes; ratatui's own draw shows it again
            // at the editor's caret, so it never flickers to the status row.
            queue!(buf, crossterm::cursor::Hide, MoveTo(0, self.top))?;
            buf.extend_from_slice(&status);
            queue!(
                buf,
                SetAttribute(Attribute::Reset),
                ResetColor,
                Clear(ClearType::UntilNewLine)
            )?;
            if !chip.is_empty() {
                let x = (cols - chip_w) as u16;
                queue!(
                    buf,
                    MoveTo(x, self.top),
                    SetForegroundColor(CColor::DarkGrey),
                    crossterm::style::Print(chip),
                    ResetColor
                )?;
            }
            self.tty.write_all(&buf)?;
            self.tty.flush()?;
        }
        self.caret.store(NO_CARET, Ordering::Relaxed);
        let frame = self.term.draw(|f| {
            if let Some((session, working)) = session {
                if let Some(area) = session.paint(f, chrome.model, working) {
                    editor.draw_in(f, area, chrome, chat_inactive || session.inspecting());
                }
            } else {
                editor.draw(f, chrome, chat_inactive);
            }
        })?;
        let area = frame.area;
        // While the editor has no caret, anchor the terminal at the top
        // of the inspector. tmux preserves that row through a shrink. A
        // cursor left near the bottom would push live detail into history.
        let placed = if session.is_some_and(|(s, _)| s.inspecting() || s.starting()) {
            queue!(self.tty, crossterm::cursor::Hide, MoveTo(0, self.top))?;
            u32::from(self.top) << 16
        } else {
            self.caret.load(Ordering::Relaxed)
        };
        self.caret_frame = (placed != NO_CARET).then_some(CaretFrame {
            top: self.top,
            block_h: self.block_h,
            cols: self.cols,
            rows: self.rows,
            y: (placed >> 16) as u16,
            x: (placed & 0xFFFF) as u16,
        });
        let colors = !crossterm::style::Colored::ansi_color_disabled_memoized();
        widths.extend((area.top()..area.bottom()).map(|y| {
            (area.left()..area.right())
                .rev()
                .find(|&x| reflows(&frame.buffer[(x, y)], colors))
                .map_or(0, |x| usize::from(x - area.left()) + 1)
        }));
        self.painted_widths = widths;
        Ok(())
    }
}

impl ScrollbackSink for Screen {
    fn defers_submission(&self) -> bool {
        self.anchor_footer
    }

    fn insert(&mut self, lines: Vec<Line<'static>>) -> io::Result<()> {
        let rows = lines
            .iter()
            .map(line_to_ansi)
            .collect::<io::Result<Vec<_>>>()?;
        self.insert_rows(rows)
    }
}

/// The queued count shares the status line during terminal resize.
fn queue_chip(queued: usize, cols: usize) -> String {
    if queued == 0 || cols == 0 {
        return String::new();
    }
    let full = format!(" ⏎ queued: {queued}");
    if newt_core::tty::str_width(&full) <= cols {
        return full;
    }
    let compact = format!("+{queued}");
    if compact.len() <= cols {
        compact
    } else {
        "+".into()
    }
}

enum TranscriptWrite {
    Append,
    Restore,
}

/// Where the block goes after `k` physical rows are inserted at `top`.
#[derive(Debug, PartialEq, Eq)]
struct InsertPlan {
    /// Newlines to emit at the bottom row after the rows, so the last row
    /// ends up just above the block.
    extra_scroll: u16,
    new_top: u16,
}

/// Build the exact byte sequence that lays `phys` finished rows into the
/// transcript above a block at `top`, plus where the block lands. Pure so the
/// scroll bytes can be pinned without a terminal.
///
/// **Rows are separated by `\r\n`, never terminated by one (#2).** A trailing
/// `\r\n` after the last row, once that row already sits on the bottom line,
/// costs one extra bottom-row scroll — which pushes the just-written rows up
/// and opens a blank gap between the transcript and the block. The block is
/// repositioned solely by `plan.extra_scroll` line feeds at the bottom row, and
/// [`plan_insert`] already accounts for the writing that happens without that
/// stray terminator.
fn render_insert(
    top: u16,
    block_h: u16,
    rows: u16,
    phys: &[Row],
) -> io::Result<(Vec<u8>, InsertPlan)> {
    let k = u16::try_from(phys.len()).unwrap_or(u16::MAX);
    let plan = plan_insert(top, block_h, rows, k);
    let mut buf = Vec::with_capacity(phys.iter().map(Vec::len).sum::<usize>() + 64);
    erase_block(&mut buf, top, rows)?;
    for (i, row) in phys.iter().enumerate() {
        if i > 0 {
            // Between rows, not after the last one.
            buf.extend_from_slice(b"\r\n");
        }
        buf.extend_from_slice(row);
        // A reset per row: styling from the transcript must never leak into the
        // next row, into a scrolled-in blank line, or into the block.
        buf.extend_from_slice(b"\x1b[0m");
    }
    if plan.extra_scroll > 0 {
        queue!(buf, MoveTo(0, rows.saturating_sub(1)))?;
        buf.extend(std::iter::repeat_n(b'\n', plan.extra_scroll as usize));
    }
    Ok((buf, plan))
}

/// Emit the mode restores `open` must undo — line wrap back on, bracketed
/// paste off, cursor shown — to `w`. Split from [`restore_terminal_modes`] so
/// the exact sequence is unit-testable against a buffer (`io::stdout` is
/// captured by the test harness and cannot be read back).
fn write_mode_restores(w: &mut impl io::Write) -> io::Result<()> {
    // Queue into an owned buffer (the exact idiom `Screen::shutdown` uses),
    // then write it — so this composes over any `Write`, `io::stdout()` or a
    // test's `Vec`, without depending on the macro's reborrow of a `&mut`.
    let mut buf = Vec::new();
    queue!(
        buf,
        EnableLineWrap,
        crossterm::event::DisableBracketedPaste,
        crossterm::cursor::Show
    )?;
    w.write_all(&buf)
}

/// Put the terminal modes `open` took back: raw mode off, then the sequence
/// above written to `io::stdout()` — the real terminal once the capture has
/// dropped. This is the body of the session's [`RestoreOnDrop`] guard, named so
/// it has one definition the guard and the test share. Errors are swallowed:
/// a Drop path cannot propagate, and a best-effort restore beats none.
fn restore_terminal_modes() {
    // Escape sequences ONLY. Raw mode is the `_raw: RawModeGuard` field's, and
    // it is declared after this guard so it restores AFTER these — see that
    // field's doc for why the order matters.
    let _ = write_mode_restores(&mut io::stdout());
}

/// Where the block moves to on a resize event (#2441, #2632, #3014).
///
/// **A terminal that GROWS pins the block to the new bottom** (maintainer decision on
/// #3014 item 2). Terminals disagree on what a grow does to the transcript (some add rows
/// below it, some pull it down), but the prompt stays where the operator's eyes and the
/// keyboard are, the bottom row. The rows a bottom-adding terminal leaves blank above it
/// are moved to the top of the screen by `resize`, which slides the transcript down with
/// the block. This reverses the #2632 "stay under the content" rule for grows only.
///
/// Every other resize (same size, or a shrink) leaves the transcript where it was, so
/// `old_top` is still ground truth there. Move the block only when it no longer fits at
/// `old_top`, and bottom-anchor it then.
fn resize_new_top(old_top: u16, old_rows: u16, new_rows: u16, new_h: u16) -> u16 {
    if new_rows <= old_rows && old_top.saturating_add(new_h) <= new_rows {
        old_top
    } else {
        new_rows.saturating_sub(new_h)
    }
}

/// The block's top, from the row the terminal says its cursor is on and where the caret sits
/// inside the block (`caret_offset` rows below the top). `None` when the reply is above the
/// caret's own offset (a reply that cannot be this block's).
fn block_top_from_reply(cursor_row: u16, caret_offset: u16) -> Option<u16> {
    cursor_row.checked_sub(caret_offset)
}

/// How many rows further down a terminal `cols` wide reflows a caret at column `x` of a row
/// whose text is `width` wide: the caret travels with the text left of it. `None` when the
/// caret sits past the text and past the new width, where terminals disagree.
fn caret_row_wrap(x: u16, width: usize, cols: u16) -> Option<u16> {
    let cols = cols.max(1);
    if x < cols {
        Some(0)
    } else if usize::from(x) < width {
        Some(x / cols)
    } else {
        None
    }
}

/// Most recent physical rows, newest first. One tool call can wrap over
/// more lines than the entire visible transcript.
fn visible_tail(tail: &VecDeque<Row>, cols: u16, top: u16) -> impl Iterator<Item = Row> + '_ {
    tail.iter()
        .rev()
        .flat_map(move |row| wrap_row(row, usize::from(cols)).into_iter().rev())
        .take(usize::from(top))
}

/// The bytes that fill the rows a slide down left blank at the top of the screen.
///
/// `shown` transcript rows were above the block before the slide, and `top` rows are
/// above it now. A terminal moves rows into its scrollback and never back, so the rows
/// a shrink (or an opening menu) scrolled away are repainted from `tail`: its last `top`
/// rows, ending on the row above the block. Empty when `tail` holds no more than was
/// already on screen, so rows this screen did not write (the shell's, before the
/// session) are never painted over. The repainted rows are in scrollback as well.
fn reveal_bytes(tail: &VecDeque<Row>, cols: u16, top: u16, shown: u16) -> io::Result<Vec<u8>> {
    reveal_region(tail, cols, 0..top, shown)
}

fn reveal_region(
    tail: &VecDeque<Row>,
    cols: u16,
    region: std::ops::Range<u16>,
    shown: u16,
) -> io::Result<Vec<u8>> {
    let top = region.end;
    let phys: Vec<Row> = visible_tail(tail, cols, top.saturating_sub(region.start)).collect();
    let mut buf = Vec::new();
    if phys.len() <= usize::from(shown) {
        return Ok(buf);
    }
    for (above, row) in (1u16..).zip(&phys) {
        queue!(buf, MoveTo(0, top - above), Clear(ClearType::CurrentLine))?;
        buf.extend_from_slice(row);
        buf.extend_from_slice(b"\x1b[0m");
    }
    Ok(buf)
}

/// The row `resize` clears downward from so the OLD cockpit region cannot
/// survive above the new block (#4). The block may now stay put instead of
/// re-anchoring to the bottom (#2632), so the topmost of the two tops is what
/// covers both regions, not a shared bottom anchor; clamped into the
/// (possibly smaller) new screen.
fn resize_erase_from(old_top: u16, new_top: u16, rows: u16) -> u16 {
    old_top.min(new_top).min(rows.saturating_sub(1))
}

/// Tmux reflows a styled space, but discards unstyled trailing blanks.
/// Crossterm can suppress colors while still writing bold and reverse.
fn reflows(cell: &Cell, colors: bool) -> bool {
    cell.symbol() != " " || !cell.modifier.is_empty() || (colors && *cell != Cell::EMPTY)
}

/// How many rows the old block grows by when a terminal reflows it at `cols`:
/// each row `w` wide now takes `ceil(w / cols)` rows instead of one.
fn reflow_growth(widths: &[usize], cols: u16) -> u16 {
    let cols = usize::from(cols.max(1));
    let extra: usize = widths
        .iter()
        .map(|w| w.div_ceil(cols).saturating_sub(1))
        .sum();
    u16::try_from(extra).unwrap_or(u16::MAX)
}

/// Pure geometry — the part of `insert_rows` that must be exactly right and
/// can be pinned without a terminal.
///
/// Rows are written from `top` as `\r\n`-separated lines; a `\r\n` issued while
/// on the last screen row scrolls by one. Afterwards the last written row sits
/// at `min(top+k-1, rows-1)`; the block wants to start right after it, but no
/// lower than `rows - block_h`, so whatever overshoot there is becomes extra
/// scroll.
fn plan_insert(top: u16, block_h: u16, rows: u16, k: u16) -> InsertPlan {
    let last_row = (top as u32 + k as u32 - 1).min(rows.saturating_sub(1) as u32) as u16;
    let floor = rows.saturating_sub(block_h);
    let after = last_row + 1;
    if after > floor {
        InsertPlan {
            extra_scroll: after - floor,
            new_top: floor,
        }
    } else {
        InsertPlan {
            extra_scroll: 0,
            new_top: after,
        }
    }
}

/// A ratatui line as raw ANSI: the echoed `[stamp]` / `› body` / note rows
/// the editor commits. Foreground colour, bold and dim are all these use.
pub(super) fn line_to_ansi(line: &Line<'_>) -> io::Result<Row> {
    let mut out = Vec::new();
    for span in &line.spans {
        if let Some(fg) = span.style.fg {
            queue!(out, SetForegroundColor(CColor::from(fg)))?;
        }
        if let Some(bg) = span.style.bg {
            queue!(out, SetBackgroundColor(CColor::from(bg)))?;
        }
        if span.style.add_modifier.contains(Modifier::BOLD) {
            queue!(out, SetAttribute(Attribute::Bold))?;
        }
        if span.style.add_modifier.contains(Modifier::DIM) {
            queue!(out, SetAttribute(Attribute::Dim))?;
        }
        out.extend_from_slice(span.content.as_bytes());
        queue!(out, SetAttribute(Attribute::Reset), ResetColor)?;
    }
    Ok(out)
}

/// A turn in flight: the flag the session races its work against.
struct Turn {
    cancel: Arc<AtomicBool>,
}

/// One read of what the session has printed, waiting up to `wait_ms` for
/// it: `None` when nothing came, `Some(0)` once nothing more can come (the
/// pty hung up or is in error).
fn read_ready(capture: &PtyCapture, buf: &mut [u8], wait_ms: i32) -> io::Result<Option<usize>> {
    let mut pfd = libc::pollfd {
        fd: capture.master_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: poll on one descriptor we own.
    let ready = unsafe { libc::poll(&mut pfd, 1, wait_ms) };
    if ready <= 0 {
        return Ok(None);
    }
    if pfd.revents & libc::POLLIN == 0 {
        return Ok(Some(0));
    }
    capture.read_available(buf).map(Some)
}

/// Most bytes [`hold_until`] keeps while a view is open. Past it the session
/// waits for the view to close, as it did before anything was held.
const HELD_MAX: usize = 4 * 1024 * 1024;

/// What the session prints while a view owns the terminal, read into a hold
/// until `stop` is set, and then whatever is ready. It waits for output a
/// moment at a time, so the stop is seen.
fn hold_until(capture: &PtyCapture, stop: &AtomicBool) -> Vec<u8> {
    let wait_ms = i32::try_from(IDLE_POLL.as_millis()).unwrap_or(20);
    let mut held = Vec::new();
    let mut buf = [0u8; 8192];
    while held.len() < HELD_MAX {
        let stopped = stop.load(Ordering::Acquire);
        match read_ready(capture, &mut buf, if stopped { 0 } else { wait_ms }) {
            Ok(Some(0)) | Err(_) => break,
            Ok(Some(n)) => held.extend_from_slice(&buf[..n]),
            Ok(None) if stopped => break,
            Ok(None) => {}
        }
    }
    held
}

/// A local reader takes stdin only after the event dispatcher releases it.
#[derive(Debug, PartialEq, Eq)]
enum PendingView {
    Agent(u64),
    #[cfg(feature = "live-spill")]
    Spill(String),
}

/// The cockpit's owner of the terminal, the keyboard and the editor.
pub(crate) struct Presenter {
    surface: RichSurface,
    session: Option<Session>,
    editor: MountedEditor,
    screen: Screen,
    capture: PtyCapture,
    stream: TranscriptStream,
    pending_read: Option<SyncSender<anyhow::Result<ReadOutcome>>>,
    pending_resume: Option<crate::resume_preview::Notice>,
    #[cfg(feature = "live-spill")]
    spills: Option<Arc<crate::completed_spill::CompletedSpillArchive>>,
    /// Mouse reports, on the `[tui] mouse_viewport` setting; see [`Self::capture_mouse`].
    #[cfg(feature = "live-spill")]
    mouse: Option<crate::mouse::MouseCaptureGuard>,
    /// A wheel-up over no open window gave the terminal the mouse to scroll its
    /// history; the next key or paste takes it back.
    #[cfg(feature = "live-spill")]
    mouse_handed_back: bool,
    queued: super::backlog::Backlog,
    turn: Option<Turn>,
    /// #3781: prompt preparation can start before the cancellation flag arrives.
    working_since: Option<Instant>,
    /// The operator asked to leave, and when: see [`Self::close`].
    closing: Option<Instant>,
    /// The `suspended` edge detector for re-asserting raw mode after a modal.
    /// The registration is weak, so the target must be held alongside it.
    arbiter: newt_core::tty::EphemeralRegistration,
    _arbiter_target: Arc<dyn newt_core::tty::Ephemeral>,
    was_suspended: bool,
    /// The session is serving a command the operator typed (a line starting `/`): set when one
    /// is handed over, cleared when the session asks for input again. A turn or operation the
    /// command runs does not clear it, so a window the command reopens afterwards is still the
    /// operator's (#3056); see [`Self::take_modal_rows`].
    serving_command: bool,
    /// True only while a blocking window owns the keyboard. The editor draft
    /// stays mounted in memory and takes no keys until the window closes.
    chat_inactive: bool,
    /// #3569: whether the prompt is `main`'s or a durable sub-agent's.
    switch: crate::flock_view::Switch,
    dirty: bool,
    last_draw: Instant,
    /// The meta prefix at the prompt (`ctrl+space` then a key), fed before the
    /// editor sees a key — the same sequencer and table panels use.
    meta: crate::prefix::Sequencer,
    /// Restores the terminal modes `open` took — raw mode, line wrap, bracketed
    /// paste, cursor visibility — on EVERY exit of the session: a clean return,
    /// an `io::Error` propagating out of `run`, or a panic (via Drop during
    /// unwind, the crate's `MouseCaptureGuard` precedent). `Screen::shutdown`
    /// still does the visible teardown on the clean path, but the MODES are this
    /// guard's job so a `?` or panic before `shutdown` cannot strand the terminal
    /// raw / no-wrap / paste-on. Declared LAST so it drops AFTER `capture`, i.e.
    /// once fd 1 is back on the real terminal, letting its `execute!` land there
    /// rather than in the pty. Reuses `RestoreOnDrop` (#1411 convention).
    _restore: crate::RestoreOnDrop<fn()>,
    /// Keyboard flags must also drop before raw mode.
    _keyboard: newt_core::tty::input::KeyboardGuard,
    /// Raw mode, restored to the termios this session FOUND (#1925).
    ///
    /// It used to be `disable_raw_mode()` inside `_restore`'s closure, and
    /// crossterm keeps ONE process-global "mode prior to raw" — so the cockpit
    /// restored to whatever the process last had rather than to what it took.
    /// C2b (#1920) hit that as a real failure: an inner frame handing the
    /// terminal back while an outer one was still up.
    ///
    /// DECLARED LAST, AFTER `_restore`, AND THAT IS THE SECOND FIX. Fields
    /// drop in declaration order, so the escape-sequence restores (line wrap,
    /// bracketed paste, cursor) now run BEFORE raw mode is given back. The old
    /// `restore_terminal_modes` did raw FIRST — the inverse of the order #1901
    /// argued for, where releasing line discipline while paste markers are
    /// still armed lets a paste in that window arrive as a literal `ESC[200~`.
    /// Composition fixes it without a line of ordering code.
    _raw: newt_core::tty::raw_mode::RawModeGuard,
}

/// The seam `esc_ladder_pty_test`'s child half drives the cockpit through.
///
/// It exists because that test cannot use [`Presenter::run`] — `run` needs a
/// live session channel — and must not open-code the loop body, which would be
/// a second implementation of the thing under test. Two methods, both thin:
/// one turn of the loop, and the exact predicate input the production arm
/// reads. Everything else the test needs is already `pub(crate)`.
#[cfg(test)]
impl Presenter {
    /// One turn of [`Presenter::run`]'s body, minus the request channel:
    /// relay whatever the session printed, take one bounded look at the
    /// keyboard, repaint.
    pub(crate) fn pump(&mut self) -> io::Result<()> {
        self.drain_pty()?;
        self.poll_keys()?;
        self.draw()
    }

    /// The live claim set — the same value [`Presenter::escapes`] resolves
    /// against, so the test observes the production input rather than a
    /// test-only twin of it.
    pub(crate) fn claims(&self) -> precedence_ladder::ClaimSet {
        self.editor.claim_set()
    }
}

/// The cockpit does not paint through the arbiter — its rows are on the real
/// terminal, outside the pty the arbiter's writers see — but registering
/// gives it the one thing it needs from the arbiter: the `suspended` edge.
struct NoOpEphemeral;
impl newt_core::tty::Ephemeral for NoOpEphemeral {
    fn erase(&self) {}
    fn restore(&self) {}
}

impl Presenter {
    /// Take the terminal. Everything that needs the REAL fd 1 happens here,
    /// before the capture: the size, the one cursor query, raw mode, wrap
    /// off. Fails closed — on any error nothing has been captured and the
    /// caller falls back to the classic surface.
    pub(crate) fn open(surface: RichSurface) -> io::Result<Self> {
        let (cols, rows) = crossterm::terminal::size()?;
        let (cols, rows) = (cols.max(1), rows.max(1));
        // #1950: the same one answer the inline surfaces use. This call
        // used to be the cockpit's own `?` — a quiet terminal meant the
        // cockpit never opened, which is the same defect as a panel that
        // never opens, and it must not be a second implementation of the
        // fallback.
        let cursor = crate::inline_viewport::cursor_position_or_anchor();
        let (x, y) = (cursor.x, cursor.y);
        let mut editor = MountedEditor::new(
            surface.edit(),
            surface.gutter(),
            surface.history(),
            crate::type_ahead::take().trim_end_matches('\n'),
        );
        let editor_rows = editor.wanted_rows(cols, rows, &surface.chrome());
        let block_h = editor_rows.clamp(1, rows);
        // Start on a fresh row, then make room for the block below it.
        let mut stdout = io::stdout();
        let mut y = y;
        if x > 0 {
            stdout.write_all(b"\r\n")?;
            y = (y + 1).min(rows - 1);
        }
        let top = if y + block_h > rows {
            let d = y + block_h - rows;
            execute!(stdout, MoveTo(0, rows - 1))?;
            for _ in 0..d {
                stdout.write_all(b"\n")?;
            }
            stdout.flush()?;
            rows - block_h
        } else {
            y
        };
        let raw = newt_core::tty::raw_mode::RawModeGuard::enter()?;
        execute!(stdout, crossterm::event::EnableBracketedPaste)?;
        // The terminal's modes are now taken. Bind their restore the instant
        // after — and crucially BEFORE the fallible capture install below — so
        // that no `?`, error, or panic between here and a clean `shutdown` can
        // leave the terminal raw, wrap off, bracketed paste on, cursor hidden.
        // The bug is made unrepresentable, not fixed per-path (#1411): the
        // terminal cannot be taken without binding something that gives it back.
        // Non-capturing closure → `fn()`. It writes to `io::stdout()`, which is
        // the pty while the capture is installed and the real terminal again
        // once `capture` has dropped — and this guard is the last-declared field,
        // so it always drops after `capture`.
        let restore: crate::RestoreOnDrop<fn()> = crate::RestoreOnDrop {
            restore: restore_terminal_modes,
        };
        let keyboard = newt_core::tty::input::KeyboardGuard::enter();
        let capture = PtyCapture::install(cols, rows)?;
        let tty = WrapFence::new(capture.tty().try_clone()?);
        let caret: CaretCell = Arc::new(std::sync::atomic::AtomicU32::new(NO_CARET));
        let backend = CaretBackend {
            inner: CrosstermBackend::new(tty.fenced_clone()?),
            caret: Arc::clone(&caret),
        };
        let term = Terminal::with_options(
            backend,
            TerminalOptions {
                viewport: Viewport::Fixed(Rect::new(0, top, cols, block_h)),
            },
        )?;
        // The INITIAL take is a request and may honestly fail: the cockpit is
        // the session's base surface, so anything already holding these rows
        // means something is wrong, and starting anyway would reproduce the
        // overpainting this sweep exists to end. Subsequent moves are reports,
        // not requests — see the `relocate` calls above.
        let region = newt_core::tty::Terminal::lease_region(
            block_region(top, block_h),
            newt_core::tty::OnCollision::Refuse,
        )
        .ok_or_else(|| io::Error::other("another surface already owns the cockpit's rows"))?;
        let mut screen = Screen {
            tty,
            term,
            caret,
            caret_frame: None,
            can_query_cursor: true,
            anchor_footer: false,
            banner: Default::default(),
            padding: 0,
            covered: Vec::new(),
            inspection: None,
            inspection_dirty: false,
            cols,
            rows,
            top,
            block_h,
            status_rows: 0,
            status_lingers: false,
            status: Vec::new(),
            queued: 0,
            region,
            painted_widths: Vec::new(),
            tail: VecDeque::new(),
            tail_base: 0,
            pending_view: None,
            #[cfg(feature = "live-spill")]
            open: Vec::new(),
            #[cfg(feature = "live-spill")]
            disclosures: Vec::new(),
            #[cfg(feature = "live-spill")]
            pointer: Default::default(),
            #[cfg(feature = "live-spill")]
            scrollback: Default::default(),
        };
        screen.term.clear()?;
        let ephemeral: Arc<dyn newt_core::tty::Ephemeral> = Arc::new(NoOpEphemeral);
        let arbiter = newt_core::tty::Terminal::register_ephemeral(&ephemeral);
        Ok(Self {
            surface,
            session: None,
            editor,
            screen,
            capture,
            stream: TranscriptStream::new(),
            pending_read: None,
            pending_resume: None,
            #[cfg(feature = "live-spill")]
            spills: None,
            #[cfg(feature = "live-spill")]
            mouse: None,
            #[cfg(feature = "live-spill")]
            mouse_handed_back: false,
            queued: Default::default(),
            closing: None,
            turn: None,
            working_since: None,
            arbiter,
            _arbiter_target: ephemeral,
            was_suspended: false,
            serving_command: false,
            chat_inactive: false,
            switch: crate::flock_view::Switch::default(),
            dirty: true,
            meta: crate::prefix::Sequencer::new(crate::prefix::current()),
            last_draw: Instant::now(),
            _restore: restore,
            _keyboard: keyboard,
            _raw: raw,
        })
    }

    /// Mount the disabled footer before the session thread can emit a byte.
    pub(crate) fn begin_session(&mut self, color: bool) -> io::Result<()> {
        let mut session = Session::new(color);
        if let Some(path) = std::env::var_os("NEWT_TUI_LAYOUT").filter(|path| !path.is_empty()) {
            session
                .load_layout(std::path::Path::new(&path))
                .map_err(|e| io::Error::new(e.kind(), format!("NEWT_TUI_LAYOUT: {e}")))?;
        }
        // Typeahead collected by the splash predates actual readiness.
        self.editor = MountedEditor::new(
            self.surface.edit(),
            self.surface.gutter(),
            self.surface.history(),
            "",
        );
        self.screen.anchor_footer = true;
        self.session = Some(session);
        self.draw()
    }

    fn publish_session(&mut self) -> io::Result<()> {
        if let Some(session) = &mut self.session {
            self.screen
                .commit_session(session, self.surface.chrome().model)?;
        }
        Ok(())
    }

    /// Serve the session until it drops its end of the channel, then leave
    /// the terminal clean. The pump ending IS the session ending.
    pub(crate) fn run(mut self, requests: &Receiver<SurfaceRequest>) -> io::Result<()> {
        loop {
            loop {
                match requests.try_recv() {
                    Ok(req) => self.handle_request(req)?,
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return self.finish(),
                }
            }
            self.drain_pty()?;
            self.poll_keys()?;
            self.sync_queued();
            if let Some(reply) = self
                .pending_read
                .take_if(|_| self.surface.take_idle_wake(&self.editor))
            {
                let _ = reply.send(Ok(ReadOutcome::Wake));
            }
            self.sync_modal_edge();
            if self.dirty || self.last_draw.elapsed() >= CLOCK_TICK {
                self.draw()?;
            }
        }
    }

    fn finish(mut self) -> io::Result<()> {
        // Let the session's last bytes land.
        let mut quiet_since = Instant::now();
        while quiet_since.elapsed() < DRAIN_QUIET {
            if self.drain_pty()? {
                quiet_since = Instant::now();
            } else {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        // Only a disconnect before readiness implies startup failure.
        // Keep any explicit Ready or Cancelled result.
        if let Some(session) = &mut self.session {
            session.transition(Phase::Failed);
        }
        self.publish_session()?;
        let trailing = self.stream.partial().to_vec();
        self.screen.shutdown(&trailing)?;
        // `capture` drops after this returns: fd 1/2 restored.
        Ok(())
    }

    pub(crate) fn handle_request(&mut self, req: SurfaceRequest) -> io::Result<()> {
        match req {
            SurfaceRequest::Resume(notice) => {
                self.drain_pty()?;
                self.pending_resume = Some(notice);
                self.dirty = true;
            }
            SurfaceRequest::Startup(signal) => {
                if matches!(signal, Signal::Finish(_)) {
                    // Requests and PTY output arrive independently. Drain the
                    // preceding preamble and already parsed keys under the
                    // disabled gate before enabling the mounted editor.
                    self.drain_pty()?;
                    self.poll_keys()?;
                }
                if let Some(session) = &mut self.session {
                    session.signal(signal);
                }
                self.dirty = true;
            }
            SurfaceRequest::ReadLine { prompt: _, reply } => {
                self.serving_command = false;
                // A rejected prompt can return to the editor without a turn.
                if self.turn.is_none() {
                    self.working_since = None;
                }
                // A confirmed `:wq` submitted its turn last time; now that the
                // turn has run, end the conversation and exit before reading
                // anything new — same order as the classic surface.
                if self.surface.take_end_quit() {
                    let _ = reply.send(Ok(ReadOutcome::EndAndQuit));
                } else if self.closing.is_some() {
                    // The turn in the way has stopped; this read is the exit.
                    let _ = reply.send(Ok(ReadOutcome::Eof));
                } else if let Some(line) = self.queued.pop() {
                    self.screen.queued = self.queued.len();
                    self.hand_over(&line);
                    let _ = reply.send(Ok(ReadOutcome::Line(line)));
                } else {
                    self.pending_read = Some(reply);
                }
                self.dirty = true;
            }
            // #2524 item 7: the cockpit's own terminal handoff, mirroring
            // `Interact` below rather than `ReadLine` above — a pending
            // clarification takes the modal's reserved rows the same way a
            // permission prompt does, instead of the persistently-mounted
            // chat editor `ReadLine` queues into.
            SurfaceRequest::PresentClarification {
                batch,
                options,
                prompt: _,
                color: _,
                verbose: _,
                reply,
            } => {
                // The session is asking, not serving a command: the question
                // stays inline, under the turn that asked it.
                self.serving_command = false;
                let leaving = if self.surface.take_end_quit() {
                    Some(ReadOutcome::EndAndQuit)
                } else {
                    self.closing.map(|_| ReadOutcome::Eof)
                };
                if let Some(outcome) = leaving {
                    let _ = reply.send(Ok(outcome));
                    self.dirty = true;
                    return Ok(());
                }
                let prompt_output = self.screen.tty.try_clone()?;
                if self.dirty {
                    self.draw()?;
                }
                let requested_rows =
                    crate::clarification_modal::requested_rows(&batch, &options, self.screen.cols);
                let mut rows = self.take_modal_rows(requested_rows, true)?;
                let area = self.lent_area(&rows);
                self.chat_inactive = true;
                if rows.reservation.as_ref().is_some_and(|r| r.chat_visible) {
                    if let Err(error) = self.draw() {
                        self.chat_inactive = false;
                        return Err(error);
                    }
                }
                if let Err(error) = self.screen.place_cursor(area.y) {
                    let _ = self.finish_modal(Some(rows));
                    let _ = self.draw();
                    return Err(error);
                }
                let window = Self::suspend_terminal(prompt_output);
                let result: io::Result<ReadOutcome> = self
                    .screen
                    .tty
                    .try_clone()
                    .and_then(|out| crate::inline_viewport::cockpit_panel_terminal(out, area))
                    .and_then(|terminal| {
                        let _mouse = crate::mouse::MouseCaptureGuard::enable_drag(
                            crate::mouse::MouseSink::Tty(self.screen.tty.try_clone()?),
                            self.dialog_mouse(),
                        );
                        crate::clarification_modal::present_in(
                            terminal,
                            &batch,
                            &options,
                            |height| self.resized_window(&mut rows, height),
                        )
                    });
                drop(window);
                #[cfg(feature = "live-spill")]
                if let (Some(archive), Ok(outcome)) = (&self.spills, &result) {
                    archive.enable_history().clarification(&batch, outcome);
                }
                let modal_cleanup = self.finish_modal(Some(rows));
                let repaint = (|| -> io::Result<()> {
                    self.screen.term.clear()?;
                    self.draw()
                })();
                let _ = reply.send(result.map_err(anyhow::Error::from));
                modal_cleanup?;
                repaint?;
            }
            SurfaceRequest::Reload { reply } => {
                let result = self.surface.reload();
                let draft = self.editor.draft();
                // #2006: a `/vi`·`/emacs`·`/nano` reload rebuilds the mount,
                // and the vi mode/jumplist/`;`-target ride across it the same
                // way the draft above does.
                let vi = self.editor.take_vi();
                self.editor = MountedEditor::new(
                    self.surface.edit(),
                    self.surface.gutter(),
                    self.surface.history(),
                    &draft,
                );
                self.editor.adopt_vi(vi);
                self.editor.set_turn_running(self.turn.is_some());
                let _ = reply.send(result);
                self.dirty = true;
            }
            SurfaceRequest::AddHistory(entry) => {
                self.surface.add_history(&entry);
                self.editor.set_history(self.surface.history());
            }
            SurfaceRequest::SaveHistory => self.surface.save_history(),
            SurfaceRequest::SetRuntimeContext(view) => {
                self.surface.set_runtime_context(view);
                self.dirty = true;
            }
            SurfaceRequest::SetWaker(wake) => self.surface.set_waker(wake),
            SurfaceRequest::SetBackgroundJobs(jobs) => {
                self.surface.set_background_jobs(jobs);
                self.dirty = true;
            }
            SurfaceRequest::SetAgents(roster) => {
                self.surface.set_agents(roster);
                self.dirty = true;
            }
            SurfaceRequest::SetFlock(flock) => self.surface.set_flock(flock),
            SurfaceRequest::SetSteering(inbox) => self.queued.lend(inbox),
            SurfaceRequest::SetToolPolicy(label) => {
                self.surface.set_tool_policy(label);
                self.dirty = true;
            }
            #[cfg(feature = "live-spill")]
            SurfaceRequest::SetSpillArchive(archive) => {
                archive.enable_inspection();
                if let Some(session) = &mut self.session {
                    session.set_history(archive.enable_history());
                }
                self.spills = Some(archive);
                self.transcript(vec![
                    b"F4 unfolds the newest spill on screen (/spill open <id> reopens any)"
                        .to_vec(),
                ])?;
            }
            #[cfg(feature = "live-spill")]
            SurfaceRequest::CaptureMouse(on) => self.capture_mouse(on)?,
            SurfaceRequest::SetTabs(tabs) => {
                self.surface.set_tabs(tabs);
                self.dirty = true;
            }
            SurfaceRequest::TurnStarted { cancel } => {
                // The operator may already have closed the disabled prompt
                // before the MCP worker registered its interrupt flag.
                if self.closing.is_some() {
                    cancel.store(true, Ordering::SeqCst);
                }
                // Startup owns its own progress view. Commands may start a
                // turn without first handing over a model prompt.
                if !self.session.as_ref().is_some_and(Session::starting) {
                    self.working_since.get_or_insert_with(Instant::now);
                }
                self.turn = Some(Turn { cancel });
                // #2006: the mode hint may advertise `^C interrupt` exactly
                // while that is true.
                self.editor.set_turn_running(true);
                self.dirty = true;
            }
            SurfaceRequest::RunBang {
                command,
                color,
                verbose,
                reply,
            } => {
                // Serve synchronously: this loop cannot consume a single key
                // while the foreground command owns the real terminal.
                let result = self.run_bang_command(&command, color, verbose);
                let _ = reply.send(result.map_err(Into::into));
            }
            // C1 (#1862): the cockpit owns the terminal, so it presents the
            // interaction itself. `suspend_for_prompt` takes the terminal from
            // under the cockpit and restores it on drop — the path #1770 fixed
            // and `presenter`'s own PTY test exercises.
            SurfaceRequest::Interact { interaction, reply } => {
                // Clone the real terminal before changing any focus state. If
                // this rare allocation fails, the request's reply sender drops
                // cleanly and chat never gets stranded in its inactive style.
                let prompt_output = self.screen.tty.try_clone()?;
                #[cfg(feature = "live-spill")]
                let interaction = {
                    let mut interaction = interaction;
                    if let (Some(session), Some(command)) =
                        (&mut self.session, &mut interaction.pending_command)
                    {
                        session.review_command(command);
                        self.dirty = true;
                    }
                    interaction
                };
                // What the session printed before it asked comes first: the
                // tool-call line belongs above the dialog and above the
                // question this arm commits when it closes.
                self.drain_pty()?;
                // Requests are drained in a batch before the loop's normal
                // draw. Apply any pending editor/status geometry first so the
                // modal reserves rows against the block that will actually be
                // painted, not the stale top from before (for example) a
                // background-job row appeared.
                if self.dirty {
                    self.draw()?;
                }
                // The question alone is archived. The steps already have
                // their own transcript and live progress projection.
                let review = self
                    .session
                    .as_ref()
                    .and_then(Session::pending_plan)
                    .and_then(|steps| crate::interaction_view::plan_review(&interaction, steps));
                let display = review.as_ref().unwrap_or(&interaction);
                let requested_rows = crate::interaction_view::requested_rows(
                    display,
                    (self.screen.cols, self.screen.rows),
                );
                let mut rows = self.take_modal_rows(requested_rows, true)?;
                let area = self.lent_area(&rows);
                // The modal is the only surface that takes input until it exits.
                self.chat_inactive = true;
                if rows.reservation.as_ref().is_some_and(|r| r.chat_visible) {
                    if let Err(error) = self.draw() {
                        self.chat_inactive = false;
                        return Err(error);
                    }
                }
                if let Err(error) = self.screen.place_cursor(area.y) {
                    let _ = self.finish_modal(Some(rows));
                    let _ = self.draw();
                    return Err(error);
                }
                // fd 1 is the cockpit's captured PTY. Route this blocking
                // interaction to the saved real terminal instead, otherwise
                // its bytes would wait in the capture until this same loop
                // returned from the read — a prompt visible only after it was
                // answered.
                let window = Self::suspend_terminal(prompt_output);
                let rich = self.screen.tty.try_clone().and_then(|out| {
                    let terminal = crate::inline_viewport::cockpit_panel_terminal(out, area)?;
                    let _mouse = crate::mouse::MouseCaptureGuard::enable_drag(
                        crate::mouse::MouseSink::Tty(self.screen.tty.try_clone()?),
                        self.dialog_mouse(),
                    );
                    crate::interaction_view::present_in(
                        terminal,
                        display,
                        DecisionHost {
                            presenter: self,
                            rows: &mut rows,
                        },
                    )
                });
                // A question the dialog showed leaves with it, so it is
                // committed here: the tool-call line above names the tool and
                // the result below carries the answer, and neither says what
                // was asked.
                let asked = if rich.is_ok() {
                    crate::permissions::asked_rows(&interaction.definition.markdown)
                } else {
                    Vec::new()
                };
                let (outcome, prompt_notice) = match rich {
                    Ok((outcome, _)) => {
                        crate::permissions::apply_chat_prompt_policy(&interaction, outcome)
                    }
                    Err(_) => crate::permissions::present_on_terminal_with_width(
                        &window,
                        &interaction,
                        usize::from(self.screen.cols),
                    ),
                };
                drop(window);
                #[cfg(feature = "live-spill")]
                if let Some(archive) = &self.spills {
                    archive
                        .enable_history()
                        .decision(&interaction.definition, &outcome);
                }
                let modal_cleanup = self.finish_modal(Some(rows));
                // The modal wrote outside ratatui's diff. Repaint the inline
                // region from a clean buffer so focus returns to chat without
                // leaving modal bytes or a dim chevron behind. Send the answer
                // even if that cosmetic repaint fails, so the session cannot
                // remain blocked waiting on a result it already supplied.
                let repaint = (|| {
                    self.screen.term.clear()?;
                    self.screen.insert_rows(asked)?;
                    if let Some(notice) = prompt_notice {
                        // A slash typed at a modal belongs at the chat prompt.
                        // Commit that guidance above the fixed viewport after
                        // the modal closes so the repaint cannot swallow it.
                        self.screen.insert_rows(vec![notice.as_bytes().to_vec()])?;
                    }
                    self.draw()
                })();
                let _ = reply.send(outcome);
                modal_cleanup?;
                repaint?;
            }
            // The panel sibling of `Interact`: lend the real terminal and
            // park while the session draws. Inline panels take rows like any
            // blocking window; alternate-screen panels preserve the primary
            // buffer themselves. Both use the same focus transfer and release
            // channel.
            SurfaceRequest::Panel { mode, reply } => {
                let panel_output = match self.screen.tty.try_clone() {
                    Ok(tty) => tty,
                    // A failed clone is not fatal: tell the session there are
                    // no rows and let it keep its own path, exactly as a lean
                    // surface would answer.
                    Err(_) => {
                        let _ = reply.send(None);
                        return Ok(());
                    }
                };
                // Apply pending geometry first, so the panel reserves rows
                // against the block that will actually be painted.
                if self.dirty {
                    self.draw()?;
                }
                let mut rows = match mode {
                    PanelMode::Inline(requested) => self.take_modal_rows(requested, true)?,
                    PanelMode::Transcript(requested) => self.take_modal_rows(requested, false)?,
                    // The caller's alternate buffer occludes the composer and
                    // saves the primary screen. Do not erase or scroll it first.
                    PanelMode::AlternateScreen => {
                        self.screen.primary()?;
                        ModalRows {
                            requested: u16::MAX,
                            reservation: None,
                            alternate: None,
                        }
                    }
                };
                self.chat_inactive = true;
                if rows
                    .reservation
                    .as_ref()
                    .is_some_and(|window| window.chat_visible)
                {
                    if let Err(error) = self.draw() {
                        self.chat_inactive = false;
                        return Err(error);
                    }
                }
                // The panel owns the keyboard from here. `released` wakes this
                // thread when the window drops — normally, on `?`, or on an
                // unwind — so the rows cannot be stranded by a panel that
                // returns through a path nobody thought about.
                let (release, released) = std::sync::mpsc::sync_channel(1);
                let window = crate::session_worker::PanelWindow::new(
                    panel_output,
                    self.lent_area(&rows),
                    Some(release),
                )
                .with_presentation(
                    rows.alternate.is_some(),
                    rows.reservation.is_none(),
                    self.dialog_mouse(),
                );
                if reply.send(Some(window)).is_err() {
                    // The session vanished between asking and receiving. Undo
                    // the reservation rather than parking forever.
                    let cleanup = self.finish_modal(Some(rows));
                    let _ = self.screen.term.clear();
                    let _ = self.draw();
                    return cleanup;
                }
                // Park. A `RecvError` means the window was dropped without a
                // send — the same "the panel is done" signal, reached by a
                // path that could not send. Either way: clean up.
                // #2571: while parked, answer re-measure requests — the panel
                // hears the resize (it owns the keyboard), this thread owns
                // the layout. A `RecvError` is the drop: the panel is done.
                while let Ok(crate::session_worker::PanelSignal::Remeasure { rows: asked, reply }) =
                    released.recv()
                {
                    // The operator sized the panel (Shift-↑/↓, zoom), or the
                    // terminal resized. A caller's own screen is all its own.
                    if mode != PanelMode::AlternateScreen {
                        rows.requested = asked.unwrap_or(rows.requested);
                    }
                    // A failed re-measure keeps the old region rather than
                    // stranding the panel: the reply still goes out.
                    let _ = self.resize_review(&mut rows);
                    let _ = reply.send(self.lent_area(&rows));
                }
                let modal_cleanup = self.finish_modal(Some(rows));
                // The panel wrote outside ratatui's diff, so the mounted block
                // is repainted from a clean buffer — the same restore the
                // modal path performs, and the reason the header comes back.
                let repaint = (|| {
                    self.screen.term.clear()?;
                    self.draw()
                })();
                modal_cleanup?;
                repaint?;
            }
            SurfaceRequest::TurnEnded => {
                self.drain_pty()?;
                self.publish_session()?;
                self.turn = None;
                self.working_since = None;
                // What the turn never read is the next prompt (#3772).
                self.queued.reclaim();
                self.editor.set_turn_running(false);
                newt_core::tty::set_interrupt_pending(false);
                self.dirty = true;
            }
        }
        Ok(())
    }

    /// Read what the session has printed. `Ok(true)` when anything arrived.
    fn drain_pty(&mut self) -> io::Result<bool> {
        let mut any = false;
        let mut buf = [0u8; 8192];
        while let Some(n) = read_ready(&self.capture, &mut buf, 0)? {
            if n == 0 {
                break;
            }
            any = true;
            self.show(&buf[..n])?;
        }
        Ok(any)
    }

    fn transcript(&mut self, lines: Vec<Row>) -> io::Result<()> {
        if self.session.as_mut().is_some_and(|s| s.capture(&lines)) {
            return Ok(());
        }
        self.publish_session()?;
        self.screen.insert_rows(lines)
    }

    /// Show what the session printed: finished lines into the transcript,
    /// passthrough bytes to the terminal, the in-progress row as the status.
    fn show(&mut self, bytes: &[u8]) -> io::Result<()> {
        let drained = self.stream.feed(bytes);
        if !drained.lines.is_empty() {
            self.transcript(drained.lines)?;
            self.dirty = true;
        }
        if !drained.passthrough.is_empty() {
            self.screen.tty.write_all(&drained.passthrough)?;
            self.screen.tty.flush()?;
        }
        if drained.partial_changed {
            self.screen.status = self.stream.partial().to_vec();
            self.dirty = true;
        }
        Ok(())
    }

    /// One bounded wait for a key, under the arbiter's stdin token. A modal
    /// prompt that owns stdin makes the token unavailable, in which case this
    /// just sleeps the idle interval so the loop keeps draining the pty.
    fn poll_keys(&mut self) -> io::Result<()> {
        let Some(input) = newt_core::tty::input::watch() else {
            std::thread::sleep(IDLE_POLL);
            return Ok(());
        };
        if !input.ready(self.capture.master_fd(), IDLE_POLL)? {
            return Ok(());
        }
        // Drain every event crossterm has parsed so far.
        while let Some(evt) = input.next(Duration::from_millis(1))? {
            if let Event::Resize(cols, rows) = evt {
                // The terminal's own resize arrives here, and only here: measure where it
                // left the block rather than guess. Internal re-layouts keep the guess.
                self.dirty = true;
                // With output captured, crossterm can report the slave's
                // old size. Read the real viewport on the saved descriptor.
                let (cols, rows) = self.screen.terminal_size().unwrap_or((cols, rows));
                let measured = self.measure_block_top();
                self.resize_to(cols, rows, measured)?;
                continue;
            }
            self.on_event(evt)?;
            if self.screen.pending_view.is_some() {
                break;
            }
        }
        // #3334: a viewer would deadlock if the dispatcher still held stdin.
        drop(input);
        match self.screen.pending_view.take() {
            Some(PendingView::Agent(id)) => self.view_agent(id)?,
            #[cfg(feature = "live-spill")]
            Some(PendingView::Spill(handle)) => self.view_spill(&handle)?,
            None => {}
        }
        Ok(())
    }

    /// Apply a new terminal size. `measured_top` is where the terminal says the block now
    /// is (#3014); `None` keeps the arithmetic guess ([`resize_new_top`]).
    fn resize_to(&mut self, cols: u16, rows: u16, measured_top: Option<u16>) -> io::Result<()> {
        self.capture.resize(cols, rows);
        let (editor_rows, status_rows) = self.block_heights(cols.max(1), rows.max(1));
        self.screen
            .resize(cols, rows, editor_rows, status_rows, measured_top)
    }

    /// A resize and the next draw must reserve exactly the same rows.
    fn block_heights(&mut self, cols: u16, rows: u16) -> (u16, u16) {
        let status = self.status_rows().min(rows.saturating_sub(1));
        let available = rows.saturating_sub(status);
        let draft = self
            .editor
            .wanted_rows(cols, available, &self.surface.chrome());
        let height = self
            .session
            .as_mut()
            .map_or(draft, |s| s.measure(cols, available, draft));
        (height, status)
    }

    /// Where the block's top is now, MEASURED: ask the terminal where its cursor is and
    /// subtract where the caret sits in the block. Terminals disagree on what a resize does
    /// to the screen (some pull scrollback down, some add rows below), so the old top is a
    /// guess; the cursor is the one thing every terminal answers (#3014). `None` when the
    /// answer cannot be trusted: a modal owns the cursor, the block moved since its last
    /// draw, or the terminal does not reply (then the guess stands, and the question is not
    /// asked again).
    fn measure_block_top(&mut self) -> Option<u16> {
        let screen = &self.screen;
        let frame = screen.caret_frame?;
        let current = CaretFrame {
            top: screen.top,
            block_h: screen.block_h,
            cols: screen.cols,
            rows: screen.rows,
            y: frame.y,
            x: frame.x,
        };
        if screen.inspection.is_some()
            || self.chat_inactive
            || !screen.can_query_cursor
            || frame != current
        {
            return None;
        }
        let offset = frame.y.checked_sub(frame.top)?;
        match self.capture.query_cursor() {
            Ok((_, row)) => block_top_from_reply(row, offset),
            Err(_) => {
                self.screen.can_query_cursor = false;
                None
            }
        }
    }

    fn on_event(&mut self, evt: Event) -> io::Result<()> {
        // #3474: the pointer reports every move. One that changes no highlight costs no
        // redraw; one that paints a highlight does, to put the caret back.
        #[cfg(feature = "live-spill")]
        if let Event::Mouse(mouse) = &evt {
            if mouse.kind == crossterm::event::MouseEventKind::Moved {
                if !self.chat_inactive
                    && (self.screen.inspection.is_none() || self.screen.scrollback.active)
                    && self.screen.pointer_moved(mouse.row)?
                {
                    self.dirty = true;
                }
                return Ok(());
            }
        }
        self.dirty = true;
        #[cfg(feature = "live-spill")]
        if self.take_mouse_back(&evt)? {
            return Ok(());
        }
        #[cfg(feature = "live-spill")]
        if self.scroll_event(&evt)? {
            return Ok(());
        }
        if !self.chat_inactive && self.closing.is_none() {
            if let Some(session) = &mut self.session {
                #[cfg(feature = "live-spill")]
                if let Event::Mouse(mouse) = &evt {
                    if self.mouse.is_some() && session.pointer(*mouse, self.screen.viewport_rect())
                    {
                        return Ok(());
                    }
                }
                if session.intercept(&evt) {
                    return Ok(());
                }
                if let Event::Key(key) = &evt {
                    if key.kind == KeyEventKind::Press && session.starting() {
                        session.transition(Phase::Cancelled);
                        self.close();
                        return Ok(());
                    }
                    // Open the same local pager as /transcript. Leave the
                    // mounted editor's draft intact and never queue a hotkey
                    // as steering input during an active turn.
                    if session.transcript_key(key.code)
                        && key.modifiers.is_empty()
                        && key.kind == KeyEventKind::Press
                        && self.pending_read.is_some()
                        && self.turn.is_none()
                    {
                        self.submit("/transcript".into());
                        return Ok(());
                    }
                    if key.kind == KeyEventKind::Press
                        && key.code == crossterm::event::KeyCode::Enter
                    {
                        self.publish_session()?;
                    }
                }
            }
        }
        match evt {
            #[cfg(feature = "live-spill")]
            Event::Key(key)
                if key.kind == KeyEventKind::Press
                    && key.code == crossterm::event::KeyCode::F(4) =>
            {
                self.fold_gesture()
            }
            Event::Resize(cols, rows) => self.resize_to(cols, rows, None),
            #[cfg(feature = "live-spill")]
            Event::Mouse(mouse) => self.fold_mouse(mouse),
            // Before the ladder: Esc gives an unfolded excerpt's keys back to
            // the prompt, and only the next one interrupts.
            #[cfg(feature = "live-spill")]
            Event::Key(key) if key.kind == KeyEventKind::Press && self.fold_key(&key)? => Ok(()),
            // #2005: the ladder decides, from `assets/esc_ladder.toml`. This
            // arm replaced a hand-written Ctrl-C predicate; it is the SAME
            // interrupt, widened to Esc, not a second mechanism beside it.
            //
            // `KeyEventKind::Press` is load-bearing: without it, under the
            // kitty protocol the matching release event counts as a second
            // press and the operator's FIRST Ctrl-C is acknowledged as two.
            Event::Key(key) if key.kind == KeyEventKind::Press && self.escapes(&key) => {
                self.escape_during_turn();
                Ok(())
            }
            // Shutting down: the prompt takes nothing more. The arm above
            // still lets Ctrl-C reach a turn that is slow to stop.
            Event::Key(_) | Event::Paste(_) if self.closing.is_some() => Ok(()),
            Event::Key(key) if key.kind == KeyEventKind::Press && self.meta_key(&key)? => Ok(()),
            other => {
                // The editor stays mounted across turns, so what its palette
                // completes is refreshed per key: the active mode moves, and
                // (#3022) the spill archive grows.
                self.editor
                    .set_completions(crate::palette::mode_completions(
                        newt_core::operating_mode::session_operating_mode(),
                    ));
                #[cfg(feature = "live-spill")]
                if let Some(spills) = &self.spills {
                    self.editor.set_completions(spills.completions());
                }
                match self.editor.on_event(other, &mut self.screen)? {
                    Some(EditorOutcome::Agent(action)) => self.agent_action(action),
                    Some(outcome) => self.on_outcome(outcome),
                    None => Ok(()),
                }
            }
        }
    }

    /// The meta prefix at the prompt. `Ok(true)` when the key was the
    /// prefix's (consumed); `Ok(false)` hands it to the editor — including a
    /// doubled prefix, which is how the chord itself still reaches the editor.
    fn meta_key(&mut self, key: &crossterm::event::KeyEvent) -> io::Result<bool> {
        use crate::prefix::{MetaAction, Sequencer, Step, BINDINGS};
        let prefix = crate::prefix::current();
        if self.meta != Sequencer::new(prefix) && !self.meta.armed() {
            self.meta = Sequencer::new(prefix);
        }
        let ctrl = key
            .modifiers
            .contains(crossterm::event::KeyModifiers::CONTROL);
        let note = match self
            .meta
            .feed(crate::panel::key_from_event(key.code, ctrl), &BINDINGS)
        {
            Step::Pass(_) => return Ok(false),
            Step::Armed | Step::Cancelled => return Ok(true),
            Step::Act(MetaAction::Redraw) => {
                let layout = self.session.as_mut().map_or(Ok(()), Session::reload_layout);
                self.screen.term.clear()?;
                self.screen.banner.invalidate();
                self.draw()?;
                match layout {
                    Ok(()) => return Ok(true),
                    Err(e) => format!("NEWT_TUI_LAYOUT: {e}. Keeping the previous layout."),
                }
            }
            // #3334: the sub-agent list. Its keys never reach a sub-agent.
            Step::Act(MetaAction::Agents) => {
                if self.editor.toggle_agent_focus() {
                    return Ok(true);
                }
                "there are no sub-agents in this session".to_string()
            }
            // #3569: the one key back to `main` from a durable sub-agent.
            Step::Act(MetaAction::Main) => self
                .switch
                .switch_out()
                .unwrap_or_else(|| "the prompt is already main's".to_string()),
            Step::Act(MetaAction::StopAgents) => {
                match self.surface.roster().map(|roster| roster.stop_all()) {
                    Some(n) if n > 0 => format!("asked {n} sub-agent(s) to stop"),
                    _ => "there is no running sub-agent to stop".to_string(),
                }
            }
            Step::Act(MetaAction::Help) => format!(
                "{}: {}  (zoom and resize act on an open panel)",
                crate::prefix::chord_label(prefix),
                BINDINGS.describe()
            ),
            Step::Act(action @ (MetaAction::Zoom | MetaAction::Resize)) => format!(
                "{} acts on an open panel (e.g. /settings) — at the prompt: {} then ? for keys",
                action.name(),
                crate::prefix::chord_label(prefix)
            ),
        };
        self.screen.insert_rows(vec![note.into_bytes()])?;
        Ok(true)
    }

    /// Is a blocking window inside the pinned frame ([`Self::host_modal`])?
    fn hosting(&self) -> bool {
        self.session.as_ref().is_some_and(Session::hosting)
    }

    /// The rows it has there, at the foot of the transcript window.
    fn hosted_rows(&self) -> u16 {
        self.session.as_ref().map_or(0, |s| s.lent(self.screen.top))
    }

    /// Only the history reader paints a frame that can host a window.
    #[cfg(not(feature = "live-spill"))]
    fn host_modal(&mut self, _requested: u16) -> io::Result<bool> {
        Ok(false)
    }

    #[cfg(not(feature = "live-spill"))]
    fn unhost_modal(&mut self) {}

    /// Does the window being opened come from the operator's own command, outside any turn
    /// or operation it runs?
    fn operator_window(&self) -> bool {
        self.serving_command && self.turn.is_none()
    }

    /// Rows for a blocking window `requested` high (#3056). A session with a pinned header
    /// hosts it in its frame ([`Self::host_modal`]). Where it cannot, a window the operator
    /// opened with a command, outside any turn or operation it runs, draws at the bottom of
    /// the alternate screen, and leaving it gives the primary screen back exactly: nothing is
    /// scrolled, reclaimed or repainted. Anything else (a permission prompt during a turn or
    /// an operation, a clarification, a prompt at startup) reserves rows under the
    /// transcript, which stays in view (`plain_scroller_tui.md`).
    fn take_modal_rows(&mut self, requested: u16, alternate: bool) -> io::Result<ModalRows> {
        if let Some(session) = &mut self.session {
            session.window_opened();
        }
        let (reservation, alternate) = if self.host_modal(requested)? {
            (None, None)
        } else if alternate && self.operator_window() {
            self.screen.primary()?;
            let out = crate::inline_viewport::PanelOut::Tty(self.screen.tty.try_clone()?);
            let screen = crate::transcript_pager::AltScreenGuard::enter_on(out, None)?;
            (None, Some(screen))
        } else {
            (Some(self.screen.reserve_modal_rows(requested)?), None)
        };
        Ok(ModalRows {
            requested,
            reservation,
            alternate,
        })
    }

    /// Where a blocking window draws: its inline reservation, the rows its frame hosts it
    /// in, else the bottom rows it asked for on the alternate screen, measured afresh.
    /// Afresh, because the presenter's geometry describes the primary screen and waits for
    /// it ([`Self::finish_modal_rows`]).
    fn lent_area(&self, rows: &ModalRows) -> Rect {
        if let Some(r) = &rows.reservation {
            return Rect::new(0, r.start, self.screen.cols, r.rows);
        }
        let hosted = self.hosted_rows();
        if hosted > 0 {
            return Rect::new(0, self.screen.top - hosted, self.screen.cols, hosted);
        }
        let (cols, height) = self
            .screen
            .terminal_size()
            .unwrap_or((self.screen.cols, self.screen.rows));
        let lent = rows.requested.min(height);
        Rect::new(0, height - lent, cols, lent)
    }

    /// A terminal over the rows an open dialog has once it asks for `requested`.
    fn resized_window(
        &mut self,
        rows: &mut ModalRows,
        requested: u16,
    ) -> io::Result<crate::inline_viewport::InlineTerm> {
        rows.requested = requested;
        let area = self.resize_review(rows)?;
        crate::inline_viewport::cockpit_panel_terminal(self.screen.tty.try_clone()?, area)
    }

    /// Measure an open window's rows again (#2571): the terminal resized under it, or the
    /// operator sized or folded it. A window that loses its place in the frame takes the
    /// bottom rows, and goes back when the terminal has room again.
    fn resize_review(&mut self, rows: &mut ModalRows) -> io::Result<Rect> {
        let requested = rows.requested;
        if self.hosting() {
            if !self.host_modal(requested)? {
                rows.reservation = Some(self.screen.reserve_modal_rows(requested)?);
            }
            return Ok(self.lent_area(rows));
        }
        let Some(r) = &mut rows.reservation else {
            // The window has a whole alternate screen, its own or its caller's, and is
            // painted there from a blank buffer: leave none of its old rows behind.
            let (cols, height) = self.screen.terminal_size()?;
            self.capture.resize(cols, height);
            self.screen
                .tty
                .write_all(&modal_cleanup_bytes(0, height)?)?;
            self.screen.tty.flush()?;
            return Ok(self.lent_area(rows));
        };
        if self.screen.terminal_size()? != (self.screen.cols, self.screen.rows) {
            // The tty may have rewrapped the entire dialog. Re-anchor the
            // original reservation before painting history at the new width.
            self.finish_modal_rows(Some(r))?;
            // A terminal that grew may have room for the frame again. The
            // rows the dialog held on this screen are history's first.
            if self.session.as_ref().is_some_and(Session::pinned) {
                self.screen.paint_review_history(0, self.screen.top)?;
                if self.host_modal(requested)? {
                    rows.reservation = None;
                    return Ok(self.lent_area(rows));
                }
            }
            *r = plan_modal_reservation(self.screen.top, self.screen.rows, requested);
            r.transcript_end = self.screen.top;
            r.redraw_from = Some(0);
        }
        let from = r.redraw_from.unwrap_or_else(|| {
            let owned = visible_tail(&self.screen.tail, self.screen.cols, r.transcript_end).count();
            r.transcript_end - owned as u16
        });
        let start = self.screen.rows.saturating_sub(requested);
        if start < from {
            // Lifting the transcript would cover pre-session shell output.
            // Preserve it in scrollback through the ordinary reservation.
            self.screen.release_modal(r)?;
            *r = self.screen.reserve_modal_rows(requested)?;
            return Ok(self.lent_area(rows));
        }
        r.start = start;
        r.rows = self.screen.rows - start;
        r.redraw_from = Some(from);
        self.screen.paint_review_history(from, start)?;
        Ok(self.lent_area(rows))
    }

    fn dialog_mouse(&self) -> bool {
        #[cfg(feature = "live-spill")]
        {
            self.mouse.is_some()
        }
        #[cfg(not(feature = "live-spill"))]
        {
            true
        }
    }

    /// Give a blocking window's rows back and the keyboard to chat. The alternate screen, if
    /// the window had one, is left first, so what follows measures the primary screen. A
    /// dialog may have consumed every resize event while this presenter was parked, so the
    /// real tty is read before the draft is restored.
    fn finish_modal(&mut self, rows: Option<ModalRows>) -> io::Result<()> {
        self.chat_inactive = false;
        self.unhost_modal();
        // Taking the reservation drops the rest, the alternate-screen guard included.
        let reservation = rows.and_then(|rows| rows.reservation);
        let cleanup = self.finish_modal_rows(reservation.as_ref());
        let released = self.screen.tty.release();
        // A blocking panel's drag guard disables SGR reporting on drop. Its
        // lifetime is entirely inside handle_request, so the main loop never
        // observes a suspended edge; restore the session guard here too.
        #[cfg(feature = "live-spill")]
        if let Some(mouse) = &self.mouse {
            mouse.reassert();
        }
        // Last, so the primary screen was measured as at the prompt.
        if let Some(session) = &mut self.session {
            session.window_closed();
        }
        cleanup.and(released)
    }

    fn finish_modal_rows(&mut self, reservation: Option<&ModalReservation>) -> io::Result<()> {
        let (cols, rows) = self.screen.terminal_size()?;
        if (cols, rows) == (self.screen.cols, self.screen.rows) {
            return reservation
                .map_or(Ok(()), |reservation| self.screen.release_modal(reservation));
        }
        let Some(reservation) = reservation else {
            // The terminal resized while the primary screen sat behind the alternate one:
            // ask where it left the block, as a resize at the prompt does (#3014).
            self.dirty = true;
            let measured = self.measure_block_top();
            return self.resize_to(cols, rows, measured);
        };
        // A narrower inline dialog may have expanded above its old top.
        self.screen.tty.write_all(&modal_cleanup_bytes(0, rows)?)?;
        self.screen.tty.flush()?;
        // Reclaim before the resize re-anchors the block (it rebuilds the viewport).
        self.screen.reclaim_modal_rows(reservation);
        self.on_event(Event::Resize(cols, rows))
    }

    fn suspend_terminal(output: File) -> newt_core::tty::PromptWindow {
        newt_core::tty::Terminal::suspend_for_prompt_to(
            output,
            newt_core::tty::TerminalTaker::CockpitModal,
        )
    }

    fn run_bang_command(
        &mut self,
        command: &crate::OperatorCommand,
        color: bool,
        verbose: bool,
    ) -> io::Result<bool> {
        let (mut command, shell) = command.prepare()?;
        self.capture.foreground_stdio(&mut command)?;
        self.drain_pty()?;
        let result = (|| {
            let _window = Self::suspend_terminal(self.screen.tty.try_clone()?);
            self.screen.primary()?;
            let _cooked = self._raw.suspend()?;
            let mut modes_output = self.screen.tty.try_clone()?;
            let _modes = crate::RestoreOnDrop {
                restore: move || {
                    let _ = execute!(modes_output, crossterm::event::EnableBracketedPaste);
                },
            };
            self.screen.begin_command()?;
            Ok(crate::run_bang_escape_unix(command, &shell, color, verbose))
        })();
        // The foreground process and its terminal lease have both gone
        // away. Use the same exclusive reader as a primary-screen resize.
        let resumed = (|| {
            let (cols, rows) = self.screen.terminal_size()?;
            let cursor = self.screen.primary_cursor();
            self.screen.finish_command(rows, cursor)?;
            self.on_event(Event::Resize(cols, rows))?;
            self.draw()
        })();
        result.and_then(|success| resumed.map(|()| success))
    }

    /// Does this key press reach the operator's escape hatch right now?
    ///
    /// The whole precedence decision, in one readable predicate — codex's
    /// lesson (`bottom_pane/mod.rs:1310-1324`) with codex's own bug fixed. The
    /// conjuncts codex spells out by hand are rows in
    /// `assets/esc_ladder.toml`, and the claims come from accessors that live
    /// beside the state they read, so a new Esc consumer cannot be forgotten
    /// here.
    ///
    /// Two rungs are worth reading off the table rather than trusting prose:
    /// `ctrl-c` is RESERVED, so it escapes from every claim state while a turn
    /// runs and rungs 2–6 can never strand the operator; `esc` is
    /// FALLTHROUGH, so it escapes only once palette, `[y/N]`, `:`, INSERT and
    /// a pending operator have all declined.
    ///
    /// The permission modal is absent from the table because it is
    /// structurally unreachable from here, not because it was overlooked: on
    /// `SurfaceRequest::Interact` this presenter blocks INSIDE
    /// `handle_request` and never returns to `poll_keys` until the modal has
    /// answered.
    fn escapes(&self, key: &crossterm::event::KeyEvent) -> bool {
        let Some(trigger) = crate::esc_ladder::trigger_name(key) else {
            return false;
        };
        let claiming = self.editor.claim_set();
        // While switched in, the prompt is the member's, so Esc/Ctrl-C fall
        // through to the editor. Main's turn can still be interrupted after
        // switching out with the meta `m` key.
        let work_running = self.turn.is_some() && self.switch.name().is_none();
        matches!(
            crate::esc_ladder::ESC_LADDER.resolve(
                trigger,
                &precedence_ladder::Situation {
                    claiming: &claiming,
                    work_running,
                },
            ),
            precedence_ladder::Verdict::Escape { .. }
        )
    }

    /// Interrupt the running turn. The draft is kept; every press trips the
    /// same one-way `cancel` and is COUNTED for the spinner label, which
    /// acknowledges within a tick — the 1st as "interrupting…", the Nth as
    /// "×N heard — already stopping" (#2010). Same as the classic watcher.
    /// There is no second tier: the first press already drops the in-flight
    /// request and tool future, so a repeat has nothing left to force.
    ///
    /// **Private, with exactly one caller** (guard G1,
    /// `docs/decisions/key_ladder_crate.md` §5). Delete the ladder arm in
    /// `on_event` and this becomes dead code, which `cargo clippy -D warnings`
    /// fails on. That is a lint and not a theorem — making this `pub` or
    /// giving it a second caller voids it — so it is the cheap guard, not the
    /// primary one; `esc_ladder_pty_test` is the primary one.
    ///
    /// The press COUNTER lives in `newt_core::tty`, the spinner's owner,
    /// deliberately: it is what the label renders, both newt surfaces bump
    /// the same one, and `TurnEnded` is its one reset path — a copy here or
    /// inside the ladder crate would be a second count to keep in step.
    fn escape_during_turn(&mut self) {
        // Total rather than trusting the caller: `escapes` only returns true
        // while `work_running`, so this is unreachable, and an `unwrap` here
        // would be a panic waiting on a future refactor.
        let Some(turn) = self.turn.as_ref() else {
            return;
        };
        turn.cancel.store(true, Ordering::SeqCst);
        newt_core::tty::note_interrupt_press();
    }

    /// #3334: what the sub-agent list asked for. A stop is a request to the
    /// roster; a view is the member's log and what is arriving from it,
    /// read-only on the alternate screen. Nothing here sends a member input.
    fn agent_action(&mut self, action: crate::agent_list::ListAction) -> io::Result<()> {
        use crate::agent_list::ListAction;
        let Some(roster) = self.surface.roster().cloned() else {
            return Ok(());
        };
        match action {
            ListAction::Stop(id) => {
                roster.stop(id);
            }
            ListAction::StopAll => {
                roster.stop_all();
            }
            // Only noted here. `poll_keys` opens it after it lets go of stdin.
            ListAction::View(id) => self.screen.pending_view = Some(PendingView::Agent(id)),
            // #3569: a durable sub-agent takes the prompt; `main` runs on.
            ListAction::SwitchIn(id) => {
                let rows = self.switch.switch_in(&roster, id);
                if rows.is_empty() {
                    // The list is a frame old: a member that ended since is
                    // viewed rather than switched into.
                    self.screen.pending_view = Some(PendingView::Agent(id));
                }
                self.show_rows(rows)?;
            }
            ListAction::None | ListAction::Leave => {}
        }
        Ok(())
    }

    /// Commit lines to the scrollback as the session's own rows.
    fn show_rows(&mut self, lines: Vec<String>) -> io::Result<()> {
        if lines.is_empty() {
            return Ok(());
        }
        self.screen
            .insert_rows(lines.into_iter().map(String::into_bytes).collect())
    }

    /// Show a sub-agent's log and what is arriving from it, read-only, on
    /// the alternate screen, kept current at the clock's pace while it is
    /// open; then repaint. The caller must not own stdin: the view reads its
    /// own keys.
    fn view_agent(&mut self, id: u64) -> io::Result<()> {
        let Some(roster) = self.surface.roster().cloned() else {
            return Ok(());
        };
        let Some(row) = roster.row(id) else {
            return Ok(());
        };
        self.view_held(|output| {
            crate::transcript_pager::run_lines_view(
                &row.role,
                CLOCK_TICK,
                |width| crate::agent_list::view(&roster, id, width),
                output,
            )
        })
    }

    /// Lend the terminal to a local viewer while retaining incoming output.
    fn view_held(&mut self, show: impl FnOnce(File) -> io::Result<()>) -> io::Result<()> {
        let output = self.screen.tty.try_clone()?;
        let window = Self::suspend_terminal(self.screen.tty.try_clone()?);
        // The session goes on printing while the view is open: a run's line
        // as each member starts and ends. Nothing else reads its pty then,
        // and once the pty is full the session blocks, and with it the run
        // the view is showing. So a thread holds what it prints for as long
        // as the view is open, shown once the view closes.
        let stop = AtomicBool::new(false);
        let capture = &self.capture;
        let (result, held) = std::thread::scope(|scope| {
            let hold = std::thread::Builder::new()
                .name("newt-view-hold".to_string())
                .spawn_scoped(scope, || hold_until(capture, &stop))
                .ok();
            let result = {
                // Set on every way out, a panic's included: the scope waits
                // for the hold, which waits for this.
                let _stop = crate::RestoreOnDrop {
                    restore: || stop.store(true, Ordering::Release),
                };
                show(output)
            };
            let held = hold.and_then(|hold| hold.join().ok()).unwrap_or_default();
            (result, held)
        });
        drop(window);
        let cleanup = self.finish_modal(None);
        // Bound decoder work to the same pieces as a normal PTY read.
        for piece in held.chunks(8192) {
            self.show(piece)?;
        }
        self.screen.term.clear()?;
        self.draw()?;
        cleanup?;
        result
    }

    fn on_outcome(&mut self, outcome: EditorOutcome) -> io::Result<()> {
        match outcome {
            // Routed to `agent_action` by `on_event`; it needs the terminal.
            EditorOutcome::Agent(_) => {}
            EditorOutcome::Line(body) => {
                self.accept_line(body)?;
            }
            EditorOutcome::LineThenQuit(body) => {
                if !self.accept_line(body)? {
                    return Ok(());
                }
                // A line main took leaves no read pending, so this only arms
                // the quit; a line a member took leaves main's read pending, so
                // this quits now.
                self.on_outcome(EditorOutcome::EndAndQuit)?;
            }
            EditorOutcome::EndAndQuit => {
                if let Some(reply) = self.pending_read.take() {
                    self.close();
                    let _ = reply.send(Ok(ReadOutcome::EndAndQuit));
                } else {
                    self.surface.arm_end_quit();
                }
            }
            EditorOutcome::Tab(action) => {
                // Only the session can act on it, and only when it is
                // listening. Mid-turn tab motions wait for the persistent-
                // editor follow-up that lets a turn switch under a running
                // agent; here they are simply not taken.
                if let Some(reply) = self.pending_read.take() {
                    let _ = reply.send(Ok(ReadOutcome::Tab(action)));
                }
            }
            // The idle editor can paint before ReadLine arrives. close()
            // answers a pending read or carries EOF to the next one.
            EditorOutcome::Eof => self.close(),
        }
        Ok(())
    }

    /// Only the mounted session defers its echo and reset. A channel can
    /// close while the operator is editing. A refused handoff leaves both
    /// the text and the selection in the same editor.
    fn accept_line(&mut self, body: String) -> io::Result<bool> {
        if !self.screen.defers_submission() {
            return Ok(self.submit(body));
        }
        #[cfg(feature = "live-spill")]
        if let Some(archive) = self
            .spills
            .clone()
            .filter(|_| !crate::chat::is_command(&crate::chat::operator_task(&body)))
        {
            use crate::session_history::Submission;
            let submitted = archive
                .enable_history()
                .prompt(&body, || self.submit(body.clone()));
            let echo = match submitted {
                Submission::Rejected => return Ok(false),
                Submission::Recorded => None,
                Submission::Echo => Some(body.as_str()),
            };
            self.editor.accept_submission(&mut self.screen, echo)?;
            return Ok(true);
        }
        if !self.submit(body.clone()) {
            return Ok(false);
        }
        self.editor
            .accept_submission(&mut self.screen, Some(&body))?;
        Ok(true)
    }

    /// The session is about to serve `line`. It runs it as a command when it reads it as one,
    /// and then the windows it opens are the operator's (#3056).
    fn hand_over(&mut self, line: &str) {
        let task = crate::chat::operator_task(line);
        self.serving_command = task.starts_with('/');
        if !matches!(task.as_str(), "" | "exit" | "quit") && !crate::chat::is_command(&task) {
            self.working_since.get_or_insert_with(Instant::now);
        }
    }

    /// A submitted line: the session's if it is waiting for one, otherwise
    /// queued for the next `ReadLine`. Receiving it later never echoes it.
    fn submit(&mut self, body: String) -> bool {
        match self.switch.route(self.surface.flock(), &body) {
            crate::flock_view::Routed::Exit => {
                self.close();
                return false;
            }
            crate::flock_view::Routed::Main => {}
            crate::flock_view::Routed::Sent => return true,
            crate::flock_view::Routed::Gone(ended) => {
                let rows = ended.handoff(self.surface.roster());
                let _ = self.show_rows(rows);
                return false;
            }
        }
        if let Some(reply) = self.pending_read.take() {
            self.hand_over(&body);
            if reply.send(Ok(ReadOutcome::Line(body))).is_err() {
                self.serving_command = false;
                if self.turn.is_none() {
                    self.working_since = None;
                }
                return false;
            }
        } else {
            self.queued.push(body, self.turn.is_some());
            self.screen.queued = self.queued.len();
            // #3370: while sub-agents run, `main` takes no turn, so what was
            // just typed would meet silence until the run ends. Ask the run
            // for its status; it answers at its next tick, without a model.
            if let Some(roster) = self.surface.roster() {
                roster.ask_if_live();
            }
        }
        true
    }

    /// The operator is leaving. A turn in the way is stopped as Ctrl-C stops
    /// it, nothing queued behind it will run, and from here the prompt takes
    /// no input and the status row says so until the session has ended. An
    /// exit typed mid-turn used to wait in the queue as one more chat line.
    fn close(&mut self) {
        self.closing = Some(Instant::now());
        if let Some(reply) = self.pending_read.take() {
            let _ = reply.send(Ok(ReadOutcome::Eof));
        }
        self.queued.clear();
        self.screen.queued = 0;
        if let Some(turn) = &self.turn {
            turn.cancel.store(true, Ordering::SeqCst);
            newt_core::tty::note_interrupt_press();
        }
        self.dirty = true;
    }

    /// The queued chip follows the backlog: a line the agent read mid-turn
    /// (#3772) leaves it without a request or a key to say so.
    fn sync_queued(&mut self) {
        let waiting = self.queued.waiting();
        if waiting != self.screen.queued {
            self.screen.queued = waiting;
            self.dirty = true;
        }
    }

    /// Since when the turn has worked. With a window hosted in the frame it waits for the
    /// operator instead, and this thread, which is in the window, moves no clock: the footer
    /// under it is a picture taken when the window was last measured.
    fn working(&self) -> Option<Instant> {
        self.working_since.filter(|_| !self.hosting())
    }

    fn status_rows(&self) -> u16 {
        u16::from(
            self.working().is_some()
                || self.closing.is_some()
                || activity::has_output(self.stream.partial())
                || !self.queued.is_empty(),
        )
    }

    /// The modal's raw-mode guard restores cooked mode when a `PromptWindow`
    /// closes; re-assert raw on that edge so keys keep arriving unbuffered.
    fn sync_modal_edge(&mut self) {
        let suspended = self.arbiter.suspended();
        if self.was_suspended != suspended {
            // NO RE-ASSERT ANY MORE (#1925). This used to call
            // `enable_raw_mode()` here, and its own comment said why it was
            // only belt and braces: "the modal restores the exact prior
            // termios itself now, but a stray `disable_raw_mode` anywhere
            // would otherwise leave us cooked."
            //
            // Both halves have since been closed. #1905 put every modal guard
            // on `RawModeGuard`, so a modal closing inside a raw cockpit hands
            // back RAW — what it found. And this file was the last production
            // member of the `raw-mode owners outside RawModeGuard` category, so
            // "a stray disable_raw_mode anywhere" cannot be added without
            // tripping the ratchet.
            //
            // A re-assert is also the one thing `RawModeGuard` deliberately
            // cannot express: it captures on construction and restores on
            // drop, and an `ensure_raw()` would capture the CURRENT mode as
            // "prior" — which, at the exact moment you would want to call it,
            // is the cooked mode you are trying to undo. The right answer was
            // to stop needing it, not to widen the type.
            // Repaint from nothing: whatever the modal (or the kernel's echo,
            // before that was fixed) put on our rows, ratatui's diff must not
            // be allowed to believe it is still ours.
            let _ = self.screen.term.clear();
            self.dirty = true;
            // A panel or a child program turns mouse reporting off as it leaves.
            #[cfg(feature = "live-spill")]
            if let (false, Some(mouse)) = (suspended, &self.mouse) {
                mouse.reassert();
            }
        }
        self.was_suspended = suspended;
    }

    fn draw(&mut self) -> io::Result<()> {
        if let Some(cols) = self.screen.primary_growth() {
            self.resize_to(cols, self.screen.rows, Some(self.screen.top))?;
        }
        // Show settled reports and plans even if no more PTY bytes arrive.
        #[cfg(feature = "live-spill")]
        if self.session.as_ref().is_some_and(Session::transcript_ready) {
            self.publish_session()?;
        }
        // #3334: the list shows the roster as of this frame. The clock tick
        // already redraws, so a running sub-agent's row moves by itself.
        if let Some(roster) = self.surface.roster().cloned() {
            let news = self.switch.news(&roster);
            self.show_rows(news)?;
        }
        let mut agents = self.surface.agent_list();
        if let Some(headline) = self
            .switch
            .headline(&crate::prefix::chord_label(crate::prefix::current()))
        {
            agents.headline = Some(headline);
        }
        self.editor.set_agents(agents);
        // Whatever the session is still printing on its own line comes first.
        if !activity::has_output(self.stream.partial()) {
            self.screen.status = activity::row(
                self.working(),
                self.closing,
                Instant::now(),
                newt_core::tty::interrupt_presses(),
            );
        }
        let (editor_rows, status_rows) = self.block_heights(self.screen.cols, self.screen.rows);
        let reading = self.session.as_ref().is_some_and(Session::reading_history);
        #[cfg(feature = "live-spill")]
        let reading = self.use_reader(editor_rows, status_rows)? || reading;
        if (!self.chat_inactive || self.hosting()) && self.closing.is_none() && reading {
            self.screen.inspect_on(editor_rows, status_rows)?;
        } else {
            self.screen.primary()?;
            let plan_rows = self.session.as_ref().map_or(0, Session::plan_rows);
            self.screen
                .relayout_with_plan(editor_rows, status_rows, plan_rows)?;
        }
        let chrome = self.surface.chrome();
        #[cfg(feature = "live-spill")]
        let chrome = Chrome {
            mouse_handed_back: self.mouse_handed_back && self.closing.is_none(),
            ..chrome
        };
        let live = self.session.as_ref().map(|s| (s, self.turn.is_some()));
        self.screen
            .draw(&self.editor, chrome, self.chat_inactive, live)?;
        self.dirty = false;
        self.last_draw = Instant::now();
        // The startup view occupies the entire terminal. Wait until the
        // footer has its real height and an open inspector has closed, so
        // both the launch banner and the saved exchange stay on screen.
        if !self.chat_inactive
            && !self
                .session
                .as_ref()
                .is_some_and(|s| s.starting() || s.inspecting())
        {
            if let Some(notice) = self.pending_resume.take() {
                let hint = self.session.as_ref().and_then(Session::transcript_hint);
                let rows = notice.lines(
                    self.screen.cols.into(),
                    self.screen.rows.into(),
                    hint.as_deref(),
                );
                self.transcript(rows.into_iter().map(String::into_bytes).collect())?;
                self.dirty = true;
            }
        }
        // A restored or just-finished plan may have no more PTY output.
        if self.session.as_ref().is_some_and(Session::plan_ready) {
            self.publish_session()?;
            self.dirty = true;
        }
        Ok(())
    }
}

/// Is the cockpit usable here? Rich surface already chosen by the caller;
/// this adds the pty preconditions: both stdio halves are terminals (the
/// same predicate `LineCaps` uses) and no protocol channel on fd 1.
pub(crate) fn supported() -> bool {
    use std::io::IsTerminal as _;
    io::stdin().is_terminal()
        && io::stdout().is_terminal()
        && !newt_core::tty::protocol_mode()
        && std::env::var_os("NEWT_NO_COCKPIT").is_none()
}

// Test screens lease the process-global arbiter until they drop. Keep the whole
// module on its existing serial lane, including future callers of the helpers.
#[cfg_attr(test, serial_test::serial(tty_arbiter))]
#[cfg(test)]
mod tests {
    /// A real Ctrl-D used to vanish during setup or before the first read.
    /// Ground the input gate and verify that a true failure still prints.
    #[test]
    #[ignore = "real-PTY acceptance tier; weekly, release, and scoped PTY CI only"]
    fn rich_startup_preserves_exit_and_reports_disconnects() {
        for mode in ["before_connect", "connecting", "ready", "disconnect"] {
            crate::interaction_view_pty_test::drive_cockpit_case(&format!("rich_exit_{mode}"));
        }
    }

    /// #3794. Queuing a long paste then shrinking below the width of
    /// the pending count used to underflow its right-aligned column.
    #[test]
    fn a_queued_draft_never_overflows_the_resized_status_row() {
        for width in 0..40 {
            for queued in [0, 1, 347, usize::MAX] {
                let chip = super::queue_chip(queued, width);
                assert!(newt_core::tty::str_width(&chip) <= width);
                assert_eq!(chip.is_empty(), width == 0 || queued == 0);
            }
        }
        assert_eq!(super::queue_chip(2, 9), "+2");
        assert_eq!(super::queue_chip(2, 80), " ⏎ queued: 2");
    }

    /// **The presenter USES the guard** (#1925), which the PTY tests cannot
    /// show. They prove `RawModeGuard` restores; a guard that is correct and
    /// unused is exactly the state these files were in before #1897.
    ///
    /// Counts CALL FORMS, never names: this file's doc comments discuss
    /// `enable_raw_mode()` and `disable_raw_mode` precisely because they
    /// explain why neither is called any more, and a name-based count would
    /// read its own explanation as a violation.
    #[test]
    fn the_cockpit_takes_raw_mode_only_through_the_guard() {
        let src = crate::production_source(include_str!("presenter.rs"));
        for call in [
            "enable_raw_mode()?",
            "enable_raw_mode();",
            "disable_raw_mode();",
        ] {
            assert_eq!(
                src.matches(call).count(),
                0,
                "`{call}` is a second raw-mode owner on crossterm's \
                 process-global; the cockpit takes raw through RawModeGuard"
            );
        }
        assert!(
            src.contains("_raw: newt_core::tty::raw_mode::RawModeGuard"),
            "the session must HOLD a RawModeGuard"
        );
    }

    /// The field order IS the restore order, and it is the half a reader can
    /// get wrong silently: fields drop in declaration order, so `_restore`
    /// (line wrap, bracketed paste, cursor) must come BEFORE `_raw`, or line
    /// discipline is handed back while paste markers are still armed (#1901).
    #[test]
    fn the_escape_restores_are_declared_before_raw_mode() {
        let src = crate::production_source(include_str!("presenter.rs"));
        let restore = src
            .find("    _restore: crate::RestoreOnDrop<fn()>,")
            .expect("the escape-sequence guard is a field");
        let raw = src
            .find("    _raw: newt_core::tty::raw_mode::RawModeGuard,")
            .expect("raw mode is a field");
        assert!(
            restore < raw,
            "_restore must be declared before _raw so the escape restores run \
             first; swapping them inverts the teardown order silently"
        );
    }

    use super::*;

    /// The geometry that has to be exactly right: where the block lands after
    /// `k` rows are written from `top` on a `rows`-high screen.
    #[test]
    fn insert_plan_below_the_fold_moves_the_block_down_without_scrolling() {
        // Screen 24 rows, block 4 rows at top=10, insert 3 rows.
        // Rows land at 10,11,12; block moves to 13; nothing scrolls.
        assert_eq!(
            plan_insert(10, 4, 24, 3),
            InsertPlan {
                extra_scroll: 0,
                new_top: 13
            }
        );
    }

    /// #3860. A whole report can exceed a terminal coordinate. The old
    /// per-read limit dropped the entire document and the following summary.
    #[test]
    #[serial_test::serial(tty_arbiter)]
    fn report_and_completion_survive_more_rows_than_a_terminal_coordinate() {
        let (mut screen, log) = screen_with_block(80, 24, 21, 3, &[], (0, 21));
        let mut rows = vec![vec![]; usize::from(u16::MAX)];
        rows[0] = b"Report start".to_vec();
        rows.push(b"+ OK render_report".to_vec());
        screen.insert_rows(rows).unwrap();
        let text = log.text();
        assert_eq!(text.matches("Report start").count(), 1);
        assert_eq!(text.matches("+ OK render_report").count(), 1);
        assert_eq!(screen.top, 21);
    }

    #[test]
    fn insert_plan_at_the_bottom_scrolls_by_exactly_the_rows_written() {
        // Block already at the bottom (top = 24-4 = 20). 3 rows written from
        // 20 land at 20,21,22 (no scroll yet); the block wants row 20 back,
        // so scroll 3 more.
        assert_eq!(
            plan_insert(20, 4, 24, 3),
            InsertPlan {
                extra_scroll: 3,
                new_top: 20
            }
        );
    }

    #[test]
    fn insert_plan_overshooting_the_screen_scrolls_the_overshoot_plus_the_block() {
        // top=20, block 4, screen 24, insert 10 rows: rows 20..23 fill the
        // screen, 6 more scroll as they are written (last row is 23), then
        // the block needs 4 rows → 4 more.
        assert_eq!(
            plan_insert(20, 4, 24, 10),
            InsertPlan {
                extra_scroll: 4,
                new_top: 20
            }
        );
    }

    #[test]
    fn insert_plan_crossing_the_fold_scrolls_only_what_does_not_fit() {
        // top=18, block 4, screen 24 (floor 20), insert 4: rows at 18..21,
        // block wants 22 but floor is 20 → scroll 2.
        assert_eq!(
            plan_insert(18, 4, 24, 4),
            InsertPlan {
                extra_scroll: 2,
                new_top: 20
            }
        );
    }

    #[test]
    fn modal_reservation_occludes_the_chat_block() {
        assert_eq!(
            plan_modal_reservation(20, 24, 5),
            ModalReservation {
                start: 19,
                rows: 5,
                chat_visible: false,
                transcript_end: 19,
                redraw_from: None,
            }
        );
        assert_eq!(
            plan_modal_reservation(3, 7, 8),
            ModalReservation {
                start: 0,
                rows: 7,
                chat_visible: false,
                transcript_end: 0,
                redraw_from: None,
            },
            "a short terminal gives the blocking modal the whole screen"
        );
        assert_eq!(
            plan_modal_reservation(0, 4, 2),
            ModalReservation {
                start: 2,
                rows: 2,
                chat_visible: false,
                transcript_end: 0,
                redraw_from: None,
            }
        );
    }

    /// #3014 mocked tier: the cursor the terminal reports locates the block it left behind
    /// (what the resize must erase), and a GROW pins the block to the new bottom whatever
    /// the terminal did (maintainer decision on item 2). Without a grow, the block's top
    /// follows the measured position.
    #[test]
    fn a_resize_follows_the_cursor_the_terminal_reports_not_a_guess() {
        // A 24-row screen, a 4-row block at the bottom (top 20) with the caret on its
        // second row (offset 1), grown to 34 rows.
        let (old_top, offset, old_rows, new_rows, new_h) = (20u16, 1u16, 24u16, 34u16, 4u16);
        let below = block_top_from_reply(old_top + offset, offset);
        assert_eq!(below, Some(20));
        let pulled = block_top_from_reply(old_top + offset + 10, offset);
        assert_eq!(pulled, Some(30));
        // A grow pins to the bottom (30) for a terminal that adds rows below, one that
        // pulls scrollback down, and one that never answers.
        for measured in [below, pulled, None] {
            assert_eq!(
                resize_new_top(measured.unwrap_or(old_top), old_rows, new_rows, new_h),
                30
            );
        }
        // Not a grow: the measured position stands while it fits...
        assert_eq!(resize_new_top(12, 34, 34, 4), 12);
        // ...and a measured top that no longer fits the shrunk screen is clamped.
        assert_eq!(resize_new_top(30, 34, 24, 4), 20);
        // A reply above the caret's own offset cannot be this block's.
        assert_eq!(block_top_from_reply(0, 3), None);
    }

    /// A screen over the in-memory writer with a painted block, for driving
    /// `resize` and reading the bytes it wrote.
    pub(super) fn screen_with_block(
        cols: u16,
        rows: u16,
        top: u16,
        block_h: u16,
        widths: &[usize],
        (caret_x, caret_y): (u16, u16),
    ) -> (Screen<Boundaries>, Boundaries) {
        let log = Boundaries::default();
        let screen = screen_on(
            (log.clone(), log.clone()),
            cols,
            rows,
            top,
            block_h,
            widths,
            (caret_x, caret_y),
        );
        (screen, log)
    }

    /// The same painted-block screen with two writers to one sink. Grounding
    /// tests use terminal handles; unit guards use the in-memory writer.
    pub(super) fn screen_on<W: Write>(
        (file, backend_file): (W, W),
        cols: u16,
        rows: u16,
        top: u16,
        block_h: u16,
        widths: &[usize],
        (caret_x, caret_y): (u16, u16),
    ) -> Screen<W> {
        assert!(
            serial_test::is_locked_serially(Some("tty_arbiter")),
            "test screens require the tty_arbiter lock for their entire lifetime"
        );
        let tty = WrapFence::new(file);
        let caret = CaretCell::new(std::sync::atomic::AtomicU32::new(NO_CARET));
        let backend = CaretBackend {
            inner: CrosstermBackend::new(WrapFence {
                file: backend_file,
                state: Arc::clone(&tty.state),
            }),
            caret: Arc::clone(&caret),
        };
        let term = Terminal::with_options(
            backend,
            TerminalOptions {
                viewport: Viewport::Fixed(Rect::new(0, top, cols, block_h)),
            },
        )
        .unwrap();
        let region = newt_core::tty::Terminal::lease_region(
            block_region(top, block_h),
            newt_core::tty::OnCollision::Refuse,
        )
        .expect("the test owns these rows");
        Screen {
            tty,
            term,
            caret,
            caret_frame: Some(CaretFrame {
                top,
                block_h,
                cols,
                rows,
                y: caret_y,
                x: caret_x,
            }),
            can_query_cursor: true,
            anchor_footer: false,
            banner: Default::default(),
            padding: 0,
            covered: Vec::new(),
            inspection: None,
            inspection_dirty: false,
            cols,
            rows,
            top,
            block_h,
            status_rows: 1,
            status_lingers: false,
            status: Vec::new(),
            queued: 0,
            region,
            painted_widths: widths.to_vec(),
            tail: VecDeque::new(),
            tail_base: 0,
            pending_view: None,
            #[cfg(feature = "live-spill")]
            open: Vec::new(),
            #[cfg(feature = "live-spill")]
            disclosures: Vec::new(),
            #[cfg(feature = "live-spill")]
            pointer: Default::default(),
            #[cfg(feature = "live-spill")]
            scrollback: Default::default(),
        }
    }

    /// Expanding the plan used to cover the newest reply, even when the
    /// transcript had room to move. The plan stays in the main viewport.
    #[test]
    fn plan_growth_keeps_the_last_reply_in_the_primary_transcript() {
        let (mut screen, log) = screen_with_block(40, 14, 10, 4, &[], (0, 10));
        screen.anchor_footer = true;
        screen
            .tail
            .extend([b"question".to_vec(), b"reply".to_vec()]);
        for _ in 0..3 {
            screen.relayout_with_plan(8, 1, 6).unwrap();
            assert!(screen.covered.is_empty());
            assert_eq!(screen.tail.back().unwrap(), b"reply");
            assert_eq!(screen.top, 5);
            screen.relayout_with_plan(3, 1, 1).unwrap();
            assert_eq!(screen.top, 10);
        }
        assert!(!log.text().contains("reply"), "never print a second copy");
    }

    /// #3793. An inspector can fill the entire pane. Closing it or
    /// publishing the next line must leave one copy of each committed row
    /// across the visible screen and native history, and no live editor.
    #[test]
    #[ignore = "real tmux terminal; weekly/release real-resource tier"]
    fn a_real_terminal_keeps_session_history_once_across_inspection() {
        let Some(term) = RealTerminal::open() else {
            return;
        };
        let mut screen = screen_on((term.tty(), term.tty()), 80, 24, 0, 3, &[2, 2, 2], (2, 1));
        screen.anchor_footer = true;
        screen
            .insert_rows((0..35).map(|n| format!("T{n:02}").into_bytes()).collect())
            .unwrap();
        for extra in [5, 21, 21] {
            screen.relayout(2 + extra, 1).unwrap();
            term.paint_block(screen.top, screen.block_h);
            if extra == 21 {
                screen.insert_rows(vec![b"progress".to_vec()]).unwrap();
            }
            screen.relayout(2, 1).unwrap();
        }
        term.paint_block(screen.top, 3);
        let history = term.history(|rows| rows.len() == 24 && rows[23] == "B2");
        let expected: Vec<String> = (0..35).map(|n| format!("T{n:02}")).collect();
        assert_eq!(transcript_rows(&history), expected, "{history:?}");
        assert_eq!(
            history.iter().filter(|r| r.as_str() == "progress").count(),
            2,
            "{history:?}"
        );
        assert_eq!(
            history.iter().filter(|r| r.starts_with('B')).count(),
            3,
            "{history:?}"
        );
        assert_eq!(history[history.len() - 4], "progress", "{history:?}");
    }

    /// Reopening a folded plan used to send five blank rows to native
    /// history on every click. Preserve the complete transcript and its
    /// length, including when a reply arrives between clicks.
    #[test]
    #[ignore = "real tmux terminal; weekly/release real-resource tier"]
    fn a_real_terminal_does_not_archive_padding_when_toggling_a_plan() {
        let Some(term) = RealTerminal::open() else {
            return;
        };
        let mut screen = screen_on((term.tty(), term.tty()), 80, 24, 0, 8, &[], (0, 1));
        screen.anchor_footer = true;
        screen
            .insert_rows((0..30).map(|n| format!("T{n:02}").into_bytes()).collect())
            .unwrap();
        term.paint_block(screen.top, screen.block_h);
        let before = term.history(|rows| rows[23] == "B7");
        for _ in 0..3 {
            screen.relayout_with_plan(2, 1, 1).unwrap();
            term.paint_block(screen.top, screen.block_h);
            screen.relayout_with_plan(7, 1, 6).unwrap();
            term.paint_block(screen.top, screen.block_h);
        }
        let after = term.history(|rows| rows[23] == "B7");
        assert_eq!(after, before);
        screen.relayout_with_plan(2, 1, 1).unwrap();
        screen
            .insert_rows((30..38).map(|n| format!("T{n:02}").into_bytes()).collect())
            .unwrap();
        screen.relayout_with_plan(7, 1, 6).unwrap();
        term.paint_block(screen.top, screen.block_h);
        let rows = term.history(|rows| rows[15] == "T37" && rows[23] == "B7");
        assert_eq!(
            transcript_rows(&rows),
            (0..38).map(|n| format!("T{n:02}")).collect::<Vec<_>>()
        );
    }

    /// A real terminal for grounding the mocked resize and relayout tests: a detached
    /// tmux server on its own socket and no config, one 80x24 pane running `sleep`.
    /// The screen under test writes straight to the pane's tty, tmux resizes it, and
    /// `capture-pane` reads back what an operator would see.
    pub(super) struct RealTerminal {
        socket: String,
    }

    impl RealTerminal {
        /// `None` (the test skips) where tmux is not installed.
        pub(super) fn open() -> Option<Self> {
            let socket = format!("newt-presenter-{}", std::process::id());
            let term = Self { socket };
            let started = std::process::Command::new("tmux")
                .args(["-L", &term.socket, "-f", "/dev/null", "new-session", "-d"])
                .args(["-x", "80", "-y", "24", "sleep", "600"])
                .status();
            match started {
                Ok(status) if status.success() => Some(term),
                _ => {
                    eprintln!("skip: tmux is not available");
                    None
                }
            }
        }

        pub(super) fn tmux(&self, args: &[&str]) -> String {
            let output = std::process::Command::new("tmux")
                .args(["-L", &self.socket])
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "tmux {args:?}: {output:?}");
            String::from_utf8_lossy(&output.stdout).into_owned()
        }

        pub(super) fn tty(&self) -> std::fs::File {
            let path = self.tmux(&["display-message", "-p", "#{pane_tty}"]);
            std::fs::OpenOptions::new()
                .write(true)
                .open(path.trim())
                .unwrap()
        }

        /// Write `bytes` and wait until tmux has parsed them: a marker cursor move
        /// sent last is visible in `cursor_x` only once everything before it is.
        fn write(&self, bytes: &str) {
            use std::io::Write as _;
            let mut tty = self.tty();
            tty.write_all(bytes.as_bytes()).unwrap();
            tty.flush().unwrap();
        }

        fn rows(&self, rows: u16) {
            self.tmux(&["resize-window", "-y", &rows.to_string()]);
        }

        pub(super) fn cursor_row(&self) -> u16 {
            self.tmux(&["display-message", "-p", "#{cursor_y}"])
                .trim()
                .parse()
                .unwrap()
        }

        /// The visible rows, top to bottom, once `ready` holds (tmux parses pane
        /// output on its own thread, so a capture can race the write before it).
        pub(super) fn screen(&self, ready: impl Fn(&[String]) -> bool) -> Vec<String> {
            let mut rows = Vec::new();
            for _ in 0..200 {
                rows = self
                    .tmux(&["capture-pane", "-p"])
                    .lines()
                    .map(|row| row.trim_end().to_string())
                    .collect();
                if ready(&rows) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            rows
        }

        /// Every row tmux holds: its scrollback, then the visible screen, once
        /// `ready` holds for the visible screen (#3144 reads the history, which the
        /// grounds above never did: they read the screen, or cleared the history).
        pub(super) fn history(&self, ready: impl Fn(&[String]) -> bool) -> Vec<String> {
            self.screen(ready);
            self.tmux(&["capture-pane", "-p", "-S", "-"])
                .lines()
                .map(|row| row.trim_end().to_string())
                .collect()
        }

        /// 21 transcript rows `T00`..`T20`, then a 3-row block on the bottom rows of
        /// an 80x24 screen with the caret on its middle row, as the cockpit leaves it.
        fn paint_transcript_and_block(&self) {
            let transcript: String = (0..21).map(|n| format!("T{n:02}\r\n")).collect();
            self.write(&format!("\x1b[H\x1b[J{transcript}"));
            self.paint_block(21, 3);
        }

        pub(super) fn paint_block(&self, top: u16, height: u16) {
            let rows: String = (0..height)
                .map(|n| format!("\x1b[{};1HB{n}", top + n + 1))
                .collect();
            self.write(&format!("{rows}\x1b[{};3H", top + 2));
        }
    }

    impl Drop for RealTerminal {
        fn drop(&mut self) {
            let _ = std::process::Command::new("tmux")
                .args(["-L", &self.socket, "kill-server"])
                .output();
        }
    }

    pub(super) fn transcript_rows(screen: &[String]) -> Vec<&str> {
        screen
            .iter()
            .map(String::as_str)
            .filter(|row| row.starts_with('T'))
            .collect()
    }

    /// Grounds `a_grow_slides_the_transcript_down_with_the_block`, which only checks
    /// the bytes written. Here a real terminal grows by 8 rows and shrinks back, as a
    /// dragged pane edge does. Every transcript row must still be on screen, ending on
    /// the row above the block. Before the slide, the shrink scrolled 8 of them away
    /// and left 8 blank rows in their place.
    #[test]
    #[ignore = "real tmux terminal; weekly/release real-resource tier"]
    fn a_real_terminal_keeps_the_transcript_through_a_grow_and_shrink() {
        let Some(term) = RealTerminal::open() else {
            return;
        };
        term.paint_transcript_and_block();
        term.screen(|rows| rows.get(23).is_some_and(|row| row == "B2"));
        let mut screen = screen_on((term.tty(), term.tty()), 80, 24, 21, 3, &[2, 2, 2], (2, 22));

        term.rows(32);
        let measured = term.cursor_row() - 1;
        screen.resize(80, 32, 2, 1, Some(measured)).unwrap();
        assert_eq!(screen.top, 29, "the block is pinned to the new bottom");
        term.paint_block(screen.top, 3);
        let grown = term.screen(|rows| rows.get(31).is_some_and(|row| row == "B2"));
        assert_eq!(
            grown[28], "T20",
            "the transcript ends above the block: {grown:#?}"
        );

        screen.caret_frame = Some(CaretFrame {
            top: 29,
            block_h: 3,
            cols: 80,
            rows: 32,
            y: 30,
            x: 2,
        });
        term.rows(24);
        let measured = term.cursor_row() - 1;
        screen.resize(80, 24, 2, 1, Some(measured)).unwrap();
        term.paint_block(screen.top, 3);
        let shrunk = term.screen(|rows| rows.len() == 24 && rows[23] == "B2");
        assert_eq!(screen.top, 21);
        assert_eq!(
            transcript_rows(&shrunk).len(),
            21,
            "transcript lost: {shrunk:#?}"
        );
        assert_eq!(shrunk[20], "T20", "{shrunk:#?}");
    }

    /// Grounds `a_grow_repaints_the_rows_a_shrink_scrolled_away`, which only checks the
    /// bytes written. Here a real terminal holding 30 transcript rows shrinks from 24
    /// rows to 10 and grows back, as a pane edge dragged up and down does. tmux pulls its
    /// history back down on a grow and the recorded terminal does not, so the history is
    /// cleared after the shrink: tmux then adds the new rows at the bottom, and without
    /// the repaint the 14 rows above `T23` stay blank (the live recording of 2026-11-13).
    #[test]
    #[ignore = "real tmux terminal; weekly/release real-resource tier"]
    fn a_real_terminal_shows_the_transcript_again_after_a_shrink_and_grow() {
        let Some(term) = RealTerminal::open() else {
            return;
        };
        term.write("\x1b[H\x1b[J");
        term.paint_block(0, 3);
        let mut screen = screen_on((term.tty(), term.tty()), 80, 24, 0, 3, &[2, 2, 2], (2, 1));
        let transcript = (0..30).map(|n| format!("T{n:02}").into_bytes()).collect();
        screen.insert_rows(transcript).unwrap();
        assert_eq!(screen.top, 21);
        term.paint_block(screen.top, 3);
        let full = term.screen(|rows| rows.get(23).is_some_and(|row| row == "B2"));
        assert_eq!((full[0].as_str(), full[20].as_str()), ("T09", "T29"));

        for rows in [10, 24] {
            screen.painted_widths = vec![2, 2, 2];
            screen.caret_frame = Some(CaretFrame {
                top: screen.top,
                block_h: 3,
                cols: 80,
                rows: screen.rows,
                y: screen.top + 1,
                x: 2,
            });
            term.rows(rows);
            let measured = term.cursor_row() - 1;
            screen.resize(80, rows, 2, 1, Some(measured)).unwrap();
            term.paint_block(screen.top, 3);
            term.tmux(&["clear-history"]);
        }
        let back = term.screen(|rows| rows.len() == 24 && rows[23] == "B2");
        let expected: Vec<String> = (9..30).map(|n| format!("T{n:02}")).collect();
        assert_eq!(back[..21], expected, "{back:#?}");
    }

    /// #3143, decided 2026-11-21: the grow repaint stays and its cost is accepted. A
    /// terminal that keeps its scrollback and adds rows at the bottom on a grow (the
    /// recorded one; tmux does once its history is cleared) already holds every row a
    /// shrink scrolled away, and the repaint writes those rows above the block again, so
    /// each is held twice. This pins that cost so it cannot grow unnoticed: for a 24-row
    /// pane shrunk to 10 and grown back, exactly the 14 rows the shrink scrolled away are
    /// held twice, and no other row is. A change that removes the duplicates fails here
    /// on purpose, and should replace the numbers with zero.
    #[test]
    #[ignore = "real tmux terminal; weekly/release real-resource tier"]
    fn a_real_terminal_holds_exactly_the_scrolled_away_rows_twice_after_a_shrink_and_grow() {
        let Some(term) = RealTerminal::open() else {
            return;
        };
        term.write("\x1b[H\x1b[J");
        term.paint_block(0, 3);
        let mut screen = screen_on((term.tty(), term.tty()), 80, 24, 0, 3, &[2, 2, 2], (2, 1));
        let transcript = (0..30).map(|n| format!("T{n:02}").into_bytes()).collect();
        screen.insert_rows(transcript).unwrap();
        term.paint_block(screen.top, 3);
        term.screen(|rows| rows.get(23).is_some_and(|row| row == "B2"));

        let mut kept = Vec::new();
        for rows in [10, 24] {
            screen.painted_widths = vec![2, 2, 2];
            screen.caret_frame = Some(CaretFrame {
                top: screen.top,
                block_h: 3,
                cols: 80,
                rows: screen.rows,
                y: screen.top + 1,
                x: 2,
            });
            term.rows(rows);
            let measured = term.cursor_row() - 1;
            screen.resize(80, rows, 2, 1, Some(measured)).unwrap();
            term.paint_block(screen.top, 3);
            if rows == 10 {
                // Everything above the 10 visible rows is what the terminal keeps.
                let held = term.history(|rows| rows.len() == 10 && rows[9] == "B2");
                kept = held[..held.len() - 10].to_vec();
            }
            term.tmux(&["clear-history"]);
        }
        let back = term.screen(|rows| rows.len() == 24 && rows[23] == "B2");
        let twice: Vec<String> = transcript_rows(&back)
            .into_iter()
            .filter(|row| kept.iter().any(|held| held == row))
            .map(str::to_string)
            .collect();
        let expected: Vec<String> = (9..23).map(|n| format!("T{n:02}")).collect();
        assert_eq!(twice, expected, "kept {kept:?}, back {back:#?}");
    }

    /// The live recording of 2026-11-13: a pane dragged small and then large again came
    /// back with only the rows that fit the small pane, under blank rows. The rows the
    /// shrink scrolled away are repainted from the transcript this screen inserted.
    #[test]
    fn a_grow_repaints_the_rows_a_shrink_scrolled_away() {
        let tail: VecDeque<Row> = (0..30).map(|n| format!("T{n:02}").into_bytes()).collect();
        // 7 rows were on screen above the block; 21 are above it after the grow.
        let bytes = reveal_bytes(&tail, 80, 21, 7).unwrap();
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("\x1b[21;1H\x1b[2KT29"), "{text:?}");
        assert!(text.contains("\x1b[1;1H\x1b[2KT09"), "{text:?}");
        assert!(!text.contains("T08"), "only the rows that fit: {text:?}");
        // A row wider than the screen takes the rows it wraps onto.
        let wide: VecDeque<Row> = [b"T00".to_vec(), b"abcdef".to_vec()].into();
        let text = String::from_utf8_lossy(&reveal_bytes(&wide, 4, 3, 0).unwrap()).into_owned();
        for row in [
            "\x1b[1;1H\x1b[2KT00",
            "\x1b[2;1H\x1b[2Kabcd",
            "\x1b[3;1H\x1b[2Kef",
        ] {
            assert!(text.contains(row), "{row:?} in {text:?}");
        }
        // Nothing this screen wrote is hidden: rows it did not write are left alone.
        assert!(reveal_bytes(&tail, 80, 21, 30).unwrap().is_empty());
        assert!(reveal_bytes(&VecDeque::new(), 80, 21, 7)
            .unwrap()
            .is_empty());

        // Through `resize`: 30 rows inserted on a 24-row screen, shrunk to 10, grown back.
        let (mut screen, log) = screen_with_block(80, 24, 0, 3, &[2, 2, 2], (2, 1));
        let transcript = (0..30).map(|n| format!("T{n:02}").into_bytes()).collect();
        screen.insert_rows(transcript).unwrap();
        screen.resize(80, 10, 2, 1, None).unwrap();
        assert_eq!(screen.top, 7);
        let before = log.text().len();
        screen.resize(80, 24, 2, 1, Some(7)).unwrap();
        let text = log.text()[before..].to_string();
        let slide = text.find("\x1b[14T").expect("the transcript slides down");
        let repaint = text
            .find("\x1b[1;1H\x1b[2KT09")
            .expect("the top row is repainted");
        assert!(slide < repaint, "a repaint before the slide is pushed down");
    }

    /// Grounds `a_shrinking_block_on_the_bottom_row_stays_there`. The command palette
    /// makes the block 7 rows taller on a full screen and then closes. On a real
    /// terminal the block must be back on the bottom rows with the transcript ending
    /// right above it. Before the slide it stayed 7 rows up, over blank rows.
    #[test]
    #[ignore = "real tmux terminal; weekly/release real-resource tier"]
    fn a_real_terminal_returns_the_block_to_the_bottom_when_a_menu_closes() {
        let Some(term) = RealTerminal::open() else {
            return;
        };
        term.paint_transcript_and_block();
        term.screen(|rows| rows.get(23).is_some_and(|row| row == "B2"));
        let mut screen = screen_on((term.tty(), term.tty()), 80, 24, 21, 3, &[2, 2, 2], (2, 22));

        screen.relayout(9, 1).unwrap();
        assert_eq!(screen.top, 14, "the palette lifts the block 7 rows");
        term.paint_block(screen.top, 10);
        let open = term.screen(|rows| rows.get(23).is_some_and(|row| row == "B9"));
        assert_eq!(open[13], "T20", "{open:#?}");

        screen.relayout(2, 1).unwrap();
        assert_eq!(screen.top, 21, "the block is back on the bottom rows");
        term.paint_block(screen.top, 3);
        let closed = term.screen(|rows| rows.get(23).is_some_and(|row| row == "B2"));
        assert_eq!(
            closed[20], "T20",
            "the transcript ends above the block: {closed:#?}"
        );
        assert_eq!(closed[21..], ["B0", "B1", "B2"], "{closed:#?}");
    }

    /// Grounds `a_shrinking_block_on_the_bottom_row_stays_there`. #3144: a palette closing is
    /// the same repaint-versus-blank-band trade-off as #3143, and the repaint stays. The
    /// palette makes the block 7 rows taller on a full screen, which scrolls the top 7
    /// visible transcript rows into the terminal's history; when it closes the transcript
    /// slides down and the repaint writes those rows above the block again, so each is held
    /// twice. This pins that cost so it cannot grow unnoticed: after one open and close,
    /// exactly the 7 rows the opening scrolled away are held twice (history plus screen),
    /// and no other row is. A change that removes the duplicates fails here on purpose, and
    /// should replace the numbers with zero.
    #[test]
    #[ignore = "real tmux terminal; weekly/release real-resource tier"]
    fn a_real_terminal_holds_exactly_the_scrolled_away_rows_twice_when_a_palette_closes() {
        let Some(term) = RealTerminal::open() else {
            return;
        };
        term.write("\x1b[H\x1b[J");
        term.paint_block(0, 3);
        let mut screen = screen_on((term.tty(), term.tty()), 80, 24, 0, 3, &[2, 2, 2], (2, 1));
        let transcript = (0..30).map(|n| format!("T{n:02}").into_bytes()).collect();
        screen.insert_rows(transcript).unwrap();
        term.paint_block(screen.top, 3);
        term.screen(|rows| rows.get(23).is_some_and(|row| row == "B2"));

        screen.relayout(9, 1).unwrap();
        term.paint_block(screen.top, 10);
        term.screen(|rows| rows.get(23).is_some_and(|row| row == "B9"));
        screen.relayout(2, 1).unwrap();
        term.paint_block(screen.top, 3);
        let history = term.history(|rows| rows.len() == 24 && rows[23] == "B2");

        let mut seen = std::collections::BTreeMap::new();
        for row in transcript_rows(&history) {
            *seen.entry(row.to_string()).or_insert(0u32) += 1;
        }
        let twice: Vec<String> = seen
            .iter()
            .filter(|(_, count)| **count == 2)
            .map(|(row, _)| row.clone())
            .collect();
        let expected: Vec<String> = (9..16).map(|n| format!("T{n:02}")).collect();
        assert_eq!(twice, expected, "history {history:#?}");
        assert!(
            seen.values().all(|count| *count <= 2),
            "no row is held more than twice: {seen:?}"
        );
        assert_eq!(
            seen.len(),
            30,
            "every inserted row is in the history: {seen:?}"
        );
    }

    /// #3144: a block on the bottom row that gets shorter slides the transcript down and
    /// repaints the rows above it from the tail, but a terminal never takes scrollback
    /// back, so those rows were already in scrollback and the next scroll added a
    /// second copy. Here a full 80x24 screen has a status row that comes and goes
    /// (the spinner of each turn), with rows inserted between; every row must be in
    /// tmux's history once. Reads the history, as no ground did.
    #[test]
    #[ignore = "real tmux terminal; weekly/release real-resource tier"]
    fn a_real_terminal_holds_each_transcript_row_once_when_the_status_row_comes_and_goes() {
        let Some(term) = RealTerminal::open() else {
            return;
        };
        term.write("\x1b[H\x1b[J");
        term.paint_block(0, 4);
        let mut screen = screen_on(
            (term.tty(), term.tty()),
            80,
            24,
            0,
            4,
            &[2, 2, 2, 2],
            (2, 1),
        );
        let mut next = 0u32;
        let mut insert = |screen: &mut Screen<_>, n: u32| {
            let rows = (next..next + n)
                .map(|i| format!("T{i:03}").into_bytes())
                .collect();
            next += n;
            screen.insert_rows(rows).unwrap();
        };
        // A full screen and some history, with the status row showing.
        insert(&mut screen, 50);
        for _ in 0..6 {
            // The turn ends: the status row goes, the block gets one row shorter.
            term.paint_block(screen.top, 4);
            screen.relayout(3, 0).unwrap();
            term.paint_block(screen.top, 3);
            insert(&mut screen, 9);
            // The next turn starts: the status row comes back, the block grows.
            screen.relayout(3, 1).unwrap();
            term.paint_block(screen.top, 4);
            insert(&mut screen, 7);
        }
        let last = term.screen(|rows| rows.len() == 24 && rows[23].starts_with('B'));
        assert_eq!(last.len(), 24);
        let history = term.history(|rows| rows.len() == 24 && rows[23].starts_with('B'));
        let rows: Vec<&str> = history
            .iter()
            .map(String::as_str)
            .filter(|row| row.starts_with('T'))
            .collect();
        let mut seen = std::collections::BTreeMap::new();
        for row in &rows {
            *seen.entry(*row).or_insert(0u32) += 1;
        }
        let repeated: Vec<_> = seen.iter().filter(|(_, count)| **count > 1).collect();
        assert!(
            repeated.is_empty(),
            "{} rows are in the history more than once: {repeated:?}",
            repeated.len()
        );
        assert_eq!(
            rows.len() as u32,
            next,
            "every inserted row is in the history once"
        );
    }

    /// The first row (zero-based) the resize erased downward from.
    fn first_erase_row(written: Boundaries) -> u16 {
        let text = written.text();
        let at = text.find("\x1b[J").expect("resize erases downward");
        let (row, _) = text[..at]
            .rsplit_once("\x1b[")
            .and_then(|(_, m)| m.strip_suffix('H'))
            .and_then(|m| m.split_once(';'))
            .expect("a cursor move precedes the erase");
        row.parse::<u16>().unwrap() - 1
    }

    /// Every row (zero-based) the screen erased downward from, in order.
    fn erase_rows(written: Boundaries) -> Vec<u16> {
        let text = written.text();
        // The last cursor move before each erase; the wrap fence's own escapes interleave.
        text.match_indices("\x1b[J")
            .map(|(at, _)| {
                let (row, _) = text[..at]
                    .rsplit("\x1b[")
                    .find_map(|m| m.strip_suffix('H')?.split_once(';'))
                    .expect("a cursor move precedes the erase");
                row.parse::<u16>().unwrap() - 1
            })
            .collect()
    }

    pub(super) fn test_chrome() -> crate::rich_input::Chrome<'static> {
        crate::rich_input::Chrome {
            mouse_handed_back: false,
            model: "m",
            endpoint: "e",
            gauge: None,
            session: "s",
            headline: "",
            modal: None,
            background_jobs: &[],
            tabs: &[],
            tools: "",
        }
    }

    fn draw_ready_prompt<W: Write>(screen: &mut Screen<W>, color: bool) {
        let mut session = Session::new(color);
        session.signal(Signal::Finish(Phase::Ready));
        let height = session.measure(80, 24, 3);
        assert_eq!((session.top_rows(), height), (8, 4));
        screen.anchor_footer = true;
        screen.relayout(height, 0).unwrap();
        let editor = MountedEditor::new(crate::rich_input::Edit::Emacs, Some(0), Vec::new(), "hi");
        screen
            .draw(&editor, test_chrome(), false, Some((&session, false)))
            .unwrap();
    }

    /// #3793. The terminal wraps styled spaces. The separate top banner
    /// must not inflate the measured widths of the compact bottom block.
    #[test]
    fn styled_prompt_widths_distinguish_paint_from_empty_cells() {
        let mut padding = Cell::EMPTY;
        padding.set_bg(ratatui::style::Color::Blue);
        assert!(reflows(&padding, true));
        assert!(!reflows(&padding, false));
        padding.modifier = Modifier::BOLD;
        assert!(reflows(&padding, false));

        for color in [true, false] {
            let (mut screen, _) = screen_with_block(80, 24, 20, 4, &[], (0, 0));
            draw_ready_prompt(&mut screen, color);
            assert_eq!(screen.banner.height(), 8);
            assert_eq!(screen.painted_widths.len(), 4);
            assert!(screen.painted_widths[0] < 39);
            let filled = color && !crossterm::style::Colored::ansi_color_disabled_memoized();
            assert_eq!(screen.painted_widths[1], if filled { 80 } else { 3 });
            assert_eq!(
                reflow_growth(&screen.painted_widths[..2], 39),
                if filled { 2 } else { 0 }
            );
        }
    }

    /// #3793. Narrowing an active prompt used to leave a second banner
    /// above the live one. Erase the old block and preserve every transcript row.
    #[test]
    #[ignore = "real tmux terminal; weekly/release real-resource tier"]
    fn a_real_terminal_reflows_a_styled_prompt_without_leaking_chrome() {
        let Some(term) = RealTerminal::open() else {
            return;
        };
        let expected: Vec<String> = (0..20).map(|n| format!("T{n:02}")).collect();
        term.write(&format!("\x1b[H\x1b[J{}", expected.join("\r\n")));
        let mut screen = screen_on((term.tty(), term.tty()), 80, 24, 20, 4, &[], (0, 0));
        screen
            .tail
            .extend(expected.iter().map(|s| s.as_bytes().to_vec()));
        draw_ready_prompt(&mut screen, true);
        let ready = term.screen(|rows| rows[22].contains("hi"));
        assert!(
            ready[3].contains("New Tech Agent") && ready[20].contains("Session ready"),
            "{ready:?}"
        );

        term.tmux(&["resize-window", "-x", "39", "-y", "13"]);
        let frame = screen.caret_frame.unwrap();
        let measured = block_top_from_reply(term.cursor_row(), frame.y - frame.top);
        screen.resize(39, 13, 5, 0, measured).unwrap();
        term.paint_block(screen.top, screen.block_h);
        let history = term.history(|rows| rows.len() == 13 && rows[12] == "B4");
        assert_eq!(transcript_rows(&history), expected, "{history:?}");
        assert!(
            !history
                .iter()
                .any(|r| r.contains("Ready") || r.contains("Session ready")),
            "{history:?}"
        );
    }

    /// #3041: split (narrow), draw, close the split (widen), draw. A screen part-filled
    /// with transcript keeps the block where it is through both reflows, so no erase may
    /// start above row 10: rows 0..10 are transcript.
    #[test]
    fn a_narrow_then_widen_resize_never_erases_above_the_block() {
        let (mut screen, log) = screen_with_block(80, 24, 10, 3, &[80, 70, 10], (60, 11));
        // Narrow to 40: header and input each wrap once; the caret lands on row 13.
        screen.resize(40, 24, 2, 1, Some(13 - 1)).unwrap();
        assert_eq!(screen.top, 10, "the block did not move");
        // The redraw at 40 columns.
        screen.painted_widths = vec![40, 40, 10];
        screen.caret_frame = Some(CaretFrame {
            top: 10,
            block_h: 3,
            cols: 40,
            rows: 24,
            y: 11,
            x: 20,
        });
        // Widen back to 80: nothing in the block wraps, the caret is still on row 11.
        screen.resize(80, 24, 2, 1, Some(11 - 1)).unwrap();
        assert_eq!(screen.top, 10, "the block did not move");
        let erased = erase_rows(log);
        assert!(
            erased.iter().all(|&r| r >= 10),
            "transcript erased: erase rows {erased:?}"
        );
    }

    /// #3144: a turn ends and its status row goes while the block is on the bottom row.
    /// Sliding the transcript down repainted rows already in scrollback, so the next
    /// scroll added a second copy of each. The block keeps its height instead, the
    /// status row stays blank, and the next insert writes over that row.
    #[test]
    fn a_status_row_that_goes_on_the_bottom_row_is_left_blank_for_the_next_insert() {
        // A 3-row block (status row + 2 editor rows) on the bottom of a 24-row screen.
        let (mut screen, log) = screen_with_block(80, 24, 21, 3, &[2, 2, 2], (2, 22));
        screen.relayout(2, 0).unwrap();
        assert_eq!(
            (screen.top, screen.block_h, screen.status_rows),
            (21, 3, 1),
            "the block keeps its rows"
        );
        assert!(screen.status_lingers);
        assert!(
            !log.text().contains("\x1b[1T"),
            "the transcript is not slid down: {:?}",
            log.text()
        );
        // The status comes back before anything is inserted: nothing is written.
        let quiet = log.text().len();
        screen.relayout(2, 1).unwrap();
        assert!(!screen.status_lingers);
        assert_eq!(
            log.text().len(),
            quiet,
            "a returning status row costs no bytes"
        );
        screen.relayout(2, 0).unwrap();
        assert!(screen.status_lingers);

        // The next insert writes over the blank row; the block is then 2 rows at the bottom.
        let before = log.text().len();
        screen.insert_rows(vec![b"T00".to_vec()]).unwrap();
        assert_eq!(
            (screen.top, screen.block_h, screen.status_rows),
            (22, 2, 0),
            "the blank row is the row the insert fills"
        );
        assert!(!screen.status_lingers);
        let text = log.text()[before..].to_string();
        assert!(
            text.contains("\x1b[22;1H") && text.contains("T00"),
            "written from the blank row (row 22, 1-based): {text:?}"
        );
        drop(screen);

        // The editor grows into the blank row instead: still no slide, the block fills it.
        let (mut screen, log) = screen_with_block(80, 24, 21, 3, &[2, 2, 2], (2, 22));
        screen.relayout(2, 0).unwrap();
        screen.relayout(3, 0).unwrap();
        assert_eq!((screen.top, screen.block_h, screen.status_rows), (21, 3, 0));
        assert!(!screen.status_lingers);
        assert!(!log.text().contains("\x1b[1T"), "{:?}", log.text());
    }

    /// The live recording: the `/` palette opened on a bottom-row block and scrolled the
    /// transcript up 7 rows; closing it left the prompt 7 rows above the bottom. A block
    /// on the bottom row keeps it when it shrinks; one under short content does not move.
    #[test]
    fn a_shrinking_block_on_the_bottom_row_stays_there() {
        let (mut screen, log) = screen_with_block(80, 24, 14, 10, &[40; 10], (2, 22));
        screen.relayout(2, 1).unwrap();
        assert_eq!((screen.top, screen.block_h), (21, 3));
        let text = log.text();
        let erase = text.find("\x1b[J").expect("the tall block is erased");
        let slide = text
            .find("\x1b[7T")
            .expect("the transcript slides down 7 rows");
        assert!(
            erase < slide,
            "slide before erase would push block chrome down"
        );
        drop(screen);

        let (mut screen, log) = screen_with_block(80, 24, 5, 10, &[40; 10], (2, 13));
        screen.relayout(2, 1).unwrap();
        assert_eq!((screen.top, screen.block_h), (5, 3));
        assert!(
            !log.text().contains('T'),
            "a block under short content stays put"
        );
    }

    /// The live recording: a pane edge dragged down left blank rows between the transcript
    /// and the pinned block, and dragging it back scrolled transcript off the top while
    /// those rows stayed. A grow whose block moves down now slides the transcript with it.
    #[test]
    fn a_grow_slides_the_transcript_down_with_the_block() {
        // The terminal added 8 rows below a 3-row block at the bottom of 24 rows.
        let (mut screen, log) = screen_with_block(80, 24, 21, 3, &[40, 40, 10], (2, 22));
        screen.resize(80, 32, 2, 1, Some(21)).unwrap();
        assert_eq!(screen.top, 29, "the block is pinned to the new bottom");
        let text = log.text();
        let erase = text.find("\x1b[J").expect("the old block is erased");
        let slide = text
            .find("\x1b[8T")
            .expect("the transcript slides down 8 rows");
        assert!(
            erase < slide,
            "slide before erase would push block chrome down"
        );

        // The terminal pulled 8 rows of scrollback down instead: the block is already at
        // the bottom, so nothing is left blank and nothing slides.
        let (mut screen, log) = screen_with_block(80, 24, 21, 3, &[40, 40, 10], (2, 22));
        screen.resize(80, 32, 2, 1, Some(29)).unwrap();
        assert_eq!(screen.top, 29);
        // A shrink never slides either.
        screen.caret_frame = None;
        screen.resize(80, 24, 2, 1, None).unwrap();
        let text = log.text();
        assert!(!text.contains('T'), "nothing slid: {text:?}");
    }

    /// #3021 review: a width shrink whose footer wraps BELOW the caret. The terminal's
    /// reply already includes the scroll that reflow caused (block top 20), so erasing
    /// from `20 - growth` deleted the last transcript row above the block.
    #[test]
    fn a_measured_width_shrink_does_not_erase_transcript_above_the_block() {
        // 80x24, three-row block at row 21, caret on row 22; shrink to 40 wraps the
        // 70-column footer (+1 row), scrolling the block to row 20.
        let (mut screen, log) = screen_with_block(80, 24, 21, 3, &[10, 10, 70], (5, 22));
        screen.resize(40, 24, 2, 1, Some(20)).unwrap();
        assert_eq!(first_erase_row(log), 20, "row 19 is transcript");
    }

    /// The other side: a row ABOVE the caret wraps, pushing the caret down past the
    /// block's own offset, so the measured top reads one row too low.
    #[test]
    fn a_measured_width_shrink_with_a_wrapped_row_above_the_caret_erases_the_whole_block() {
        // Header (70 cols) wraps to two rows: the block now starts at 20 with the
        // caret on row 22, so `reply - offset` reads 21.
        let (mut screen, log) = screen_with_block(80, 24, 21, 3, &[70, 10, 10], (5, 22));
        screen.resize(40, 24, 2, 1, Some(21)).unwrap();
        assert_eq!(
            first_erase_row(log),
            20,
            "the wrapped header row is erased too"
        );
    }

    /// #3021 review, round 3: the caret's OWN row wraps before the caret. The input row
    /// (70 cols, caret at column 60) splits at 40, carrying the caret one row further down,
    /// so the reply reads one row lower than the header's wrap alone explains.
    #[test]
    fn a_measured_width_shrink_with_the_caret_row_wrapped_before_the_caret_erases_the_whole_block()
    {
        // Block at 10: header 80 cols (+1 row), input 70 cols with the caret at (60, 11).
        // At 40 cols the block stays at 10 and the caret lands on row 13.
        let (mut screen, log) = screen_with_block(80, 24, 10, 3, &[80, 70, 10], (60, 11));
        screen.resize(40, 24, 3, 1, Some(12)).unwrap();
        assert_eq!(first_erase_row(log), 10, "the old header row is erased too");
    }

    /// The control: the caret sits in the first fragment of its row, so only the header's
    /// wrap moved it.
    #[test]
    fn a_measured_width_shrink_with_the_caret_before_its_rows_wrap_point_erases_the_block() {
        let (mut screen, log) = screen_with_block(80, 24, 10, 3, &[80, 70, 10], (10, 11));
        screen.resize(40, 24, 3, 1, Some(11)).unwrap();
        assert_eq!(first_erase_row(log), 10);
    }

    /// The caret past its row's text, beyond the new width: terminals disagree on where
    /// reflow puts it, so the reply is not trusted and the unmeasured guess stands.
    #[test]
    fn a_caret_past_its_rows_text_beyond_the_new_width_falls_back_to_the_guess() {
        let (mut screen, log) = screen_with_block(80, 24, 10, 3, &[80, 50, 10], (60, 11));
        screen.resize(40, 24, 3, 1, Some(12)).unwrap();
        // Unmeasured: old top 10 lifted by the whole reflow (header +1, input +1).
        assert_eq!(first_erase_row(log), 8);
    }

    /// Unmeasured, the guess still subtracts the whole reflow.
    #[test]
    fn an_unmeasured_width_shrink_still_lifts_by_the_whole_reflow() {
        let (mut screen, log) = screen_with_block(80, 24, 21, 3, &[10, 10, 70], (5, 22));
        screen.resize(40, 24, 2, 1, None).unwrap();
        assert_eq!(first_erase_row(log), 20);
    }

    /// #3041: the guess erased from the lifted top but put the block back at the old one, so
    /// the rows between stayed blank above the prompt and the next insert committed them to
    /// scrollback. Taken from a live narrow (120 -> 60 columns) with a draft wider than the new
    /// width: its caret sits past its row's text, so the measurement is refused. Seen in tmux
    /// and in a libghostty-vt terminal multiplexer; both kept the block's bottom row and lifted
    /// it by its reflow.
    #[test]
    fn an_unmeasured_narrow_puts_the_block_where_the_reflow_lifted_it_3041() {
        let (mut screen, log) = screen_with_block(120, 40, 37, 3, &[11, 98, 75], (98, 38));
        // The draft and the status row each wrap once: the old block now starts at 35.
        screen.resize(60, 40, 3, 1, Some(36)).unwrap();
        assert_eq!(
            (first_erase_row(log), screen.top),
            (35, 35),
            "(erase origin, block top): row 34 is transcript, and no blank row may sit above the block"
        );
        drop(screen);

        // A native split that also takes two rows for its frame (43 -> 41): the screen pushed
        // the block up one row as well, so the stale header sits on 36. Live, the guess left it
        // there above the new block.
        let (mut screen, log) = screen_with_block(114, 43, 39, 3, &[11, 98, 75], (98, 40));
        screen.resize(54, 41, 3, 1, Some(38)).unwrap();
        assert_eq!((first_erase_row(log), screen.top), (36, 36));
    }

    /// #3041: a narrow that lands after the block was erased (output inserted before the next
    /// draw, or a `!` command holding the terminal) lifted the erase by the widths of a block
    /// no longer on screen and wiped committed rows. Live: narrowing during `! seq` lost the
    /// command's last output line.
    #[test]
    fn an_unmeasured_narrow_after_the_block_was_erased_lifts_nothing_3041() {
        let (mut screen, log) = screen_with_block(120, 40, 37, 3, &[11, 70, 75], (2, 38));
        // Inserted output now sits on row 36, directly above the erased block.
        screen.insert_rows(vec![b"OUTPUT".to_vec()]).unwrap();
        screen.resize(60, 40, 2, 1, None).unwrap();
        assert_eq!(
            erase_rows(log).into_iter().min(),
            Some(37),
            "row 36 is the output"
        );
        drop(screen);

        let (mut screen, log) = screen_with_block(120, 40, 37, 3, &[11, 70, 75], (2, 38));
        // The bang path: the block is erased before the child runs.
        screen.shutdown(&[]).unwrap();
        screen.resize(60, 40, 2, 1, None).unwrap();
        assert_eq!(
            erase_rows(log).into_iter().min(),
            Some(37),
            "row 36 is the child's output"
        );
    }

    /// The screen after a transcript of `lines` rows, a block of `block_h` rows under it, then an
    /// inline modal of `requested` rows reserved, released, and one more transcript line
    /// inserted where the block now sits. Returns that screen.
    #[cfg(feature = "rich-tui")]
    fn panel_round_trip(rows: u16, lines: u16, block_h: u16, requested: u16) -> Vec<String> {
        let mut stream = String::new();
        for n in 0..lines {
            stream.push_str(&format!("\x1b[{};1HT{n:02}", n + 1));
        }
        let top = lines;
        for b in 0..block_h {
            stream.push_str(&format!("\x1b[{};1HBLOCK", top + b + 1));
        }
        let reservation = plan_modal_reservation(top, rows, requested);
        let bytes = modal_reserve_bytes(top, rows, &reservation).unwrap();
        stream.push_str(&String::from_utf8(bytes).unwrap());
        for r in reservation.start..rows {
            stream.push_str(&format!("\x1b[{};1HPANEL", r + 1));
        }
        stream.push_str(
            &String::from_utf8(modal_cleanup_bytes(reservation.start, rows).unwrap()).unwrap(),
        );
        let new_top = reclaimed_top(&reservation, block_h, rows);
        let (insert, _) = render_insert(new_top, block_h, rows, &[b"NEXT".to_vec()]).unwrap();
        stream.push_str(&String::from_utf8(insert).unwrap());
        crate::interaction_view_pty_test::erasing_grid(&stream, usize::from(rows))
    }

    /// The row index of the first line starting `prefix`.
    #[cfg(feature = "rich-tui")]
    fn row_of(grid: &[String], prefix: &str) -> usize {
        grid.iter()
            .position(|row| row.starts_with(prefix))
            .unwrap_or_else(|| panic!("{prefix} is not on the screen: {grid:?}"))
    }

    /// #3012: a panel that covered transcript rows scrolled them into scrollback; releasing it
    /// moves the block back, so the next transcript line lands directly under the last one
    /// instead of below a permanent band of blank rows.
    #[cfg(feature = "rich-tui")]
    #[test]
    fn closing_a_panel_over_a_full_transcript_leaves_no_blank_rows() {
        // A 24-row screen, transcript T00..T20 above a 3-row block, a 10-row panel.
        let grid = panel_round_trip(24, 21, 3, 10);
        let (last, next) = (row_of(&grid, "T20"), row_of(&grid, "NEXT"));
        assert_eq!(next, last + 1, "NEXT must follow T20 directly: {grid:?}");
        assert!(
            !grid.iter().any(|row| row.contains("PANEL")),
            "panel text left behind: {grid:?}"
        );
    }

    /// A panel shorter than the block covers no transcript: nothing scrolled, and the block
    /// does not move.
    #[cfg(feature = "rich-tui")]
    #[test]
    fn closing_a_panel_that_covered_no_transcript_does_not_move_the_block() {
        let plan = plan_modal_reservation(10, 24, 4);
        assert_eq!(plan.transcript_end, 10);
        assert_eq!(reclaimed_top(&plan, 3, 24), 10);
        let grid = panel_round_trip(24, 10, 3, 4);
        assert_eq!(row_of(&grid, "NEXT"), row_of(&grid, "T09") + 1, "{grid:?}");
    }

    /// Control: this is what the release did before #3012: redraw the block at its old top.
    #[cfg(feature = "rich-tui")]
    #[test]
    fn the_old_release_left_the_gap_this_test_fails_to_hide() {
        let rows = 24u16;
        let plan = plan_modal_reservation(21, rows, 10);
        // Old behaviour: the block's top was never moved back.
        assert!(plan.start < 21, "the panel covered transcript rows");
        assert_eq!(reclaimed_top(&plan, 3, rows), plan.start);
        assert_ne!(
            reclaimed_top(&plan, 3, rows),
            21,
            "21 would leave blank rows"
        );
    }

    #[test]
    fn full_height_modal_cleanup_does_not_archive_the_dialog() {
        let mut expected = Vec::new();
        erase_block(&mut expected, 0, 24).unwrap();
        assert_eq!(modal_cleanup_bytes(0, 24).unwrap(), expected);
    }

    /// Ground full_height_modal_cleanup_does_not_archive_the_dialog in
    /// tmux when a shell still owns part of the primary screen.
    #[test]
    #[serial_test::serial(tty_arbiter)]
    #[ignore = "real tmux terminal; weekly/release real-resource tier"]
    fn a_full_height_modal_leaves_only_shell_output_in_native_history() {
        let Some(term) = RealTerminal::open() else {
            return;
        };
        let mut s = screen_on((term.tty(), term.tty()), 80, 24, 21, 3, &[], (0, 22));
        s.anchor_footer = true;
        term.write("\x1b[1;1Hshell-marker");
        let panel = s.reserve_modal_rows(24).unwrap();
        execute!(
            s.tty,
            MoveTo(0, 0),
            crossterm::style::Print("transient-modal")
        )
        .unwrap();
        assert_eq!(
            term.screen(|r| r[0] == "transient-modal")[0],
            "transient-modal"
        );
        s.release_modal(&panel).unwrap();
        s.tty.release().unwrap();
        term.write("\x1b[22;1Hafter-modal");
        let saved = term.history(|r| r.iter().any(|l| l == "after-modal"));
        assert!(saved.iter().any(|l| l == "after-modal"));
        assert_eq!(saved.iter().filter(|l| *l == "shell-marker").count(), 1);
        assert!(!saved.iter().any(|l| l == "transient-modal"), "{saved:?}");
    }

    #[test]
    fn modal_cleanup_clears_outside_the_fixed_chat_viewport() {
        let cleanup = modal_cleanup_bytes(6, 24).expect("cleanup bytes");
        let mut expected = Vec::new();
        queue!(expected, MoveTo(0, 6), Clear(ClearType::FromCursorDown)).expect("expected bytes");
        assert_eq!(cleanup, expected);
    }

    fn crlf_count(buf: &[u8]) -> usize {
        buf.windows(2).filter(|w| *w == b"\r\n").count()
    }

    /// #2 regression: with the block at the bottom, inserting `k` rows must emit
    /// exactly `k-1` `\r\n` separators and NO trailing line feed — the old
    /// per-row terminator scrolled the bottom row one extra time at
    /// `k == block_h` (and above), opening a blank gap over the block. Covers
    /// the boundary (`block_h`), one past it (`block_h + 1`), and a large burst.
    #[test]
    fn insert_at_the_bottom_emits_no_trailing_line_feed() {
        for k in [4usize, 5, 40] {
            let phys: Vec<Row> = (0..k).map(|i| format!("row {i}").into_bytes()).collect();
            let (buf, plan) = render_insert(20, 4, 24, &phys).unwrap();
            assert_eq!(
                crlf_count(&buf),
                k - 1,
                "k={k}: rows are separated by \\r\\n, never terminated by one"
            );
            assert!(
                !buf.ends_with(b"\r\n"),
                "k={k}: the buffer must not end on a line feed"
            );
            assert_eq!(plan.new_top, 20, "k={k}: the block stays bottom-anchored");
        }
    }

    /// Below the fold there is no scroll at all: the buffer ends on a style
    /// reset (the last row), not a line feed, and the block moves down by `k`.
    #[test]
    fn insert_below_the_fold_ends_on_a_reset_not_a_line_feed() {
        let phys: Vec<Row> = (0..3).map(|i| format!("r{i}").into_bytes()).collect();
        let (buf, plan) = render_insert(5, 4, 24, &phys).unwrap();
        assert_eq!(plan.extra_scroll, 0);
        assert_eq!(plan.new_top, 8);
        assert_eq!(crlf_count(&buf), 2);
        assert!(buf.ends_with(b"\x1b[0m"), "last row ends on a reset, no LF");
    }

    /// #1: the guard's restore sequence re-enables line wrap, disables bracketed
    /// paste, and shows the cursor — the output-side modes `open` took. The
    /// "runs on every exit path" property (the actual defect class) is proven by
    /// the crate's `splash_guard_tests`, which drive this same `RestoreOnDrop`;
    /// this pins the bytes the cockpit's guard emits. Asserted against a buffer
    /// because `io::stdout` is captured by the harness.
    /// Autowrap is off only between a write and its flush, so a resize that
    /// lands while the cockpit is idle finds wrap on and reflows the transcript.
    #[test]
    fn the_fence_turns_wrap_off_for_a_write_and_back_on_at_flush() {
        let mut fence = WrapFence::new(Vec::new());
        fence.write_all(b"a").unwrap();
        fence.write_all(b"b").unwrap();
        fence.flush().unwrap();
        fence.flush().unwrap();
        assert_eq!(fence.file, b"\x1b[?7lab\x1b[?7h");
    }

    /// A host returning its scrollbar can resize the primary in the middle
    /// of this frame. Disabling wrap at that moment clips native history.
    #[test]
    #[serial_test::serial(tty_arbiter)]
    fn primary_repaint_preserves_reflow_until_the_width_is_confirmed() {
        let (mut s, log) = screen_with_block(80, 24, 21, 3, &[], (0, 21));
        s.anchor_footer = true;
        s.tty.state.reflowing.store(true, Ordering::Relaxed);
        let editor = MountedEditor::new(crate::rich_input::Edit::Emacs, Some(0), Vec::new(), "");
        let before = log.text().len();
        s.draw(&editor, test_chrome(), false, None).unwrap();
        let frame = log.text();
        assert!(
            !frame[before..].contains("\x1b[?7l"),
            "wrap went off during reflow"
        );
        s.tty.state.reflowing.store(false, Ordering::Relaxed);
        s.draw(&editor, test_chrome(), false, None).unwrap();
        assert!(log.text()[frame.len()..].contains("\x1b[?7l"));
    }

    /// #3011: a frame's writes and flushes, from any clone, reach the terminal
    /// as one synchronized write, so a compositor never paints a half frame
    /// (cursor hidden, caret not yet placed).
    #[test]
    fn a_frame_reaches_the_terminal_as_one_synchronized_write() {
        let mut screen = WrapFence::new(Vec::new());
        let mut backend = WrapFence {
            file: Vec::new(),
            state: Arc::clone(&screen.state),
        };
        screen.begin_frame();
        screen.write_all(b"\x1b[?25lstatus").unwrap();
        screen.flush().unwrap();
        backend.write_all(b"cells").unwrap();
        backend.flush().unwrap();
        backend.write_all(b"\x1b[?25h").unwrap();
        backend.flush().unwrap();
        assert!(
            screen.file.is_empty() && backend.file.is_empty(),
            "nothing sent mid-frame"
        );
        screen.end_frame().unwrap();
        assert_eq!(
            screen.file,
            b"\x1b[?2026h\x1b[?7l\x1b[?25lstatuscells\x1b[?25h\x1b[?2026l\x1b[?7h"
        );
        backend.write_all(b"after").unwrap();
        assert_eq!(
            backend.file, b"\x1b[?7lafter",
            "outside a frame, writes go straight through"
        );
    }

    /// Records each `write` as its own entry, so a test sees WRITE BOUNDARIES
    /// (a `Vec<u8>` keeps only the concatenation and cannot tell one write
    /// from a thousand), and each `flush` as a marker.
    #[derive(Clone, Default)]
    pub(super) struct Boundaries(Arc<std::sync::Mutex<Vec<Option<Vec<u8>>>>>);

    impl Boundaries {
        pub(super) fn text(&self) -> String {
            let bytes: Vec<u8> = self
                .0
                .lock()
                .unwrap()
                .iter()
                .flatten()
                .flatten()
                .copied()
                .collect();
            String::from_utf8_lossy(&bytes).into_owned()
        }
    }

    impl Write for Boundaries {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().push(Some(buf.to_vec()));
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            self.0.lock().unwrap().push(None);
            Ok(())
        }
    }

    /// #3011: drives the PRODUCTION `Screen::draw` (status row, ratatui
    /// viewport, caret) and asserts the whole synchronized frame (`?2026h`
    /// through the caret's `Show`, to `?2026l`) crosses the writer as ONE
    /// write, with nothing flushed or written before it. Removing the
    /// `begin_frame`/`end_frame` wrapper, or splitting the payload into several
    /// writes, fails here; the fence unit test above cannot see either.
    #[test]
    fn a_production_draw_reaches_the_writer_as_one_synchronized_write() {
        let (mut screen, log) = screen_with_block(40, 10, 2, 4, &[], (0, 0));
        screen.caret_frame = None;
        screen.status = b"working".to_vec();
        let editor = MountedEditor::new(crate::rich_input::Edit::Emacs, None, Vec::new(), "hi");
        let chrome = test_chrome();
        screen.draw(&editor, chrome, false, None).unwrap();

        let log = log.0.lock().unwrap();
        let writes: Vec<&Vec<u8>> = log.iter().flatten().collect();
        let frames: Vec<&&Vec<u8>> = writes
            .iter()
            .filter(|w| w.starts_with(SYNC_BEGIN))
            .collect();
        assert_eq!(frames.len(), 1, "exactly one synchronized frame: {log:?}");
        let frame = frames[0];
        assert!(
            frame.ends_with(SYNC_END),
            "the frame closes itself: {frame:?}"
        );
        let body = &frame[..frame.len() - SYNC_END.len()];
        let text = String::from_utf8_lossy(body);
        assert!(
            text.contains("working"),
            "status row in the frame: {text:?}"
        );
        assert!(text.contains("hi"), "viewport cells in the frame: {text:?}");
        assert!(
            text.contains("\x1b[?25l"),
            "status hides the cursor inside the frame: {text:?}"
        );
        // The caret sits after "❯ hi" on the viewport's first row (1-based
        // row 4, column 5): shown, then placed, last before SYNC_END.
        assert!(
            body.ends_with(b"\x1b[?25h\x1b[4;5H"),
            "show cursor and caret position close the frame: {text:?}"
        );
        let first = log.iter().position(|e| e.is_some()).unwrap();
        assert!(
            log[first].as_ref().unwrap().starts_with(SYNC_BEGIN),
            "nothing reaches the terminal before the frame: {log:?}"
        );
        // Everything after the frame is the single autowrap restore + flush.
        let end = log
            .iter()
            .position(|e| e.as_ref().is_some_and(|w| w.ends_with(SYNC_END)))
            .unwrap();
        assert!(
            log[end + 1..]
                .iter()
                .flatten()
                .all(|w| w.as_slice() == WRAP_ON),
            "only the autowrap restore follows the frame: {log:?}"
        );
    }

    #[test]
    fn a_held_fence_keeps_wrap_off_across_flushes_until_released() {
        let mut fence = WrapFence::new(Vec::new());
        fence.hold().unwrap();
        fence.write_all(b"modal").unwrap();
        fence.flush().unwrap();
        assert_eq!(fence.file, b"\x1b[?7lmodal");
        fence.release().unwrap();
        assert_eq!(fence.file, b"\x1b[?7lmodal\x1b[?7h");
    }

    /// The ratatui backend writes through its own clone. A hold taken on the
    /// screen's handle must bind it too, or a modal's `term.clear()` turns
    /// wrap back on underneath the dialog.
    #[test]
    fn a_hold_binds_every_clone_of_the_fence() {
        let mut screen = WrapFence::new(Vec::new());
        let mut backend = WrapFence {
            file: Vec::new(),
            state: Arc::clone(&screen.state),
        };
        screen.hold().unwrap();
        backend.write_all(b"clear").unwrap();
        backend.flush().unwrap();
        assert_eq!(backend.file, b"clear", "wrap is already off, and stays off");
        screen.release().unwrap();
        assert_eq!(screen.file, b"\x1b[?7l\x1b[?7h");
    }

    #[test]
    fn the_mode_restores_re_enable_wrap_disable_paste_and_show_the_cursor() {
        let mut buf = Vec::new();
        write_mode_restores(&mut buf).unwrap();
        let s = String::from_utf8_lossy(&buf);
        assert!(s.contains("?7h"), "line wrap re-enabled: {s:?}");
        assert!(s.contains("?2004l"), "bracketed paste disabled: {s:?}");
        assert!(s.contains("?25h"), "cursor shown: {s:?}");
    }

    /// #4: `resize` clears from the higher of the old and new block tops, so the
    /// old cockpit region can't be stranded above a lower new block.
    #[test]
    fn a_narrower_terminal_lifts_the_old_block_by_its_wrapped_rows() {
        // 80-wide footer and 70-wide hint each take two rows at 47 columns.
        assert_eq!(reflow_growth(&[23, 70, 80], 47), 2);
        assert_eq!(
            reflow_growth(&[23, 70, 80], 120),
            0,
            "a wider terminal wraps nothing"
        );
        assert_eq!(
            reflow_growth(&[95], 47),
            2,
            "three rows for one 95-wide row"
        );
        assert_eq!(reflow_growth(&[47], 47), 0, "an exact fit does not wrap");
    }

    /// #3014 item 2 (maintainer decision, reversing #2441/#2632 for grows): a herdr pane
    /// grew from 30 to 63 rows with the block at top 27, height 3. The block is pinned to
    /// the new bottom row, `63 - 3 = 60`, not left under the content.
    #[test]
    fn growing_the_terminal_pins_the_block_to_the_new_bottom_3014() {
        assert_eq!(resize_new_top(27, 30, 63, 3), 60);
        // Pinned already: a second grow moves it again, and a same-size notice does not.
        assert_eq!(resize_new_top(60, 63, 90, 3), 87);
        assert_eq!(resize_new_top(60, 63, 63, 3), 60);
    }

    #[test]
    fn a_shrinking_terminal_still_bottom_anchors_the_block() {
        assert_eq!(resize_new_top(20, 24, 10, 3), 7);
    }

    #[test]
    fn a_grow_by_one_row_pins_the_block_too_3014() {
        assert_eq!(resize_new_top(27, 30, 31, 5), 26);
    }

    /// #2632 review finding 1, kept: a same-size notification (no rows added or removed)
    /// must not move a block, so it cannot recreate a gap with no terminal movement.
    #[test]
    fn repeated_same_size_resizes_do_not_move_the_block_2632() {
        assert_eq!(resize_new_top(20, 24, 24, 4), 20);
        assert_eq!(
            resize_new_top(15, 24, 24, 4),
            15,
            "off the bottom, still fits"
        );
    }

    /// #2632 review finding 1, kept: a height-only shrink that still leaves the block room
    /// must not re-anchor it.
    #[test]
    fn a_partial_shrink_that_still_fits_keeps_the_old_position_2632() {
        assert_eq!(resize_new_top(27, 63, 40, 3), 27);
    }

    #[test]
    fn resize_erases_from_the_higher_of_the_old_and_new_block_tops() {
        // Terminal grew 24->30, block 4: old top 20, new top 26 — clear from 20.
        assert_eq!(resize_erase_from(20, 26, 30), 20);
        // Block grew taller on the same screen: old top 20, new top 12.
        assert_eq!(resize_erase_from(20, 12, 24), 12);
        // Screen shrank 24->10: the old top is off-screen; clamp to the new top.
        assert_eq!(resize_erase_from(20, 6, 10), 6);
        // Unchanged geometry clears from the shared top.
        assert_eq!(resize_erase_from(20, 20, 24), 20);
    }

    #[test]
    fn a_styled_line_round_trips_to_ansi_with_a_reset_per_span() {
        use ratatui::style::{Color, Style};
        use ratatui::text::Span;
        let line = Line::from(vec![
            Span::styled("[t]", Style::default().fg(Color::DarkGray)),
            Span::styled(
                " body",
                Style::default().fg(Color::White).bg(Color::Rgb(82, 82, 82)),
            ),
        ]);
        let bytes = line_to_ansi(&line).unwrap();
        let s = String::from_utf8_lossy(&bytes);
        assert!(s.contains("[t]"), "{s:?}");
        assert!(s.contains(" body"), "{s:?}");
        let color_suppressed = std::env::var_os("NO_COLOR").is_some()
            || std::env::var("TERM").as_deref() == Ok("dumb");
        assert_eq!(
            s.contains("48;2;82;82;82"),
            !color_suppressed,
            "command background follows the runtime color policy: {s:?}"
        );
        assert!(s.contains("\x1b[0m"), "reset present: {s:?}");
        assert_eq!(super::super::ansi::visible_width(&bytes), "[t] body".len());
    }
}

/// Real-terminal acceptance for the cockpit's ownership of the operator's
/// terminal (#1744), against a pty the test owns — never the developer's.
///
/// **One cockpit per process.** A completed `Presenter` lifecycle leaves
/// process-global terminal state behind (crossterm resolves and caches it), so
/// a second `Presenter::open` in the same test binary times out waiting for its
/// cursor report. The real session opens exactly one cockpit, so this is a
/// property of the harness rather than of the product — but it means the
/// behaviours have to be proven by ONE cockpit, in sequence, which is what the
/// single test below does. The panic path is proven separately against the
/// modes guard itself, which is the mechanism that makes the guarantee.
#[cfg(all(test, feature = "live-spill"))]
#[path = "presenter_prompts.rs"]
mod prompt_acceptance;
#[cfg(all(test, feature = "live-spill"))]
pub(crate) use prompt_acceptance::{rich_dialog_case, rich_prompts_case};
#[cfg(all(test, feature = "live-spill"))]
pub(crate) use reader::tests::rich_scrollback_case;

#[cfg(all(test, feature = "live-spill"))]
#[path = "presenter_actions.rs"]
mod action_acceptance;
#[cfg(all(test, feature = "live-spill"))]
pub(crate) use action_acceptance::{inline_history_case, rich_actions_case};

#[cfg(test)]
#[path = "presenter_startup.rs"]
mod startup_acceptance;
#[cfg(test)]
pub(crate) use startup_acceptance::{rich_startup_case, rich_startup_exit_case};

#[cfg(test)]
#[path = "presenter_terminal_acceptance.rs"]
mod terminal_acceptance;

#[cfg(all(test, feature = "live-spill"))]
pub(crate) use terminal_acceptance::cockpit_pager_case;
#[cfg(all(test, feature = "rich-tui"))]
pub(crate) use terminal_acceptance::cockpit_psyche_case;
#[cfg(test)]
pub(crate) use terminal_acceptance::{
    cockpit_acceptance_case, cockpit_agent_list_case, cockpit_bang_case,
    cockpit_buffered_input_case, cockpit_clarification_input_case, cockpit_panel_gap_case,
    cockpit_panel_loop_case, cockpit_panel_reopen_case, cockpit_panel_transcript_case,
    cockpit_resize_anchor_case, cockpit_review_case, flock_ctrl_c_switched_in_case,
    flock_enter_ended_case, flock_exit_case, flock_sent_line_case, flock_wq_case,
    panel_live_resize_case, panel_resize_case,
};

#[cfg(feature = "live-spill")]
#[path = "presenter_folds.rs"]
mod folds_on_screen;

#[cfg(feature = "live-spill")]
#[path = "presenter_pointer.rs"]
mod pointer_on_screen;

#[cfg(feature = "live-spill")]
#[path = "presenter_scrollback.rs"]
mod reader;

#[cfg(test)]
#[path = "presenter_migration_acceptance.rs"]
mod migration_acceptance;
#[cfg(test)]
pub(crate) use migration_acceptance::{
    cockpit_migration_case, persona_migration_case, startup_migration_case,
};

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 20:36 EST | Date: 2026-12-27
