//! Framed history and the temporary Docked reader share one bounded
//! window. Only the reader may repaint rows already in native history.

use super::*;
use crate::cockpit::ansi::Join;
use crate::cockpit::{
    folds::{Lines, Window},
    prompt::GUTTER,
    session::{paint, Detail, Disclosure},
};
use crate::scrollbar::{SCROLL_ABOVE, SCROLL_BELOW, SCROLL_THUMB, SCROLL_TRACK};
use crossterm::event::{KeyCode, KeyModifiers, MouseButton, MouseEventKind};
use newtui::components::accordion::{Accordion, AccordionSpec, Item};
use newtui::interface::scrollbar::{Axis, Part, Scrollbar, Symbols};

const SYMBOLS: Symbols = Symbols {
    arrows: Some((SCROLL_ABOVE, SCROLL_BELOW)),
    track: SCROLL_TRACK,
    thumb: SCROLL_THUMB,
};

// Preserve the authored cell range independently of the ANSI styling.
type PageRow = (u16, Row, Join, u64, Option<std::ops::Range<usize>>);

// Visible rows, original tool excerpt (if any), retained output handle.
pub(super) type ReaderSpill = (std::ops::Range<u16>, Option<u64>, String);

#[derive(Default)]
pub(super) struct Scrollback {
    pub(super) documents: VecDeque<crate::cockpit::documents::Published>,
    // Rows clipped by primary-screen relayout are still readable. The
    // combined cache never exceeds TAIL_ROWS, even over repeated resizes.
    pub(super) older: VecDeque<Row>,
    // First row owned by Newt after a child wrote to the tty directly.
    after_command: Option<u64>,
    // Distances above the last child output. No terminal bytes are saved.
    pub(super) prior_targets: Vec<(u16, u64)>,
    pub(super) active: bool,
    // Suffix of the existing tail still due to the primary terminal.
    pub(super) pending: usize,
    // None follows live output. An explicit offset holds the reader still.
    offset: Option<usize>,
    end: usize,
    bar: Option<Scrollbar>,
    grabbed: Option<Scrollbar>,
    // Stable occurrence and display column within its original line.
    anchor: Option<(u64, usize)>,
    stale: bool,
    // Native history also includes prose and shell-owned gaps. Bind only
    // the registered occurrences to NewtUI. Each body is one host block.
    accordion: Option<Accordion>,
    snapshots: std::collections::BTreeMap<u64, Option<Detail>>,
    from_primary: bool,
    // Opening a prompt at the live end creates a temporary offset. Only
    // navigation turns it into a reading position that survives folding.
    expanded_from_live: bool,
    pub(super) targets: Vec<(u16, u64)>,
    pub(super) spills: Vec<ReaderSpill>,
    pub(super) page: Vec<PageRow>,
    /// Rows at the foot of the window lent to a blocking dialog, as of this
    /// paint ([`Session::lent`]). The page ends above them.
    pub(super) lent: u16,
}

impl Scrollback {
    pub(super) fn trim(&mut self, base: u64) {
        self.documents.retain(|doc| doc.start >= base);
        self.snapshots.retain(|at, _| *at >= base);
    }

    pub(super) fn review_bar(&self) -> Option<Scrollbar> {
        self.bar.filter(|_| self.active && self.lent > 0)
    }

    pub(super) fn reading(&self) -> bool {
        self.offset.is_some()
    }

    pub(super) fn resize(&mut self) {
        self.invalidate();
        self.grabbed = None;
        self.bar = None;
    }

    pub(super) fn invalidate(&mut self) {
        self.stale = true;
    }

    pub(super) fn close(&mut self) {
        self.offset = None;
        self.accordion = None;
        self.snapshots.clear();
        self.from_primary = false;
        self.expanded_from_live = false;
        self.anchor = None;
        self.stale = true;
    }

    fn seek(&mut self, next: usize) {
        self.expanded_from_live = false;
        self.anchor = None;
        self.stale = true;
        if next >= self.end && self.snapshots.is_empty() {
            self.close();
        } else {
            self.offset = Some(next.min(self.end));
        }
    }

