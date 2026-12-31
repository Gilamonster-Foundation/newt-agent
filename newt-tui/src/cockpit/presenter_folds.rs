//! Spill excerpts unfolded in place, on the rows the presenter still owns.
//!
//! A transcript row is the presenter's to repaint only while it is on the
//! screen: `tail` says what each row above the block holds, so an excerpt
//! there can be replaced by a window over its retained body and put back.
//! Two rules keep the terminal's scrollback canonical:
//!
//! - A frame only grows while its first row stays on the screen. Growing
//!   scrolls the rows above it into scrollback, in order, exactly as new
//!   output would. An anchored footer keeps its place when a frame folds.
//!   Nothing is ever repainted over rows the terminal has already taken.
//! - An open frame is folded before anything pushes it off the top
//!   ([`Screen::make_room`]), so scrollback only ever receives the committed
//!   excerpt, never a window that looks live.

use std::sync::Arc;

use newtui::Key;

use super::*;
use crate::cockpit::folds::{excerpts, Lines, Window, MIN_WINDOW};
use crate::cockpit::session::Disclosure;

/// Body lines for a spill handle, if the archive still retains them.
pub(super) type Lookup<'a> = &'a dyn Fn(&str) -> Option<Arc<[String]>>;

/// An unfolded excerpt: where its rows are, and what they replaced.
pub(super) struct OpenFold {
    /// Its first row, counted from the first row this screen ever inserted.
    at: u64,
    /// The committed rows it replaced. Folding puts them back.
    committed: Vec<Row>,
    window: Window,
    /// Keys go to this window.
    focused: bool,
}

/// A foldable frame wholly on the screen.
struct Frame {
    /// Index of its first row in `tail`.
    idx: usize,
    /// Transcript rows it occupies.
    len: usize,
    /// Screen row of its first row, and the screen rows it covers.
    y: u16,
    height: u16,
    kind: Kind,
}

enum Kind {
    /// A committed excerpt, naming its spill handle.
    Committed(String),
    /// An Observed report belongs to a reflowable reply. Replacing it
    /// in place would move the explanation in the same document.
    Report(String),
    /// A session entry whose preview has been committed.
    Entry(Disclosure),
    /// An entry of `Screen::open`.
    Open(usize),
}

impl<W: Write> Screen<W> {
    fn phys(&self, rows: impl IntoIterator<Item = impl AsRef<[u8]>>) -> Vec<Row> {
        let cols = usize::from(self.cols);
        rows.into_iter()
            .flat_map(|row| wrap_row(row.as_ref(), cols))
            .collect()
    }

    /// The first `tail` index whose row is wholly on screen, and the screen
    /// row of each transcript row from there to the block.
    pub(super) fn on_screen(&self) -> (usize, Vec<u16>) {
        let cols = usize::from(self.cols);
        let mut y = usize::from(self.top);
        let mut first = self.tail.len();
        let mut rows = Vec::new();
        for row in self.tail.iter().rev() {
            let height = wrap_row(row, cols).len();
            if height > y.saturating_sub(usize::from(self.banner.height())) {
                break;
            }
            y -= height;
            first -= 1;
            rows.push(y as u16);
        }
        rows.reverse();
        (first, rows)
    }

    fn frames(&self) -> Vec<Frame> {
        let (first, ys) = self.on_screen();
        let height = |idx: usize, len: usize| -> u16 {
            let end = ys.get(idx + len - first).copied().unwrap_or(self.top);
            end - ys[idx - first]
        };
        let visible = self.tail.range(first..).map(Vec::as_slice);
        let mut frames: Vec<Frame> = excerpts(visible)
            .into_iter()
            .map(|found| {
                let idx = first + found.start;
                Frame {
                    idx,
                    len: found.len,
                    y: ys[found.start],
                    height: height(idx, found.len),
                    kind: Kind::Committed(found.handle),
                }
            })
            .collect();
        let visible = |at: u64| {
            at.checked_sub(self.tail_base)
                .and_then(|i| usize::try_from(i).ok())
                .filter(|i| *i >= first && *i < self.tail.len())
        };
        for doc in &self.scrollback.documents {
            let Some(idx) = visible(doc.start) else {
                continue;
            };
            let Some(id) = doc.report_spill() else {
                continue;
            };
            let len = self
                .tail
                .range(idx..)
                .take(doc.count)
                .take_while(|line| !line.is_empty())
                .count();
            frames.push(Frame {
                idx,
                len,
                y: ys[idx - first],
                height: height(idx, len),
                kind: Kind::Report(id.to_owned()),
            });
        }
        for (at, entry) in &self.disclosures {
            if self.open.iter().any(|o| o.at == *at) {
                continue;
            }
            if let Some(idx) = visible(*at) {
                frames.push(Frame {
                    idx,
                    len: 1,
                    y: ys[idx - first],
                    height: height(idx, 1),
                    kind: Kind::Entry(entry.clone()),
                });
            }
        }
        for (n, open) in self.open.iter().enumerate() {
            let len = open.window.height();
            let idx = open
                .at
                .checked_sub(self.tail_base)
                .and_then(|idx| usize::try_from(idx).ok())
                .filter(|idx| *idx >= first && idx + len <= self.tail.len());
            if let Some(idx) = idx {
                frames.push(Frame {
                    idx,
                    len,
                    y: ys[idx - first],
                    height: height(idx, len),
                    kind: Kind::Open(n),
                });
            }
        }
        frames.sort_by_key(|frame| frame.idx);
        frames
    }

