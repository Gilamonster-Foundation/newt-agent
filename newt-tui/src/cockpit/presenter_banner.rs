//! A pinned banner shares the primary screen with the terminal transcript.
//! Remove just the banner rows before scrolling and insert them back after
//! the write. Real text can leave through the top exactly once. A scrolling
//! banner folds into the initialization entry on the first write.
use super::*;

#[derive(Default)]
pub(super) struct Banner {
    rows: Vec<Row>,
    pinned: bool,
    stale: bool,
}

impl Banner {
    pub(super) fn invalidate(&mut self) {
        self.stale = true;
    }

    pub(super) fn height(&self) -> u16 {
        self.rows.len() as u16
    }

    /// The header left the screen. Whether the session pins one did not change.
    pub(super) fn park(&mut self) {
        *self = Self {
            pinned: self.pinned,
            ..Default::default()
        };
    }

    #[cfg(test)]
    pub(super) fn set_pinned(&mut self, pinned: bool) {
        self.pinned = pinned;
    }

    pub(super) fn pinned(&self) -> bool {
        self.pinned
    }

    fn paint(&self, buf: &mut Vec<u8>, first_unused: u16) -> io::Result<()> {
        for y in 0..first_unused {
            queue!(buf, MoveTo(0, y), Clear(ClearType::CurrentLine))?;
            if let Some(line) = self.rows.get(usize::from(y)) {
                buf.extend_from_slice(line);
            }
        }
        Ok(())
    }

    /// DL discards only the rows we own. The ordinary footer writer can
    /// now scroll straight into native history, with no scroll margins.
    pub(super) fn lift(&self, buf: &mut Vec<u8>, top: u16) -> io::Result<u16> {
        let n = self.height().min(top);
        if n > 0 {
            queue!(buf, MoveTo(0, 0))?;
            write!(buf, "\x1b[{n}M")?;
        }
        Ok(n)
    }

    pub(super) fn restore(&self, buf: &mut Vec<u8>, n: u16) -> io::Result<()> {
        if n > 0 {
            queue!(buf, crossterm::terminal::ScrollDown(n))?;
            self.paint(buf, n)?;
        }
        Ok(())
    }

    pub(super) fn insert(
        &mut self,
        top: u16,
        block: u16,
        rows: u16,
        phys: &[Row],
    ) -> io::Result<(Vec<u8>, InsertPlan)> {
        if self.rows.is_empty() {
            return render_insert(top, block, rows, phys);
        }
        let mut buf = Vec::new();
        let n = self.lift(&mut buf, top)?;
        let (content, mut plan) = render_insert(top - n, block + n, rows, phys)?;
        buf.extend(content);
        self.restore(&mut buf, n)?;
        plan.new_top += n;
        Ok((buf, plan))
    }
}

impl<W: Write> Screen<W> {
    /// When the entire body belongs to Newt we can restore the banner
    /// and layout padding as well. Otherwise leave older shell rows alone.
    pub(super) fn review_start(&self) -> u16 {
        let body = self
            .top
            .saturating_sub(self.banner.height())
            .saturating_sub(self.padding);
        let owned = visible_tail(&self.tail, self.cols, body).count() as u16;
        if owned == body {
            0
        } else {
            self.top - owned
        }
    }

    /// Keep the latest rows above the question. Never copy earlier native
    /// scrollback into the space occupied by a header or layout padding.
    pub(super) fn paint_review_history(&mut self, from: u16, end: u16) -> io::Result<()> {
        let mut bytes = Vec::new();
        erase_block(&mut bytes, from, self.rows)?;
        let header = self.banner.height();
        if from == 0 && end >= header {
            self.banner.paint(&mut bytes, header)?;
        }
        let body = self.top.saturating_sub(header).saturating_sub(self.padding);
        let first = from.max(header).max(end.saturating_sub(body));
        bytes.extend(reveal_region(&self.tail, self.cols, first..end, 0)?);
        self.tty.write_all(&bytes)?;
        self.tty.flush()
    }

    /// Discard only known layout rows. Native history may already hold
    /// part of a conversation and has no way to take a blank line back.
    /// Callers that have lifted the header pass zero for `start`.
    pub(super) fn consume_padding(
        &mut self,
        buf: &mut Vec<u8>,
        start: u16,
        wanted: u16,
    ) -> io::Result<u16> {
        // During resize the blank rows still precede the old block,
        // even when the new block begins further up the screen.
        let n = wanted.min(self.padding).min(self.top.saturating_sub(start));
        if n > 0 {
            queue!(buf, MoveTo(0, start))?;
            write!(buf, "\x1b[{n}M")?;
            self.padding -= n;
        }
        Ok(n)
    }

    pub(super) fn release_startup_banner(&mut self, buf: &mut Vec<u8>) -> io::Result<()> {
        if !self.banner.pinned && !self.banner.rows.is_empty() {
            let n = self.banner.height().min(self.top);
            self.banner.rows.clear();
            self.banner.paint(buf, n)?;
            self.padding = self.padding.saturating_add(n).min(self.top);
        }
        Ok(())
    }