    fn step(&mut self, by: isize) {
        self.seek(self.offset.unwrap_or(self.end).saturating_add_signed(by));
    }

    fn page(&self) -> isize {
        self.bar
            .map_or(1, |bar| bar.area().height.saturating_sub(1).max(1)) as isize
    }

    fn control(&mut self, kind: MouseEventKind, x: u16, y: u16) -> bool {
        use MouseButton::Left;
        use MouseEventKind::{Down, Drag, Up};
        match kind {
            Down(Left) => {
                let Some(bar) = self.bar else {
                    return false;
                };
                match bar.hit(x, y) {
                    Some(Part::Backward) => self.step(-1),
                    Some(Part::Forward) => self.step(1),
                    Some(Part::Track) => self.seek(bar.seek(x, y)),
                    Some(Part::Thumb) => self.grabbed = Some(bar),
                    None => return false,
                }
            }
            Drag(Left) | Up(Left) => {
                let Some(bar) = self.grabbed else {
                    return false;
                };
                self.seek(bar.drag_to(x, y));
                if kind == Up(Left) {
                    self.grabbed = None;
                }
            }
            _ => return false,
        }
        true
    }
}

impl<W: Write> Screen<W> {
    /// Mark the boundary for inspection only. Never capture or replay
    /// bytes from an interactive child such as a login program.
    pub(super) fn mark_command(&mut self, rows: u16, cursor: Option<(u16, u16)>) {
        let previous = std::mem::take(&mut self.scrollback.prior_targets);
        // Once the terminal has scrolled there is no reliable position
        // for an earlier control. A short command leaves them measurable.
        if let Some((x, y)) =
            cursor.filter(|&(_, y)| rows == self.rows && y < rows - 1 && y >= self.top)
        {
            let end = y + u16::from(x != 0);
            let (first, ys) = self.on_screen();
            let base = self.tail_base + first as u64;
            let targets = &mut self.scrollback.prior_targets;
            for (at, _) in &self.disclosures {
                if let Some(y) = at.checked_sub(base).and_then(|i| ys.get(i as usize)) {
                    targets.push((end - y, *at));
                }
            }
            if first == 0 && self.scrollback.after_command == Some(self.tail_base) {
                let shift = end - ys.first().copied().unwrap_or(self.top);
                targets.extend(previous.into_iter().filter_map(|(n, at)| {
                    n.checked_add(shift).filter(|n| *n <= end).map(|n| (n, at))
                }));
            }
        }
        self.scrollback.close();
        self.tail
            .push_back(b"[output in terminal scrollback]".to_vec());
        self.trim_tail();
        self.scrollback.after_command = Some(self.tail_base + self.tail.len() as u64);
    }

    /// An earlier prompt can still open in history. Repainting it inline
    /// would require rewriting the shell's output underneath it.
    pub(super) fn prior_entry(&self, row: u16) -> Option<Disclosure> {
        let r = &self.scrollback;
        if r.prior_targets.is_empty()
            || r.after_command != Some(self.tail_base)
            || row < self.banner.height()
            || row >= self.top
            || self.inspection.is_some()
        {
            return None;
        }
        let (first, ys) = self.on_screen();
        if first != 0 {
            return None;
        }
        let distance = ys.first().copied().unwrap_or(self.top).checked_sub(row)?;
        let (_, at) = r.prior_targets.iter().find(|(n, _)| *n == distance)?;
        self.entry(*at).cloned()
    }

    /// Put the clipped rows back in front of `tail`, for a repaint after the
    /// terminal grew. Rows from before a child program wrote to the terminal
    /// stay out: its output sits between them and the rows on screen.
    pub(super) fn recall(&mut self) {
        let r = &mut self.scrollback;
        let base = self.tail_base - r.older.len() as u64;
        let keep = r.after_command.unwrap_or(0).saturating_sub(base);
        let keep = r.older.len().min(keep as usize);
        let mut rows = r.older.split_off(keep);
        self.tail_base -= rows.len() as u64;
        rows.append(&mut self.tail);
        self.tail = rows;
    }