    /// Put `rows` where `len` transcript rows sit from `tail` index `idx`,
    /// and repaint from there down. `false`, with nothing written, when those
    /// rows are not wholly on screen, or the new ones would push the first of
    /// them off the top.
    fn replace_rows(&mut self, idx: usize, len: usize, rows: Vec<Row>) -> io::Result<bool> {
        let (first, ys) = self.on_screen();
        if idx < first || idx + len > self.tail.len() {
            return Ok(false);
        }
        let y = ys[idx - first];
        let old_h = self.phys(self.tail.range(idx..idx + len)).len() as u16;
        let fresh = self.phys(&rows);
        let new_h = fresh.len() as u16;
        let grow = new_h.saturating_sub(old_h);
        let shrink = old_h.saturating_sub(new_h);
        let free = self.rows.saturating_sub(self.top + self.block_h);
        // Rows the screen must scroll up to fit the taller frame.
        let push = grow.saturating_sub(free);
        let slide = if self.anchor_footer { shrink } else { 0 };
        if push > y.saturating_sub(self.banner.height()) {
            return Ok(false);
        }
        self.moved_cursor()?;
        let mut buf = Vec::new();
        let in_place = grow == 0 && shrink == 0;
        let (from, paint) = if in_place {
            (y, fresh)
        } else {
            // Everything from the frame down moves: erase those rows, the
            // block's among them. Row by row, so the erase is bounded by rows
            // this screen names rather than by wherever the cursor is.
            queue!(buf, crossterm::cursor::Hide)?;
            for row in y..self.rows {
                queue!(buf, MoveTo(0, row), Clear(ClearType::CurrentLine))?;
            }
            if push > 0 || slide > 0 {
                let held = self.banner.lift(&mut buf, self.top)?;
                let removed = self.consume_padding(&mut buf, 0, push)?;
                if push > removed {
                    queue!(buf, MoveTo(0, self.rows.saturating_sub(1)))?;
                    buf.extend(std::iter::repeat_n(b'\n', usize::from(push - removed)));
                }
                if slide > 0 {
                    queue!(buf, crossterm::terminal::ScrollDown(slide))?;
                    self.padding += slide;
                }
                self.banner.restore(&mut buf, held)?;
            }
            let mut paint = fresh;
            paint.extend(self.phys(self.tail.range(idx + len..)));
            (y - push + slide, paint)
        };
        for (row, text) in (from..).zip(&paint) {
            queue!(buf, MoveTo(0, row), Clear(ClearType::CurrentLine))?;
            buf.extend_from_slice(text);
            buf.extend_from_slice(b"\x1b[0m");
        }
        self.tty.write_all(&buf)?;
        self.tty.flush()?;

        // `tail` is what is on the screen: make it say so.
        let moved = rows.len() as i64 - len as i64;
        let mut rest = self.tail.split_off(idx);
        rest.drain(..len);
        self.tail.extend(rows);
        self.tail.extend(rest);
        let here = self.tail_base + idx as u64;
        for open in self.open.iter_mut().filter(|open| open.at > here) {
            open.at = open.at.saturating_add_signed(moved);
        }
        for (at, _) in self.disclosures.iter_mut().filter(|(at, _)| *at > here) {
            *at = at.saturating_add_signed(moved);
        }
        for doc in self
            .scrollback
            .documents
            .iter_mut()
            .filter(|doc| doc.start > here)
        {
            doc.start = doc.start.saturating_add_signed(moved);
        }
        self.trim_tail();

        if in_place {
            return Ok(true);
        }
        self.top = self.top + grow - push - shrink + slide;
        // FORCED: the rows have already moved on the terminal.
        self.region.relocate(
            block_region(self.top, self.block_h),
            newt_core::tty::OnCollision::SuspendHolder,
        );
        self.rebuild_term()?;
        Ok(true)
    }

    /// Open a window over `lines` where the excerpt at `idx` sits. `false`
    /// when the screen has no room to show more than the excerpt already does.
    fn unfold(&mut self, frame: &Frame, lines: Lines) -> io::Result<bool> {
        let (idx, len) = (frame.idx, frame.len);
        let (first, ys) = self.on_screen();
        if idx < first {
            return Ok(false);
        }
        let y = ys[idx - first];
        let old_h = self.phys(self.tail.range(idx..idx + len)).len();
        let free = usize::from(self.rows.saturating_sub(self.top + self.block_h));
        // The frame may grow until the row above it reaches the top of the
        // screen, and never past half of what the transcript has.
        let header = self.banner.height();
        let room = old_h + free + usize::from(y.saturating_sub(header).saturating_sub(1));
        let half = usize::from(
            self.rows
                .saturating_sub(self.block_h)
                .saturating_sub(header),
        ) / 2;
        let body = room.saturating_sub(1).min(half.max(MIN_WINDOW));
        if body < MIN_WINDOW.min(lines.len()) {
            return Ok(false);
        }
        let window = Window::new(lines, body);
        // Expanding can push an earlier window into history just like new
        // output. Folding those windows moves this excerpt, but leaves the
        // rows from here to the end of the transcript unchanged.
        let from_end = self.tail.len() - idx;
        let growth = window.height().saturating_sub(old_h);
        if growth > free && !self.open.is_empty() {
            self.make_room(growth as u16)?;
        }
        let idx = self.tail.len() - from_end;
        // Save the absolute row before replace_rows trims a full tail.
        let at = self.tail_base + idx as u64;
        let committed: Vec<Row> = self.tail.range(idx..idx + len).cloned().collect();
        let rows = window.rows(usize::from(self.cols), true);
        if !self.replace_rows(idx, len, rows)? {
            return Ok(false);
        }
        self.open.push(OpenFold {
            at,
            committed,
            window,
            focused: true,
        });
        Ok(true)
    }