    /// Inline questions may borrow the space occupied by the footer and
    /// some transcript rows. A tall question can also cover the entire
    /// logo. Remove that copy before the terminal starts scrolling.
    pub(super) fn reserve_under_banner(&mut self, plan: &ModalReservation) -> io::Result<Vec<u8>> {
        if plan.start >= self.top {
            return modal_reserve_bytes(self.top, self.rows, plan);
        }
        let mut buf = Vec::new();
        let held = self.banner.lift(&mut buf, self.top)?;
        let keep = if plan.start >= held {
            held
        } else {
            self.banner.rows.clear();
            0
        };
        let room = plan.start - keep;
        let adjusted = plan_modal_reservation(self.top - held, self.rows, self.rows - room);
        let top = self.top - held;
        let removed = self.consume_padding(&mut buf, 0, top.saturating_sub(room))?;
        buf.extend(modal_reserve_bytes(top - removed, self.rows, &adjusted)?);
        self.banner.restore(&mut buf, keep)?;
        Ok(buf)
    }

    /// Return the block to the bottom after an inline question. The
    /// terminal has already committed any displaced rows to scrollback.
    pub(super) fn restore_footer(&mut self, end: u16) -> io::Result<()> {
        let gap = self.top.saturating_sub(end);
        if gap > 0 {
            let mut buf = Vec::new();
            let held = self.banner.lift(&mut buf, end)?;
            queue!(buf, crossterm::terminal::ScrollDown(gap))?;
            self.banner.restore(&mut buf, held)?;
            self.tty.write_all(&buf)?;
            self.tty.flush()?;
            self.clip_visible(end.saturating_sub(held));
            self.padding += gap;
        }
        Ok(())
    }

    /// The terminal can scroll the top of the screen away or bring back
    /// history before delivering SIGWINCH. Account for the body below the
    /// header from the measured footer upwards. Never delete a transcript
    /// row to make space for the next header.
    pub(super) fn detach_resized_banner(
        &mut self,
        buf: &mut Vec<u8>,
        cols: u16,
        rows: u16,
        old_top: u16,
    ) -> io::Result<()> {
        let body = self
            .top
            .saturating_sub(self.banner.height())
            .saturating_sub(self.padding);
        let extra = |row: &Row| {
            if cols >= self.cols {
                0
            } else {
                visible_width(row)
                    .div_ceil(usize::from(cols))
                    .saturating_sub(1) as u16
            }
        };
        let growth = visible_tail(&self.tail, self.cols, body)
            .map(|row| extra(&row))
            .fold(0u16, u16::saturating_add);
        let space = old_top.saturating_sub(body.saturating_add(growth));
        let above = space.saturating_sub(self.padding);
        let logo = self
            .banner
            .rows
            .iter()
            .map(extra)
            .fold(self.banner.height(), u16::saturating_add);
        let pulled = above.saturating_sub(logo);
        // Return any history pulled down above the banner before removing
        // just the remaining artwork. Keep the footer at its measured row.
        if pulled > 0 {
            queue!(buf, MoveTo(0, rows - 1))?;
            buf.extend(std::iter::repeat_n(b'\n', usize::from(pulled)));
        }
        if above > pulled {
            queue!(buf, MoveTo(0, 0))?;
            write!(buf, "\x1b[{}M", above - pulled)?;
        }
        if above > 0 {
            queue!(buf, crossterm::terminal::ScrollDown(above))?;
        }
        self.banner.rows.clear();
        // Both the vacant logo rows and the known spacer now belong
        // to layout. Repainting the banner claims only what it draws.
        if self.anchor_footer {
            self.padding = space;
        }
        Ok(())
    }

    pub(super) fn paint_banner(
        &mut self,
        session: &Session,
        model: &str,
        working: bool,
    ) -> io::Result<()> {
        // The reader can be open when the setting changes, or from the start.
        // Leaving it resizes the primary screen, which needs to know.
        self.banner.pinned = session.pinned();
        if self.inspection.is_some() {
            return Ok(());
        }
        let height = session.top_rows().min(self.top);
        let rows = if height > 0 {
            session
                .banner_lines(model, working)
                .iter()
                .take(usize::from(height))
                .map(|line| {
                    line_to_ansi(line).map(|row| clip_to_width(&row, usize::from(self.cols)))
                })
                .collect::<io::Result<Vec<_>>>()?
        } else {
            Vec::new()
        };
        if !self.banner.stale && self.banner.rows == rows {
            return Ok(());
        }
        self.banner.stale = false;
        let old = self.banner.height().min(self.top);
        let next = rows.len() as u16;
        let mut buf = Vec::new();
        if next > old {
            // Enabling a header mid-conversation may need real space.
            // Only scroll the rows which do not fit below it.
            let available = (self.top - old).saturating_sub(self.padding);
            // A foreground process writes directly to the terminal. Its
            // rows are not in the replay cache. Only known layout padding
            // is safe to claim when restoring a session header.
            let used = if self.anchor_footer {
                available
            } else {
                visible_tail(&self.tail, self.cols, available).count() as u16
            };
            let shift = used.saturating_sub(self.top - next);
            if shift > 0 {
                self.banner.lift(&mut buf, self.top)?;
                // The reader may have just returned space for the header.
                // Delete those blank rows first, or a line feed archives
                // a blank and painting the header erases the oldest reply.
                let returned = self.consume_padding(&mut buf, 0, next - old)?;
                queue!(buf, MoveTo(0, self.rows.saturating_sub(1)))?;
                buf.extend(std::iter::repeat_n(b'\n', usize::from(shift)));
                queue!(buf, crossterm::terminal::ScrollDown(shift + old + returned))?;
                self.padding = 0;
            }
        }
        if self.anchor_footer {
            self.padding = self
                .padding
                .saturating_add(old)
                .saturating_sub(next)
                .min(self.top - next);
        }
        self.banner.rows = rows;
        self.banner.paint(&mut buf, old.max(next))?;
        self.tty.write_all(&buf)
    }
}

#[cfg(test)]
#[path = "presenter_banner_test.rs"]
mod tests;