    /// Lay out the published replies in `tail` again at the current width and
    /// keep the result as their rows, so that what is painted from `tail` is
    /// what it says. Call it only when those rows are about to be repainted.
    pub(super) fn rewrap_documents(&mut self) {
        let r = &mut self.scrollback;
        // An unfolded excerpt and a reading position both name rows by number.
        if !self.open.is_empty() || r.reading() || r.anchor.is_some() || !r.snapshots.is_empty() {
            return;
        }
        let cols = usize::from(self.cols);
        for n in 0..r.documents.len() {
            let doc = &mut r.documents[n];
            let (start, count) = (doc.start, doc.count);
            let Some(first) = start.checked_sub(self.tail_base).map(|i| i as usize) else {
                continue;
            };
            let rows = first..first + count;
            if doc.original_width == cols
                || rows.end > self.tail.len()
                || self
                    .disclosures
                    .iter()
                    .any(|(at, _)| (start..start + count as u64).contains(at))
            {
                continue;
            }
            let painted = self
                .tail
                .range(rows.clone())
                .map(|row| wrap_row(row, cols).len())
                .sum();
            let Some(lines) = doc.relaid(cols, painted) else {
                continue;
            };
            let moved = lines.len() as i64 - count as i64;
            let mut rest = self.tail.split_off(first);
            rest.drain(..count);
            self.tail
                .extend(lines.iter().map(|line| line.as_bytes().to_vec()));
            self.tail.append(&mut rest);
            for (at, _) in self.disclosures.iter_mut().filter(|(at, _)| *at > start) {
                *at = at.saturating_add_signed(moved);
            }
            for doc in r.documents.iter_mut().filter(|doc| doc.start > start) {
                doc.start = doc.start.saturating_add_signed(moved);
            }
        }
        r.invalidate();
    }

    /// Keep the actual primary screen visible at the live end until
    /// enough newer rows fill the body, even across a pane resize.
    fn showing_command(&self, height: u16) -> bool {
        let Some(after) = self.scrollback.after_command else {
            return false;
        };
        let retained = self.scrollback.older.len();
        let base = self.tail_base - retained as u64;
        if after <= base {
            return false;
        }
        let mut free = usize::from(height);
        let newer = self
            .scrollback
            .older
            .iter()
            .skip((after - base) as usize)
            .chain(&self.tail)
            .chain(&self.covered);
        for row in newer.rev() {
            let n = wrap_row(row, usize::from(self.cols)).len();
            if n >= free {
                return false;
            }
            free -= n;
        }
        true
    }

    fn entry(&self, at: u64) -> Option<&Disclosure> {
        self.disclosures
            .iter()
            .find(|(i, _)| *i == at)
            .map(|(_, entry)| entry)
    }

    /// Count only far enough back to decide whether the transcript fits.
    fn overflows(&self, height: u16) -> bool {
        if self.showing_command(height) {
            return false;
        }
        // The primary screen can use every column. Only the reader draws
        // a rail. Herdr gives us one more column on the alternate screen,
        // so subtracting one on both screens could flip them on every resize.
        let cols = usize::from(self.cols);
        let width = cols - usize::from(self.scrollback.active);
        // Published rows may already leave room for the rail. Reflow if
        // they no longer fit or the reader could show a wider document.
        if self
            .scrollback
            .documents
            .iter()
            .any(|doc| !(cols - 1..=width).contains(&doc.original_width))
        {
            return true;
        }
        let mut available = usize::from(height);
        if self.scrollback.older.len() + self.tail.len() + self.covered.len() > available {
            return true;
        }
        for row in self
            .scrollback
            .older
            .iter()
            .chain(&self.tail)
            .chain(&self.covered)
            .rev()
        {
            let n = wrap_row(row, width).len();
            if n > available {
                return true;
            }
            available -= n;
        }
        false
    }