    /// Put open frame `n`'s committed rows back.
    fn fold(&mut self, n: usize) -> io::Result<()> {
        let open = self.open.remove(n);
        let idx = open
            .at
            .checked_sub(self.tail_base)
            .and_then(|idx| usize::try_from(idx).ok());
        if let Some(idx) = idx {
            // Rows that have left the screen stay as they were drawn.
            self.replace_rows(idx, open.window.height(), open.committed)?;
        }
        Ok(())
    }

    /// Repaint open frame `n` where it is: it scrolled, or its focus changed.
    fn repaint(&mut self, n: usize) -> io::Result<()> {
        let open = &self.open[n];
        let rows = open.window.rows(usize::from(self.cols), open.focused);
        let idx = open.at.saturating_sub(self.tail_base) as usize;
        self.replace_rows(idx, rows.len(), rows)?;
        Ok(())
    }

    /// Fold every open frame that `incoming` more rows above the block would
    /// push off the top of the screen. Folding frees rows, so each fold is
    /// measured again before the next.
    pub(super) fn make_room(&mut self, incoming: u16) -> io::Result<()> {
        loop {
            let push = (self.top + self.block_h)
                .saturating_add(incoming)
                .saturating_sub(self.rows);
            let frames = self.frames();
            let leaving = self.open.iter().enumerate().position(|(n, _)| {
                frames
                    .iter()
                    .find(|frame| matches!(frame.kind, Kind::Open(open) if open == n))
                    .is_none_or(|frame| frame.y.saturating_sub(self.banner.height()) < push)
            });
            let Some(n) = leaving else {
                return Ok(());
            };
            self.fold(n)?;
        }
    }

    /// Fold every open frame: the screen is about to change under them.
    pub(super) fn fold_all(&mut self) -> io::Result<()> {
        while !self.open.is_empty() {
            self.fold(self.open.len() - 1)?;
        }
        Ok(())
    }

    fn focused(&self) -> Option<usize> {
        self.open.iter().position(|open| open.focused)
    }

    /// Is a window taking keys?
    pub(super) fn fold_focused(&self) -> bool {
        self.focused().is_some()
    }

    /// Give the keys back to the prompt. `true` when a window had them.
    pub(super) fn blur(&mut self) -> io::Result<bool> {
        let Some(n) = self.focused() else {
            return Ok(false);
        };
        self.open[n].focused = false;
        self.repaint(n)?;
        Ok(true)
    }

    /// Give `frame` the keys, unfolding it first if it is still an excerpt.
    fn focus(&mut self, frame: &Frame, lines: Lookup<'_>) -> io::Result<bool> {
        self.blur()?;
        match &frame.kind {
            Kind::Open(n) => {
                self.open[*n].focused = true;
                self.repaint(*n)?;
                Ok(true)
            }
            Kind::Committed(handle) => match lines(handle) {
                Some(lines) => self.unfold(frame, Lines::Spill(lines)),
                None => Ok(false),
            },
            Kind::Report(id) => {
                self.pending_view = Some(PendingView::Spill(id.clone()));
                Ok(true)
            }
            Kind::Entry(Disclosure::Initialization | Disclosure::Activity(_)) => Ok(false),
            Kind::Entry(Disclosure::Prompt(tail)) => {
                let width = usize::from(self.cols.saturating_sub(5).max(1));
                self.unfold(frame, Lines::Prompt(tail.rows(width)))
            }
        }
    }

    pub(super) fn prompt_at(&self, at: u64) -> Option<&crate::cockpit::prompt::PromptRow> {
        self.open
            .iter()
            .find_map(|open| open.window.prompt_at(at.checked_sub(open.at)? as usize))
            .or_else(|| {
                self.scrollback
                    .documents
                    .iter()
                    .rev()
                    .find_map(|doc| doc.prompt_at(at))
            })
    }

    /// Unfold and focus the newest excerpt on the screen. `false` when there
    /// is none, or it has no room to open.
    pub(super) fn focus_latest(&mut self, lines: Lookup<'_>) -> io::Result<bool> {
        match self.frames().pop() {
            Some(frame) => self.focus(&frame, lines),
            None => Ok(false),
        }
    }

    /// Move the focus to the next frame down the screen, or up it.
    pub(super) fn focus_step(&mut self, down: bool, lines: Lookup<'_>) -> io::Result<()> {
        let Some(n) = self.focused() else {
            return Ok(());
        };
        let mut frames = self.frames();
        let here = frames
            .iter()
            .position(|frame| matches!(frame.kind, Kind::Open(open) if open == n));
        let next = match (here, down) {
            (Some(here), true) => here + 1,
            (Some(here), false) if here > 0 => here - 1,
            _ => return Ok(()),
        };
        if next < frames.len() {
            let frame = frames.swap_remove(next);
            if !self.focus(&frame, lines)? {
                // It could not open: the focus stays where it was.
                self.open[n].focused = true;
                self.repaint(n)?;
            }
        }
        Ok(())
    }