    /// Only controls emitted by the session can open a prompt. Preserve
    /// occurrence and wrapped row together while output arrives or reflows.
    fn read_page(&mut self, start: u16, width: usize) {
        let foot = self.top - self.scrollback.lent;
        let height = usize::from(foot - start);
        let base = self.tail_base - self.scrollback.older.len() as u64;
        let anchor = self.scrollback.anchor;
        let mut requested = anchor.map(|_| 0).or(self.scrollback.offset);
        let mut total = 0usize;
        let mut lines = VecDeque::new();
        // Keep at most one page, even if a narrow pane wraps a long reply
        // into thousands of lines. Until the anchor passes, keep a rolling
        // suffix so the last page can still be filled after a resize.
        let mut emit = |position, bytes, continues, target, cells| {
            if anchor.is_some_and(|at| position <= at) {
                requested = Some(total);
            }
            if height > 0 && requested.is_none_or(|first| total < first.saturating_add(height)) {
                if lines.len() == height {
                    lines.pop_front();
                }
                lines.push_back((position, bytes, continues, target, cells));
            }
            total += 1;
        };
        if base > 0 {
            let note = clip_to_width(b"Earlier rows expired - F8 transcript", width);
            emit((base - 1, 0), note, Join::Newline, false, None);
        }
        let mut skip_to = base;
        // Seek by the same (occurrence, column) anchor as the reader. A tool
        // excerpt can span several transcript rows. An Observed report spans
        // only the first paragraph of one reflowed document.
        let mut spills = crate::cockpit::folds::excerpts(
            self.scrollback
                .older
                .iter()
                .chain(&self.tail)
                .map(Vec::as_slice),
        )
        .into_iter()
        .map(|e| {
            let at = base + e.start as u64;
            ((at, 0)..(at + e.len as u64, 0), Some(at), e.handle)
        })
        .collect::<Vec<_>>();
        let mut documents = self.scrollback.documents.iter_mut().peekable();
        for (i, row) in self.scrollback.older.iter().chain(&self.tail).enumerate() {
            let at = base + i as u64;
            if at < skip_to {
                continue;
            }
            if let Some(document) = documents.next_if(|doc| doc.start == at) {
                skip_to = at + document.count as u64;
                let mut end = usize::MAX;
                document.visit(width, |offset, bytes, join, cells| {
                    if bytes.is_empty() {
                        end = end.min(offset);
                    }
                    emit((at, offset), bytes, join, false, cells);
                });
                if let Some(id) = document.report_spill() {
                    spills.push(((at, 0)..(at, end), None, id.to_owned()));
                }
                continue;
            }
            let entry = self
                .disclosures
                .iter()
                .find(|(index, _)| *index == at)
                .map(|(_, entry)| entry);
            let open = self.scrollback.snapshots.get(&at);
            if let Some(Some(detail)) = open {
                let mark = paint::disclosure(
                    detail.color,
                    newtui::components::fold_list::FoldState::Expanded,
                );
                let title = format!("{mark} {}", detail.title);
                emit(
                    (at, 0),
                    clip_to_width(title.as_bytes(), width),
                    Join::Newline,
                    true,
                    None,
                );
                // Anchor in the source, so a reflow keeps the same text in view.
                let mut offset = 1;
                for line in detail.rows(width.saturating_sub(GUTTER)) {
                    emit(
                        (at, offset),
                        line.detail(width).into_bytes(),
                        line.join,
                        false,
                        Some(line.cells()),
                    );
                    offset += line.text.len().max(1);
                }
                continue;
            }
            if let Some(Disclosure::Prompt(prompt)) = entry.filter(|_| open.is_some()) {
                let rest = prompt.rows(width.saturating_sub(GUTTER));
                let len = rest.len();
                let window = Window::new(Lines::Prompt(rest), len);
                for (n, bytes) in window.rows(width, false).into_iter().enumerate() {
                    let line = window.prompt_at(n);
                    emit(
                        (at, n),
                        bytes,
                        line.map_or(Join::Newline, |r| r.join),
                        n == len,
                        line.map(|r| r.cells()),
                    );
                }
                continue;
            }
            crate::cockpit::ansi::visit_wrapped_row(row, width, |column, bytes, join| {
                emit(
                    (at, column),
                    bytes,
                    join,
                    column == 0 && entry.is_some(),
                    None,
                );
            });
        }
        let end = total.saturating_sub(height);
        let r = &mut self.scrollback;
        r.end = end;
        let offset = requested.unwrap_or(end).min(end);
        if offset == end && r.snapshots.is_empty() && anchor.is_none() {
            r.offset = None;
        } else if r.reading() {
            r.offset = Some(offset);
            // Reflow can move the anchor inside its line. Keep its exact
            // column so repeatedly resizing does not drift toward the start.
            if r.anchor.is_none_or(|(at, _)| at < base) {
                r.anchor = lines.front().map(|line| line.0);
            }
        }
        r.targets.clear();
        r.page.clear();
        // A short transcript sits beside the footer on the primary screen.
        // Keep it there when lending to a dialog or opening an inline detail.
        let first = if r.lent > 0 || r.from_primary {
            foot - lines.len() as u16
        } else {
            start
        };
        r.spills = spills
            .into_iter()
            .filter_map(|(range, at, handle)| {
                let from = lines.partition_point(|row| row.0 < range.start);
                let to = lines.partition_point(|row| row.0 < range.end);
                (from < to).then_some((first + from as u16..first + to as u16, at, handle))
            })
            .collect();
        for (y, ((at, _), row, continues, target, cells)) in (first..foot).zip(lines) {
            if target {
                r.targets.push((y, at));
            }
            r.page.push((y, row, continues, at, cells));
        }
        r.bar = Scrollbar::new(
            Axis::Vertical,
            newtui::layout::Rect {
                x: width as u16,
                y: start,
                width: 1,
                height: height as u16,
            },
            offset,
            end,
            SYMBOLS,
        );
    }

    pub(super) fn paint_scrollback(
        &mut self,
        session: &Session,
        model: &str,
        working: bool,
    ) -> io::Result<()> {
        if session.reading_history() {
            let view = self.viewport_rect();
            self.scrollback.spills.clear();
            let page = &mut self.scrollback.page;
            page.clear();
            session.inspection_rows(view, |y, row, prompt| {
                let width = usize::from(view.width);
                let text = if prompt {
                    row.render(width)
                } else {
                    row.detail(width)
                };
                page.push((y, text.into_bytes(), row.join, 0, Some(row.cells())));
            });
            return Ok(());
        }
        if !self.scrollback.active || self.inspection.is_none() {
            return Ok(());
        }
        let start = session.top_rows().min(self.top);
        self.scrollback.lent = session.lent(self.top);
        let mut buf = Vec::new();
        for (y, line) in (0..start).zip(session.banner_lines(model, working)) {
            queue!(buf, MoveTo(0, y), Clear(ClearType::CurrentLine))?;
            buf.extend(clip_to_width(&line_to_ansi(&line)?, usize::from(self.cols)));
        }
        self.paint_page(start, self.top, buf)
    }

    /// During a decision, only scroll gestures over history and explicit
    /// history paging may reach the reader. Never repaint the lent rows.
    pub(super) fn review_scroll(&mut self, event: &Event) -> io::Result<bool> {
        let r = &mut self.scrollback;
        let Some(bar) = r.review_bar() else {
            return Ok(false);
        };
        let start = bar.area().y;
        let end = self.top - r.lent;
        match event {
            Event::Mouse(m) if r.control(m.kind, m.column, m.row) => {}
            Event::Mouse(m) if (start..end).contains(&m.row) => match crate::reading::wheel(m.kind)
            {
                Some(delta) => r.step(delta),
                None => return Ok(false),
            },
            Event::Key(k)
                if k.kind == KeyEventKind::Press && k.modifiers == KeyModifiers::SHIFT =>
            {
                match k.code {
                    KeyCode::PageUp => r.step(-r.page()),
                    KeyCode::PageDown => r.step(r.page()),
                    _ => return Ok(false),
                }
            }
            _ => return Ok(false),
        }
        self.paint_page(start, end, Vec::new())?;
        self.tty.flush()?;
        Ok(true)
    }