    /// Fold the focused window. Its keys go back to the prompt.
    pub(super) fn fold_focused_frame(&mut self) -> io::Result<()> {
        match self.focused() {
            Some(n) => self.fold(n),
            None => Ok(()),
        }
    }

    /// Scroll the focused window with a key.
    pub(super) fn fold_key(&mut self, key: Key) -> io::Result<()> {
        if let Some(n) = self.focused() {
            if self.open[n].window.key(key) {
                self.repaint(n)?;
            }
        }
        Ok(())
    }

    /// The reader reserves a column, so a spill can wrap differently
    /// there. Resolve it by the original transcript rows before returning
    /// to the live fold. Never match an old click by screen position.
    fn reader_spill(&self, y: u16) -> Option<&reader::ReaderSpill> {
        self.scrollback
            .spills
            .iter()
            .find(|(range, ..)| range.contains(&y))
    }

    /// Screen rows a click on row `y` would act on (#3474): every row of a
    /// committed excerpt, or an open window's control, whose own styling the
    /// window keeps. Empty where nothing answers a click.
    pub(super) fn click_target(&self, y: u16) -> Vec<u16> {
        if self.scrollback.active {
            if self.scrollback.targets.iter().any(|(line, _)| *line == y) {
                return vec![y];
            }
            if let Some((range, ..)) = self.reader_spill(y) {
                return range.clone().collect();
            }
            return Vec::new();
        }
        let frame = self
            .frames()
            .into_iter()
            .find(|frame| (frame.y..frame.y + frame.height).contains(&y));
        match frame {
            Some(Frame {
                kind: Kind::Open(n),
                y: start,
                ..
            }) => {
                let control = self.open[n].window.control_row() as u16;
                if control == 0 || start + control == y {
                    vec![start + control]
                } else {
                    Vec::new()
                }
            }
            Some(frame) => (frame.y..frame.y + frame.height).collect(),
            None => Vec::new(),
        }
    }

    /// A press on screen row `y`: fold the open frame there, or unfold and
    /// focus the excerpt there.
    pub(super) fn fold_click(
        &mut self,
        y: u16,
        lines: Lookup<'_>,
    ) -> io::Result<Option<Disclosure>> {
        if let Some(entry) = self.prior_entry(y) {
            return Ok(Some(entry));
        }
        let frame = self
            .frames()
            .into_iter()
            .find(|frame| (frame.y..frame.y + frame.height).contains(&y));
        match frame {
            Some(Frame {
                kind: Kind::Open(n),
                y: start,
                ..
            }) => {
                let control = self.open[n].window.control_row() as u16;
                if control == 0 || start + control == y {
                    self.fold(n)?;
                }
            }
            Some(frame) if !self.focus(&frame, lines)? => {
                if let Kind::Entry(entry) = frame.kind {
                    return Ok(Some(entry));
                }
            }
            _ => {}
        }
        Ok(None)
    }

    /// The wheel over screen row `y`: scroll the open frame there.
    /// Return false outside an open frame so history can take the wheel.
    pub(super) fn fold_wheel(&mut self, y: u16, delta: isize) -> io::Result<bool> {
        let frames = self.frames();
        let over = frames.iter().find_map(|frame| match frame.kind {
            Kind::Open(n) if (frame.y..frame.y + frame.height).contains(&y) => Some(n),
            _ => None,
        });
        let Some(n) = over else {
            return Ok(false);
        };
        if self.open[n].window.scroll(delta) {
            self.repaint(n)?;
        }
        Ok(true)
    }
}

impl Presenter {
    /// Take mouse reports for the session, on `[tui] mouse_viewport` (on by
    /// default): a click folds or unfolds the excerpt under it, the wheel
    /// scrolls an open one, and a drag selects text, because a terminal that
    /// reports the mouse no longer selects text itself.
    pub(crate) fn capture_mouse(&mut self, on: bool) -> io::Result<()> {
        use crate::mouse::{MouseCaptureGuard, MouseSink};
        self.mouse_handed_back = false;
        self.mouse = match on {
            true => Some(MouseCaptureGuard::enable_hover(MouseSink::Tty(
                self.screen.tty.try_clone()?,
            ))),
            false => None,
        };
        self.dirty = true;
        Ok(())
    }

    /// Lines for a spill handle from this session's archive.
    fn spill_lines(&self) -> impl Fn(&str) -> Option<Arc<[String]>> {
        let archive = self.spills.clone();
        move |handle| {
            let spill = archive.as_ref()?.find(handle).ok()?;
            Some(spill.lines().to_vec().into())
        }
    }

    fn resume_folds(&mut self) -> io::Result<()> {
        if self.screen.scrollback.active {
            self.screen.scrollback.close();
            self.screen.primary()?;
            if let Some(session) = &self.session {
                self.screen.paint_banner(
                    session,
                    self.surface.chrome().model,
                    self.turn.is_some(),
                )?;
            }
        }
        Ok(())
    }

    /// A historical excerpt cannot expand on the primary screen. Borrow
    /// the same viewer as /spill open, without submitting the draft or
    /// closing the reader's saved position.
    pub(super) fn view_spill(&mut self, handle: &str) -> io::Result<()> {
        let Some(archive) = &self.spills else {
            return Ok(());
        };
        let spill = match archive.find(handle) {
            Ok(spill) => spill,
            Err(error) => {
                return self
                    .screen
                    .insert_rows(vec![format!("spill viewer: {error}").into_bytes()])
            }
        };
        self.screen.primary()?;
        self.view_held(|output| {
            let guard = crate::transcript_pager::AltScreenGuard::enter_on(
                crate::inline_viewport::PanelOut::Tty(output),
                None,
            )?;
            crate::transcript_pager::view_output(&spill, guard)
        })
    }