    fn paint_page(&mut self, start: u16, end: u16, mut buf: Vec<u8>) -> io::Result<()> {
        let x = self.cols - 1;
        let refresh =
            self.scrollback.stale || self.scrollback.page.first().is_some_and(|p| p.0 != start);
        if refresh {
            self.forget_pointer();
            self.read_page(start, usize::from(x));
            self.scrollback.stale = false;
        }
        for y in start..end {
            // Cursor and selection changes repaint their own rows. Leave
            // those highlights alone while the page has not moved.
            if refresh {
                queue!(buf, MoveTo(0, y), Clear(ClearType::CurrentLine))?;
                if let Some((_, text, ..)) = self.scrollback.page.iter().find(|p| p.0 == y) {
                    buf.extend(text);
                    buf.extend_from_slice(b"\x1b[0m");
                }
            }
            if let Some(bar) = self.scrollback.bar {
                if let Some(part) = bar.hit(x, y) {
                    queue!(buf, MoveTo(x, y))?;
                    write!(buf, "{}", bar.symbols.glyph(part))?;
                }
            }
        }
        self.tty.write_all(&buf)
    }

    fn history_target(&self, row: u16) -> Option<u64> {
        self.scrollback
            .targets
            .iter()
            .find(|(y, _)| *y == row)
            .map(|p| p.1)
    }

    /// A pointer gesture opens the occurrence in the current transcript.
    /// Only an explicit visit (F6) transfers focus to the history list.
    fn toggle_history(&mut self, session: &Session, at: u64) {
        let Some(index) = self.disclosures.iter().position(|(pos, _)| *pos == at) else {
            return;
        };
        let entries = self.disclosures.iter().map(|(_, entry)| {
            let id = entry.occurrence();
            Item::new(id, "", "").detail(id, 1)
        });
        let r = &mut self.scrollback;
        let list = r.accordion.get_or_insert_with(|| {
            Accordion::new(AccordionSpec::new(TAIL_ROWS * 2, 1), []).expect("empty list")
        });
        if list.refresh(entries).is_err() {
            return;
        }
        let Some(open) = crate::reading::toggle(list, index) else {
            return;
        };
        if !open {
            r.snapshots.remove(&at);
            if r.snapshots.is_empty() && r.expanded_from_live {
                r.close();
                return;
            }
        } else {
            r.snapshots
                .insert(at, session.detail(&self.disclosures[index].1));
            r.from_primary |= !r.active;
            r.expanded_from_live |= r.offset.is_none();
            // Keep the reading position. Only lift a header at the very
            // bottom enough to reveal the start of its detail.
            let lead = r.page.iter().position(|p| p.3 == at).unwrap_or(0);
            let lift = if r.from_primary {
                0
            } else {
                lead.saturating_sub(r.page.len().saturating_sub(4))
            };
            if lift > 0 {
                r.anchor = None;
            }
            r.offset = Some(r.offset.unwrap_or(r.end) + lift);
        }
        r.stale = true;
    }
}

impl Presenter {
    /// Give a blocking window rows INSIDE the pinned frame: the foot of the transcript
    /// window, between the header and the footer, which both stay painted. The frame moves
    /// to the screen its history reader paints, so no transcript row is scrolled away to
    /// make room. Called again for a window already hosted, it follows the terminal's size
    /// and the height now asked for.
    ///
    /// `false` leaves the caller its own rows: no pinned header, startup, or a body too short
    /// for a decision. So does a session that does not hold the mouse, unless the operator's
    /// own command opened the window: a terminal sends this screen an unreported wheel as
    /// arrow keys, and they would move the selection of a permission request. On the primary
    /// screen that wheel scrolls terminal history.
    pub(super) fn host_modal(&mut self, requested: u16) -> io::Result<bool> {
        if self.hosting() {
            let (cols, rows) = self.screen.terminal_size()?;
            if (cols, rows) != (self.screen.cols, self.screen.rows) {
                self.resize_to(cols, rows, None)?;
            }
        }
        self.unhost_modal();
        if self.closing.is_some() || (self.mouse.is_none() && !self.operator_window()) {
            return Ok(false);
        }
        let Some(session) = &mut self.session else {
            return Ok(false);
        };
        if !session.pinned() || session.starting() {
            return Ok(false);
        }
        // Measured as it will be drawn: without the working row, which hosting removes.
        let requested = requested.max(1);
        session.host(requested);
        let enough = requested.min(crate::interaction_view::MIN_DECISION_ROWS);
        let (editor, status) = self.block_heights(self.screen.cols, self.screen.rows);
        let end = self.screen.rows.saturating_sub(editor + status);
        let mut hosted = self.session.as_ref().is_some_and(|s| s.lent(end) >= enough);
        let was_inactive = self.chat_inactive;
        let mut drawn = Ok(());
        if hosted {
            self.chat_inactive = true;
            // The reader shows no unfolded frame, and none may sit under a dialog.
            drawn = self.screen.fold_all().and_then(|()| self.draw());
            // The reader has its own reasons to stay on the primary screen, and a
            // sub-agent that starts in between makes the footer taller.
            hosted = drawn.is_ok() && self.screen.scrollback.active && self.hosted_rows() >= enough;
        }
        if !hosted {
            self.chat_inactive = was_inactive;
            self.unhost_modal();
            return drawn.map(|()| false);
        }
        // No hold: a window above the footer cannot scroll the screen with a stray wrap, and
        // a terminal that narrows with autowrap off crops the transcript (`WrapFence`).
        self.screen.tty.release()?;
        Ok(true)
    }

    /// Return a hosted window's rows to the transcript and the header to its size.
    pub(super) fn unhost_modal(&mut self) {
        if let Some(session) = &mut self.session {
            session.host(0);
        }
        // The window may have taken the release of a scrollbar drag, too.
        self.screen.scrollback.resize();
        self.screen.scrollback.lent = 0;
    }

    /// Never draw the bar over terminal output. Even a blank last column
    /// can enter scrollback before the presenter hears about a resize.
    pub(super) fn use_reader(&mut self, editor: u16, status: u16) -> io::Result<bool> {
        let screen = &mut self.screen;
        let initial = screen.tail_base == 0 && screen.tail.is_empty() && screen.covered.is_empty();
        // A dialog hosted in the frame keeps the frame on this screen.
        let hosting = self.session.as_ref().is_some_and(Session::hosting);
        let active = (hosting || (!self.mouse_handed_back && !self.chat_inactive))
            && self.closing.is_none()
            && screen.cols >= 4
            && screen.open.is_empty()
            && self.session.as_ref().is_some_and(|s| {
                let height = screen
                    .rows
                    .saturating_sub(editor + status)
                    .saturating_sub(s.top_rows());
                !s.starting()
                    && !s.inspecting()
                    && height > 0
                    && (self.mouse.is_some() || s.pinned())
                    && (hosting
                        || screen.scrollback.reading()
                        || (s.top_rows() != 0
                            && ((initial && self.mouse.is_some())
                                || (s.pinned() && screen.overflows(height)))))
            });
        // Before the first turn the entire area above the editor is
        // transient, even with a scrolling banner. A vertical shrink can
        // archive that artwork before SIGWINCH. Park a correctly sized
        // primary editor now so the first real row has somewhere to go.
        if active && initial && !screen.scrollback.active {
            screen.primary()?;
            screen.relayout(editor, status)?;
        }
        if !active {
            screen.scrollback.close();
            screen.scrollback.resize();
            screen.scrollback.page.clear();
            screen.scrollback.spills.clear();
            screen.scrollback.targets.clear();
        }
        screen.scrollback.active = active;
        Ok(active)
    }