    /// F4: unfold and focus the newest excerpt on the screen, where it sits,
    /// or fold the window that has the keys. With nothing to unfold it says
    /// where the rest is, and changes nothing else.
    pub(super) fn fold_gesture(&mut self) -> io::Result<()> {
        if self.chat_inactive {
            return Ok(());
        }
        if self.screen.scrollback.active {
            // An empty page is no reason to jump back to the live tail.
            let last = self
                .screen
                .scrollback
                .spills
                .iter()
                .max_by_key(|(range, ..)| range.start);
            if self.screen.scrollback.reading() || matches!(last, Some((_, None, _))) {
                self.screen.pending_view = last.map(|(_, _, id)| PendingView::Spill(id.clone()));
                return Ok(());
            }
        }
        self.resume_folds()?;
        if self.screen.fold_focused() {
            return self.screen.fold_focused_frame();
        }
        let lines = self.spill_lines();
        if self.screen.focus_latest(&lines)? {
            return Ok(());
        }
        self.screen.insert_rows(vec![
            b"no spill on screen to unfold (/spill open <id> reopens one that scrolled away)"
                .to_vec(),
        ])
    }

    /// A key while a window has the focus. `false` hands the key on: any key
    /// that is not the window's gives the focus back to the prompt first.
    pub(super) fn fold_key(&mut self, key: &crossterm::event::KeyEvent) -> io::Result<bool> {
        use crossterm::event::KeyCode;
        if !self.screen.fold_focused() {
            return Ok(false);
        }
        let lines = self.spill_lines();
        match key.code {
            KeyCode::Esc => self.screen.blur().map(|_| ())?,
            KeyCode::Tab => self.screen.focus_step(true, &lines)?,
            KeyCode::BackTab => self.screen.focus_step(false, &lines)?,
            KeyCode::Char(' ') | KeyCode::Enter => self.screen.fold_focused_frame()?,
            KeyCode::Up => self.screen.fold_key(Key::Up)?,
            KeyCode::Down => self.screen.fold_key(Key::Down)?,
            KeyCode::PageUp => self.screen.fold_key(Key::PageUp)?,
            KeyCode::PageDown => self.screen.fold_key(Key::PageDown)?,
            KeyCode::Home => self.screen.fold_key(Key::Home)?,
            KeyCode::End => self.screen.fold_key(Key::End)?,
            _ => {
                self.screen.blur()?;
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// A mouse event at the prompt: a click folds or unfolds the frame under
    /// it, a drag selects and copies text (#3474), the wheel scrolls an open
    /// frame. A click acts on release, so a press that becomes a drag folds
    /// nothing.
    pub(super) fn fold_mouse(&mut self, mouse: crossterm::event::MouseEvent) -> io::Result<()> {
        use super::pointer_on_screen::Release;
        use crossterm::event::{MouseButton, MouseEventKind};
        if self.chat_inactive {
            return Ok(());
        }
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.screen.pointer_down(mouse.column, mouse.row)
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                self.screen.pointer_drag(mouse.column, mouse.row)
            }
            MouseEventKind::Up(MouseButton::Left) => match self.screen.pointer_up()? {
                Release::Click(col, row) => {
                    if (col, row) != (mouse.column, mouse.row) {
                        return Ok(());
                    }
                    if self.screen.scrollback.active && row < self.screen.top {
                        if let Some((_, at, handle)) = self.screen.reader_spill(row).cloned() {
                            if self.screen.scrollback.reading() || at.is_none() {
                                self.screen.pending_view = Some(PendingView::Spill(handle));
                                return Ok(());
                            }
                            self.resume_folds()?;
                            if let Some(frame) = self.screen.frames().into_iter().find(|frame| {
                                matches!(frame.kind, Kind::Committed(_))
                                    && Some(self.screen.tail_base + frame.idx as u64) == at
                            }) {
                                let lines = self.spill_lines();
                                self.screen.focus(&frame, &lines)?;
                            }
                        } else {
                            self.click_history(row);
                        }
                        return Ok(());
                    }
                    if self
                        .session
                        .as_mut()
                        .is_some_and(|session| session.click_header(col, row))
                    {
                        return Ok(());
                    }
                    if self.mouse.is_some()
                        && self.closing.is_none()
                        && self.editor.click(col, row, || {
                            self.session.as_mut().is_none_or(Session::focus_prompt)
                        })
                    {
                        self.screen.blur()?;
                        return Ok(());
                    }
                    let lines = self.spill_lines();
                    if let Some(entry) = self.screen.fold_click(row, &lines)? {
                        self.reveal_history(&entry)?;
                    }
                    Ok(())
                }
                Release::Copy(text) => self.copy(&text),
                Release::Nothing => Ok(()),
            },
            kind => {
                if let Some(delta) = crate::reading::wheel(kind) {
                    if !self.screen.fold_wheel(mouse.row, delta)? && delta < 0 {
                        return self.hand_back_mouse();
                    }
                }
                Ok(())
            }
        }
    }

    /// Release mouse reports for terminal history on Alt+wheel up, or a
    /// plain wheel-up when there is no session reader.
    pub(super) fn hand_back_mouse(&mut self) -> io::Result<()> {
        if self.mouse.is_none() {
            return Ok(());
        }
        self.screen.unpaint_pointer()?;
        self.screen.forget_pointer();
        self.mouse = None;
        self.mouse_handed_back = true;
        Ok(())
    }

    /// The advertised Right arrow resumes clicks without moving the caret
    /// or leaving an open result. Other keys and pastes still do their usual job.
    pub(super) fn take_mouse_back(&mut self, event: &Event) -> io::Result<bool> {
        if !self.mouse_handed_back {
            return Ok(false);
        }
        let resume_only = match event {
            Event::Key(key) if key.kind == KeyEventKind::Press => {
                key.code == crossterm::event::KeyCode::Right && key.modifiers.is_empty()
            }
            Event::Paste(_) => false,
            _ => return Ok(false),
        };
        self.capture_mouse(true)?;
        Ok(resume_only)
    }

    /// Put a selection on the operator's clipboard.
    fn copy(&mut self, text: &str) -> io::Result<()> {
        use super::pointer_on_screen::{clipboard, osc52, Clipboard};
        let ssh =
            std::env::var_os("SSH_TTY").is_some() || std::env::var_os("SSH_CONNECTION").is_some();
        match clipboard(cfg!(target_os = "macos"), ssh) {
            Clipboard::Pbcopy => pbcopy(text),
            Clipboard::Osc52 => {
                self.screen.tty.write_all(&osc52(text))?;
                self.screen.tty.flush()
            }
        }
    }
}

/// Hand `text` to `pbcopy`. A failure to start it is not the session's
/// failure: the selection is lost, and the operator can select again.
fn pbcopy(text: &str) -> io::Result<()> {
    use std::process::{Command, Stdio};
    let Ok(mut child) = Command::new("pbcopy").stdin(Stdio::piped()).spawn() else {
        return Ok(());
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(text.as_bytes());
    }
    let _ = child.wait();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::tests::{screen_with_block, Boundaries};
    use super::*;

    /// A terminal just large enough to check the bytes: cursor addressing,
    /// line feeds that scroll the top row into `scrollback` at the bottom row,
    /// the two erases, and text. Styling is dropped.
    struct Vt {
        rows: Vec<Vec<char>>,
        scrollback: Vec<String>,
        x: usize,
        y: usize,
    }

    impl Vt {
        fn replay(log: &Boundaries, cols: usize, rows: usize) -> Self {
            let mut vt = Self {
                rows: vec![vec![' '; cols]; rows],
                scrollback: Vec::new(),
                x: 0,
                y: 0,
            };
            let text = log.text();
            let mut chars = text.chars();
            while let Some(ch) = chars.next() {
                match ch {
                    '\x1b' => {
                        if chars.next() != Some('[') {
                            continue;
                        }
                        let mut params = String::new();
                        let last = chars.by_ref().find(|c| {
                            ('@'..='~').contains(c)
                                || !{
                                    params.push(*c);
                                    true
                                }
                        });
                        vt.control(&params, last.unwrap_or('m'));
                    }
                    '\r' => vt.x = 0,
                    '\n' if vt.y + 1 == rows => {
                        let top = vt.rows.remove(0);
                        vt.scrollback.push(line(&top));
                        vt.rows.push(vec![' '; cols]);
                    }
                    '\n' => vt.y += 1,
                    ch => {
                        if let Some(cell) = vt.rows[vt.y].get_mut(vt.x) {
                            *cell = ch;
                        }
                        vt.x += 1;
                    }
                }
            }
            vt
        }

        fn control(&mut self, params: &str, last: char) {
            match last {
                'H' => {
                    let mut at = params.split(';').map(|n| n.parse().unwrap_or(1usize));
                    self.y = at.next().unwrap_or(1) - 1;
                    self.x = at.next().unwrap_or(1) - 1;
                }
                'J' => {
                    let (x, y) = (self.x, self.y);
                    self.rows[y][x..].fill(' ');
                    self.rows[y + 1..].iter_mut().for_each(|row| row.fill(' '));
                }
                'K' if params == "2" => self.rows[self.y].fill(' '),
                'K' => {
                    let x = self.x;
                    self.rows[self.y][x..].fill(' ');
                }
                _ => {}
            }
        }

        fn screen(&self) -> Vec<String> {
            self.rows.iter().map(|row| line(row)).collect()
        }

        /// Everything the terminal holds, oldest first, without blank rows.
        fn history(&self) -> Vec<String> {
            self.scrollback
                .iter()
                .cloned()
                .chain(self.screen())
                .filter(|row| !row.is_empty())
                .collect()
        }
    }

    fn line(row: &[char]) -> String {
        row.iter().collect::<String>().trim_end().to_owned()
    }

    const COLS: u16 = 40;
    const ROWS: u16 = 12;

    /// A 40x12 screen with a two-row block, `filler` rows `T0..`, then one
    /// tool result of a hundred lines committed as an excerpt.
    fn screen_with_excerpt(filler: usize) -> (Screen<Boundaries>, Boundaries, Vec<String>) {
        let (mut screen, log) = screen_with_block(COLS, ROWS, 0, 2, &[], (0, 0));
        let mut rows: Vec<String> = (0..filler).map(|n| format!("T{n}")).collect();
        rows.extend(
            [
                "⚙  run_command: seq 1 100",
                "▒ 1",
                "▲ 98 lines hidden  [/spill open [abc]]",
                "▓ 100",
                "…",
                "▸  done",
            ]
            .map(str::to_owned),
        );
        screen
            .insert_rows(rows.iter().map(|row| row.clone().into_bytes()).collect())
            .unwrap();
        (screen, log, rows)
    }

    fn lines(handle: &str) -> Option<Arc<[String]>> {
        (handle == "abc").then(|| (1..=100).map(|n| n.to_string()).collect())
    }

    #[serial_test::serial(tty_arbiter)]
    #[test]
    fn an_excerpt_unfolds_where_it_sits_and_folds_back_to_the_same_rows() {
        let (mut screen, log, rows) = screen_with_excerpt(0);
        assert_eq!(Vt::replay(&log, 40, 12).screen()[..6], rows[..]);
        assert_eq!(screen.top, 6);

        assert!(screen.focus_latest(&lines).unwrap());
        let vt = Vt::replay(&log, 40, 12);
        let drawn = vt.screen();
        assert_eq!(drawn[0], rows[0]);
        assert!(drawn[1].starts_with("▾ lines 1-5 of 100 · ↑↓"), "{drawn:?}");
        assert_eq!(drawn[2], format!("{:<38}█", "  1"));
        assert_eq!(drawn[6], format!("{:<38}░", "  5"));
        assert_eq!(drawn[7..9], rows[4..]);
        assert_eq!(
            (screen.top, vt.scrollback.len()),
            (9, 0),
            "it grew downward"
        );

        screen.fold_key(Key::Down).unwrap();
        let drawn = Vt::replay(&log, 40, 12).screen();
        assert_eq!(
            drawn[2],
            format!("{:<38}░", "  2"),
            "the thumb left the top"
        );
        assert_eq!(drawn[3], format!("{:<38}█", "  3"));
        screen.fold_key(Key::End).unwrap();
        let drawn = Vt::replay(&log, 40, 12).screen();
        assert!(drawn[1].starts_with("▾ lines 96-100 of 100"), "{drawn:?}");
        assert_eq!(drawn[6], format!("{:<38}█", "  100"));

        screen.fold_focused_frame().unwrap();
        let vt = Vt::replay(&log, 40, 12);
        assert_eq!(vt.history(), rows);
        assert_eq!((screen.top, screen.open.len()), (6, 0));
    }

    /// On a full screen the window pushes older rows into scrollback, as new
    /// output would. Folding leaves them there: every row the terminal holds
    /// is a row that was inserted, once.
    #[serial_test::serial(tty_arbiter)]
    #[test]
    fn a_full_screen_scrolls_older_rows_up_once_and_folding_repeats_none() {
        let (mut screen, log, mut rows) = screen_with_excerpt(4);
        assert_eq!(
            screen.top + screen.block_h,
            ROWS,
            "the block is on the bottom row"
        );

        assert!(screen.focus_latest(&lines).unwrap());
        let vt = Vt::replay(&log, 40, 12);
        assert_eq!(vt.scrollback, ["T0", "T1", "T2"]);
        let drawn = vt.screen();
        assert_eq!(drawn[..2], ["T3", "⚙  run_command: seq 1 100"]);
        assert!(drawn[2].starts_with("▾ lines 1-5 of 100"), "{drawn:?}");
        assert_eq!(drawn[8..10], ["…", "▸  done"]);
        assert_eq!(screen.top, 10);

        screen.fold_focused_frame().unwrap();
        assert_eq!(Vt::replay(&log, 40, 12).history(), rows);
        assert_eq!(screen.top, 7, "the block moves up; nothing is pulled back");

        let more: Vec<String> = (0..5).map(|n| format!("N{n}")).collect();
        screen
            .insert_rows(more.iter().map(|row| row.clone().into_bytes()).collect())
            .unwrap();
        rows.extend(more);
        assert_eq!(Vt::replay(&log, 40, 12).history(), rows);
    }

    #[serial_test::serial(tty_arbiter)]
    #[test]
    fn new_output_folds_a_window_before_it_would_leave_the_screen() {
        let (mut screen, log, mut rows) = screen_with_excerpt(4);
        assert!(screen.focus_latest(&lines).unwrap());
        // One row fits without moving the window's first row off the top...
        screen.insert_rows(vec![b"N0".to_vec()]).unwrap();
        assert_eq!(screen.open.len(), 1, "a window with room stays open");
        // ...five do not.
        let more: Vec<String> = (1..6).map(|n| format!("N{n}")).collect();
        screen
            .insert_rows(more.iter().map(|row| row.clone().into_bytes()).collect())
            .unwrap();
        assert!(screen.open.is_empty());
        rows.push("N0".into());
        rows.extend(more);
        let history = Vt::replay(&log, 40, 12).history();
        assert_eq!(history, rows, "scrollback holds the committed excerpt only");
    }

    #[serial_test::serial(tty_arbiter)]
    #[test]
    fn a_full_transcript_tail_keeps_the_expanded_result_clickable() {
        let (mut screen, log, rows) = screen_with_excerpt(TAIL_ROWS);
        screen.fold_click(6, &lines).unwrap();
        let vt = Vt::replay(&log, 40, 12);
        assert!(vt.screen()[2].starts_with("▾ lines 1-5 of 100"));
        assert!(screen.fold_wheel(3, 3).unwrap(), "over the open result");
        screen.fold_click(2, &lines).unwrap();
        assert!(screen.open.is_empty());
        assert_eq!(Vt::replay(&log, 40, 12).history(), rows);
    }

    #[serial_test::serial(tty_arbiter)]
    #[test]
    fn opening_a_lower_result_keeps_earlier_windows_out_of_scrollback() {
        let (mut screen, log) = screen_with_block(COLS, ROWS, 0, 2, &[], (0, 0));
        let rows = [
            "first",
            "▒ 1",
            "▲ 98 lines hidden  [/spill open [abc]]",
            "▓ 100",
            "second",
            "▒ 1",
            "▲ 98 lines hidden  [/spill open [abc]]",
            "▓ 100",
        ];
        screen
            .insert_rows(rows.iter().map(|row| row.as_bytes().to_vec()).collect())
            .unwrap();
        // The first expansion fills the screen. Expanding the second at its
        // new position would leave only the bottom of the first on screen.
        screen.fold_click(2, &lines).unwrap();
        assert_eq!(screen.top + screen.block_h, ROWS);
        screen.fold_click(8, &lines).unwrap();
        let vt = Vt::replay(&log, 40, 12);
        assert_eq!(vt.scrollback, ["first"]);
        assert_eq!(vt.screen()[..3], rows[1..4]);
        assert!(vt.screen()[4].starts_with("▾ lines 1-5 of 100"));
        assert!(screen.fold_wheel(5, 3).unwrap());
        screen.fold_click(4, &lines).unwrap();
        assert!(screen.open.is_empty());
        assert_eq!(Vt::replay(&log, 40, 12).history(), rows);
    }

    #[serial_test::serial(tty_arbiter)]
    #[test]
    fn an_excerpt_with_no_room_or_no_retained_body_stays_as_it_is() {
        // Ten rows of transcript on a ten-row area: the excerpt's first row
        // would leave the screen before a window had four rows.
        let (mut screen, log) = screen_with_block(COLS, ROWS, 0, 2, &[], (0, 0));
        let mut rows = vec!["▒ 1", "▲ 98 lines hidden  [/spill open [abc]]", "▓ 100"];
        rows.extend(["a", "b", "c", "d", "e", "f", "g"]);
        screen
            .insert_rows(rows.iter().map(|row| row.as_bytes().to_vec()).collect())
            .unwrap();
        let before = log.text();
        assert!(!screen.focus_latest(&lines).unwrap());
        assert_eq!(log.text(), before, "nothing was written");

        let (mut screen, log, _) = screen_with_excerpt(0);
        let before = log.text();
        assert!(!screen.focus_latest(&|_| None).unwrap());
        assert_eq!(log.text(), before);
        assert!(!screen.fold_focused());
    }

    #[serial_test::serial(tty_arbiter)]
    #[test]
    fn a_press_unfolds_and_folds_and_the_wheel_scrolls_the_window_under_it() {
        let (mut screen, log, rows) = screen_with_excerpt(0);
        screen.fold_click(0, &lines).unwrap();
        assert!(screen.open.is_empty(), "the tool header is not the excerpt");
        screen.fold_click(2, &lines).unwrap();
        assert!(screen.fold_focused(), "a press on the marker row opens it");
        assert!(
            !screen.fold_wheel(8, 3).unwrap(),
            "over no open window: the wheel is the terminal's"
        );
        assert!(
            Vt::replay(&log, 40, 12).screen()[2].starts_with("  1 "),
            "not over it"
        );
        assert!(
            screen.fold_wheel(4, 3).unwrap(),
            "over the window: it scrolls"
        );
        assert_eq!(
            Vt::replay(&log, 40, 12).screen()[2],
            format!("{:<38}░", "  4")
        );
        screen.fold_click(4, &lines).unwrap();
        assert_eq!(Vt::replay(&log, 40, 12).history(), rows);
    }

    #[serial_test::serial(tty_arbiter)]
    #[test]
    fn tab_moves_the_focus_between_frames_and_escape_gives_the_keys_back() {
        let (mut screen, log) = screen_with_block(COLS, 30, 0, 2, &[], (0, 0));
        let rows = [
            "▒ 1",
            "▲ 98 lines hidden  [/spill open [abc]]",
            "▓ 100",
            "…",
            "▒ 1",
            "▲ 98 lines hidden  [/spill open [abc]]",
            "▓ 100",
        ];
        screen
            .insert_rows(rows.iter().map(|row| row.as_bytes().to_vec()).collect())
            .unwrap();
        assert!(screen.focus_latest(&lines).unwrap());
        let header = |log: &Boundaries, row: usize| Vt::replay(log, 40, 30).screen()[row].clone();
        assert!(
            header(&log, 4).contains("↑↓ scroll"),
            "the newest has the keys"
        );

        screen.focus_step(false, &lines).unwrap();
        assert_eq!(screen.open.len(), 2, "the one above opened too");
        assert!(header(&log, 0).contains("↑↓ scroll"));
        let lower = Vt::replay(&log, 40, 30)
            .screen()
            .iter()
            .rposition(|row| row.starts_with('▾'))
            .unwrap();
        assert!(
            header(&log, lower).ends_with("F4 focuses"),
            "and the lower one let go"
        );

        screen.focus_step(false, &lines).unwrap();
        assert!(
            header(&log, 0).contains("↑↓ scroll"),
            "there is no frame above"
        );
        screen.focus_step(true, &lines).unwrap();
        assert!(header(&log, lower).contains("↑↓ scroll"));
        assert!(screen.blur().unwrap());
        assert!(!screen.fold_focused() && !screen.blur().unwrap());
        screen.fold_all().unwrap();
        assert_eq!(Vt::replay(&log, 40, 30).history(), rows);
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 10:47 EST | Date: 2026-12-25