    /// The editor regains normal input on the first editing key. Only
    /// explicit navigation and Escape belong to the reader.
    pub(super) fn scroll_event(&mut self, event: &Event) -> io::Result<bool> {
        let Some(session) = self.session.as_ref() else {
            return Ok(false);
        };
        if self.chat_inactive
            || self.closing.is_some()
            || self.mouse_handed_back
            || (self.mouse.is_none() && (!session.pinned() || matches!(event, Event::Mouse(_))))
            || session.starting()
            || session.inspecting()
        {
            return Ok(false);
        }
        let reading = self.screen.scrollback.reading();
        match event {
            Event::Mouse(mouse) => {
                if self
                    .screen
                    .scrollback
                    .control(mouse.kind, mouse.column, mouse.row)
                {
                    return Ok(true);
                }
                if let Some(delta) = crate::reading::wheel(mouse.kind) {
                    // Explicitly asking for terminal history releases the
                    // mouse. An ordinary scroll must leave row clicks live.
                    if delta < 0 && mouse.modifiers.contains(KeyModifiers::ALT) {
                        self.screen.scrollback.close();
                        self.screen.primary()?;
                        self.hand_back_mouse()?;
                        return Ok(true);
                    }
                    if !self.screen.scrollback.active {
                        if !self.screen.open.is_empty() {
                            if self.screen.fold_wheel(mouse.row, delta)? || delta > 0 {
                                return Ok(true);
                            }
                            self.screen.fold_all()?;
                        }
                        // Docked and foreground commands keep the live end
                        // on the primary screen. Borrow the inspection screen
                        // only for the time the operator is reading history.
                        let start = session.top_rows();
                        if delta > 0 || self.screen.cols < 4 || start >= self.screen.top {
                            return Ok(true);
                        }
                        self.screen
                            .read_page(start, usize::from(self.screen.cols - 1));
                    }
                    self.screen.scrollback.step(delta);
                    return Ok(true);
                }
                if !reading
                    || mouse.row < self.screen.top
                    || !matches!(mouse.kind, MouseEventKind::Down(_))
                {
                    return Ok(false);
                }
            }
            Event::Key(key)
                if key.kind == KeyEventKind::Press
                    && (reading
                        || (session.pinned()
                            && self.screen.scrollback.active
                            && key.code == KeyCode::PageUp
                            && key.modifiers.is_empty())) =>
            {
                let page = self.screen.scrollback.page();
                match key.code {
                    KeyCode::Up => self.screen.scrollback.step(-1),
                    KeyCode::Down => self.screen.scrollback.step(1),
                    KeyCode::PageUp => self.screen.scrollback.step(-page),
                    KeyCode::PageDown => self.screen.scrollback.step(page),
                    KeyCode::Home => self.screen.scrollback.seek(0),
                    KeyCode::F(4) => return Ok(false),
                    KeyCode::Esc | KeyCode::End => self.screen.scrollback.close(),
                    _ => {
                        self.screen.scrollback.close();
                        return Ok(false);
                    }
                }
                return Ok(true);
            }
            Event::Paste(_) if reading => {}
            _ => return Ok(false),
        }
        self.screen.scrollback.close();
        Ok(false)
    }

    pub(super) fn click_history(&mut self, row: u16) {
        if let (Some(session), Some(at)) = (&self.session, self.screen.history_target(row)) {
            self.screen.toggle_history(session, at);
        }
    }

    pub(super) fn reveal_history(&mut self, entry: &Disclosure) -> io::Result<()> {
        let Some(session) = &mut self.session else {
            return Ok(());
        };
        let start = session.top_rows();
        if self.screen.cols < 4
            || start >= self.screen.top
            || matches!(entry, Disclosure::Prompt(_))
        {
            session.expand_entry(entry);
        } else {
            self.screen.fold_all()?;
            if let Some(&(at, _)) = self
                .screen
                .disclosures
                .iter()
                .find(|(_, item)| item.occurrence() == entry.occurrence())
            {
                self.screen
                    .read_page(start, usize::from(self.screen.cols - 1));
                self.screen.toggle_history(session, at);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "presenter_scrollback_test.rs"]
pub(super) mod tests;

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 10:47 EST | Date: 2026-12-25
