//! A session inspection window borrows the visible end of the transcript.
//! On release only those rows may be restored. Once a row has entered
//! native scrollback it must never be copied out of the replay cache.
//! The one exception is a terminal that grew: see [`Screen::reveal_grown`].

use super::*;

impl<W: Write> Screen<W> {
    /// A terminal without cursor reports cannot tell us how many rows
    /// the child wrote. Start it at the bottom with the preceding text
    /// immediately above it so even one line stays beside the footer.
    pub(super) fn begin_command(&mut self) -> io::Result<()> {
        self.shutdown(&[])?;
        if self.anchor_footer && (!cfg!(crossterm_position_to) || !self.can_query_cursor) {
            let last = self.rows - 1;
            if self.top < last {
                execute!(
                    self.tty,
                    crossterm::terminal::ScrollDown(last - self.top),
                    MoveTo(0, last)
                )?;
                self.top = last;
            }
        }
        Ok(())
    }

    pub(super) fn finish_command(
        &mut self,
        rows: u16,
        cursor: Option<(u16, u16)>,
    ) -> io::Result<()> {
        // A child can end on an empty row or in the middle of a line.
        // Feed the first free row into the normal resize path. It moves
        // short output down and scrolls only what the whole footer needs.
        // The foreground process wrote to the tty directly. Old in-place
        // hit targets no longer describe the rows immediately above it.
        if self.anchor_footer {
            #[cfg(feature = "live-spill")]
            self.mark_command(rows, cursor);
            self.clip_visible(0);
        }
        let last = rows - 1;
        let (column, row) = cursor.unwrap_or((1, last));
        self.top = row.min(last);
        if column != 0 {
            if cursor.is_none() {
                execute!(self.tty, MoveTo(0, last))?;
            }
            self.tty.write_all(b"\r\n")?;
            self.top = self.top.saturating_add(1).min(last);
        }
        Ok(())
    }

    /// Clip the cache before making space below it. This prevents a later
    /// click from referring to an excerpt that already scrolled away.
    pub(super) fn clip_visible(&mut self, rows: u16) {
        if !self.anchor_footer {
            return;
        }
        let (first, _) = self.fitting_suffix(rows);
        #[cfg(feature = "live-spill")]
        self.scrollback.older.extend(self.tail.drain(..first));
        #[cfg(not(feature = "live-spill"))]
        self.tail.drain(..first);
        self.tail_base += first as u64;
    }

    /// The terminal grew and left blank rows above the transcript. Fill them
    /// with the rows that had scrolled away, wrapped for the new width (#4093).
    /// Those rows are in native scrollback too, a cost accepted in #3143.
    ///
    /// `shown` is how many rows of text were above the block. Holding more
    /// than that proves all of it was ours, so no row of the shell or of a
    /// child program is painted over. `false` when there is nothing to add.
    /// A pinned session reads overflow in its own window and logs each row
    /// once, so it is left alone. `header` rows stay free for the banner.
    pub(super) fn reveal_grown(
        &mut self,
        buf: &mut Vec<u8>,
        shown: u16,
        header: u16,
        old_cols: u16,
    ) -> io::Result<bool> {
        if !self.anchor_footer || self.banner.pinned() {
            return Ok(false);
        }
        #[cfg(feature = "live-spill")]
        self.recall();
        let body = self.top.saturating_sub(header);
        // Not every terminal reflows. Count at the width that gives fewer rows.
        let widest = self.cols.max(old_cols);
        if visible_tail(&self.tail, widest, body).count() <= usize::from(shown) {
            return Ok(false);
        }
        #[cfg(feature = "live-spill")]
        {
            // Any command output above our rows is off the screen now.
            self.scrollback.prior_targets.clear();
            self.rewrap_documents();
        }
        for y in 0..self.top {
            queue!(buf, MoveTo(0, y), Clear(ClearType::CurrentLine))?;
        }
        let painted = visible_tail(&self.tail, self.cols, body).count() as u16;
        buf.extend(reveal_region(
            &self.tail,
            self.cols,
            self.top - painted..self.top,
            0,
        )?);
        self.padding = self.top - painted;
        self.clip_visible(painted);
        Ok(true)
    }

    /// Never borrow a fragment of a wrapped line.
    fn fitting_suffix(&self, mut rows: u16) -> (usize, u16) {
        let limit = rows;
        let mut first = self.tail.len();
        for line in self.tail.iter().rev() {
            let n = wrap_row(line, usize::from(self.cols)).len();
            if n > usize::from(rows) {
                break;
            }
            rows -= n as u16;
            first -= 1;
        }
        (first, limit - rows)
    }

    /// Only complete rows written by this presenter are eligible. Other
    /// rows (including shell history) still move up by ordinary scrolling.
    pub(super) fn cover(&mut self, height: u16, status: u16) {
        if !self.anchor_footer || self.tail.is_empty() {
            return;
        }
        // An in-place F4 spill owns its excerpt until it folds. Never
        // move those rows out of the cache while that window is active.
        #[cfg(feature = "live-spill")]
        if !self.open.is_empty() {
            return;
        }
        let overlap = self
            .top
            .saturating_sub(self.rows - height)
            .min(self.top.saturating_sub(self.banner.height()))
            .min(height.saturating_sub(status + 1));
        if overlap == 0 {
            return;
        }
        debug_assert!(self.covered.is_empty());
        let (start, borrowed) = self.fitting_suffix(overlap);
        self.covered = self.tail.drain(start..).collect();
        self.top -= borrowed;
    }

    /// Reuse the normal writer to put the covered rows back where they
    /// came from. If the terminal shrank, rewrap at its current width and
    /// allow any excess to pass into native scrollback once, in order.
    pub(super) fn uncover(&mut self) -> io::Result<()> {
        if self.covered.is_empty() {
            return Ok(());
        }
        let rows = std::mem::take(&mut self.covered);
        let height = rows
            .iter()
            .map(|r| wrap_row(r, usize::from(self.cols)).len())
            .sum::<usize>()
            .min(usize::from(self.block_h)) as u16;
        self.block_h = self
            .block_h
            .saturating_sub(height)
            .max(self.status_rows + 1);
        self.write_rows(rows, TranscriptWrite::Restore)
    }
}

/// Preserve the primary viewport for as long as the reader stays in
/// the inspector. Reopening it on every resize can split a transcript
/// preview across the rows that tmux returns from scrollback.
pub(super) struct Inspection {
    guard: crate::transcript_pager::AltScreenGuard,
    size: (u16, u16),
    resized: bool,
    top: u16,
    parked: u16,
    height: u16,
    status: u16,
    lingers: bool,
}

impl<W: Write> Screen<W> {
    /// Remove the live header and its reserved space together. Otherwise
    /// the next command or resize can archive them between two turns.
    pub(super) fn park_header(&mut self, bytes: &mut Vec<u8>) -> io::Result<u16> {
        if !self.anchor_footer {
            return Ok(0);
        }
        let held = self.banner.lift(bytes, self.top)?;
        self.banner.park();
        Ok(held + self.consume_padding(bytes, 0, self.top - held)?)
    }
}

impl Screen {
    /// A real grow can finish inside the alternate screen, with no second
    /// resize event. A change of height still belongs to the resize handler.
    pub(super) fn primary_growth(&mut self) -> Option<u16> {
        if self.inspection.is_some()
            || self.caret_frame.is_none()
            || !self.tty.state.reflowing.swap(false, Ordering::Relaxed)
        {
            return None;
        }
        let (cols, rows) = self.terminal_size().ok()?;
        (rows == self.rows && cols > self.cols).then_some(cols)
    }

    /// A terminal can move visible rows to scrollback *before* delivering
    /// SIGWINCH. Park the header and spacer before opening a reader.
    /// Keep the live session, keys and editor with the same presenter.
    pub(super) fn inspect_on(&mut self, editor: u16, status: u16) -> io::Result<()> {
        if self.inspection.is_none() {
            self.uncover()?;
            #[cfg(feature = "live-spill")]
            self.fold_all()?;
            self.moved_cursor()?;
            let mut bytes = Vec::new();
            let parked = self.park_header(&mut bytes)?;
            erase_block(&mut bytes, self.top - parked, self.rows)?;
            let primary_top = self.top - parked;
            if self.anchor_footer && primary_top < self.rows - 1 {
                // A multiplexer can reclaim a scrollbar column on entry and
                // put it back after the first cursor report on exit. Keep
                // the primary at full height across both reflows without
                // moving the first free row below the transcript.
                queue!(
                    bytes,
                    MoveTo(0, self.rows - 1),
                    crossterm::style::Print(' '),
                    MoveTo(0, primary_top)
                )?;
            }
            self.tty.write_all(&bytes)?;
            self.tty.flush()?;
            let out = crate::inline_viewport::PanelOut::Tty(self.tty.try_clone()?);
            self.inspection = Some(Inspection {
                guard: crate::transcript_pager::AltScreenGuard::enter_on(out, None)?,
                size: (self.cols, self.rows),
                resized: false,
                top: self.top,
                parked,
                height: self.block_h,
                status: self.status_rows,
                lingers: self.status_lingers,
            });
            self.term.clear()?;
        }
        self.fit_inspection(self.cols, self.rows, editor, status)
    }
}

impl<W: Write> Screen<W> {
    /// The guard holds every row, so changing the viewport here cannot
    /// displace a primary transcript row or require a new region lease.
    pub(super) fn fit_inspection(
        &mut self,
        cols: u16,
        rows: u16,
        editor: u16,
        status: u16,
    ) -> io::Result<()> {
        let height = (editor + status).clamp(1, rows);
        let top = rows - height;
        self.status_lingers = false;
        if (
            self.cols,
            self.rows,
            self.top,
            self.block_h,
            self.status_rows,
        ) == (cols, rows, top, height, status)
        {
            return Ok(());
        }
        if let Some(saved) = &mut self.inspection {
            // Shrinking and growing back can pull primary transcript rows
            // down even though the final dimensions match the saved size.
            saved.resized |= (cols, rows) != saved.size;
        }
        self.cols = cols;
        self.rows = rows;
        self.top = top;
        self.block_h = height;
        self.status_rows = status;
        #[cfg(feature = "live-spill")]
        {
            self.forget_pointer();
            self.scrollback.resize();
        }
        // Even Terminal::resize clears the viewport. Defer both operations
        // until draw_frame has opened its synchronized write (#3858).
        self.forget_caret();
        self.inspection_dirty = true;
        Ok(())
    }

    /// Resume the primary screen before any transcript write, teardown or
    /// blocking question outside the frame. Adapt to its new size just once
    /// on return.
    pub(super) fn primary(&mut self) -> io::Result<()> {
        let Some(saved) = self.inspection.take() else {
            return Ok(());
        };
        #[cfg(feature = "live-spill")]
        let pending = {
            let count = std::mem::take(&mut self.scrollback.pending);
            self.tail
                .split_off(self.tail.len() - count)
                .into_iter()
                .collect::<Vec<_>>()
        };
        let (cols, rows) = (self.cols, self.rows);
        drop(saved.guard);
        #[cfg(feature = "live-spill")]
        {
            self.forget_pointer();
            self.scrollback.active = false;
            self.scrollback.resize();
        }
        self.forget_caret();
        (self.cols, self.rows) = saved.size;
        self.top = saved.top;
        self.block_h = saved.height;
        self.status_rows = saved.status;
        self.status_lingers = saved.lingers;
        if saved.resized {
            // Before entering the temporary screen we left the primary
            // cursor at column zero just below the last transcript line.
            // A grow can pull rows back down from native scrollback.
            self.top -= saved.parked;
            let restored = self.restored_top(rows).min(rows - 1);
            // The extra columns may belong only to the reader. Keep the
            // first primary paint inside the width both buffers have seen.
            // Once painted, accept a confirmed grow on the next frame.
            let reflowing = self.anchor_footer && cols > self.cols;
            self.tty.state.reflowing.store(reflowing, Ordering::Relaxed);
            let cols = if reflowing { self.cols } else { cols };
            let status = self.status_rows.min(rows.saturating_sub(1));
            let editor = (self.block_h - self.status_rows).min(rows - status);
            self.resize(cols, rows, editor, status, Some(restored))?;
        } else if saved.parked > 0 {
            self.restore_footer(saved.top - saved.parked)?;
        }
        self.rebuild_term()?;
        #[cfg(feature = "live-spill")]
        if !pending.is_empty() {
            self.write_rows(pending, TranscriptWrite::Append)?;
        }
        Ok(())
    }

    pub(super) fn primary_cursor(&mut self) -> Option<(u16, u16)> {
        if self.can_query_cursor {
            if let Some(_reader) = newt_core::tty::try_watch_stdin() {
                // A cursor query emits no glyphs. Keep autowrap enabled
                // if the host reflows the primary while answering it.
                match PtyCapture::query_cursor_on(&mut self.tty.file) {
                    Ok(position) => return Some(position),
                    Err(_) => self.can_query_cursor = false,
                }
            }
        }
        None
    }

    fn restored_top(&mut self, rows: u16) -> u16 {
        self.primary_cursor().map_or_else(
            || self.top.saturating_add(rows.saturating_sub(self.rows)),
            |(_, y)| y,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::screen_with_block;
    use super::*;

    /// A one-line !date used to leave a screenful of blank lines before
    /// the plan. The space below the child belongs to the layout again.
    #[test]
    #[serial_test::serial(tty_arbiter)]
    fn short_shell_output_stays_next_to_the_plan() {
        let (mut screen, log) = screen_with_block(100, 57, 48, 9, &[], (0, 55));
        screen.anchor_footer = true;
        screen.padding = 26;
        screen.shutdown(&[]).unwrap();
        screen.finish_command(57, Some((0, 23))).unwrap();
        screen.resize(100, 57, 9, 0, None).unwrap();
        assert_eq!(screen.padding, 25, "{}", log.text());
        assert_eq!(screen.viewport_rect().bottom(), 57);
        assert!(!log.text().contains('\n'), "{}", log.text());
    }

    /// A second command must neither archive the first command's lower
    /// gap nor erase an unterminated last line when restoring the footer.
    #[test]
    #[ignore = "real tmux terminal; weekly/release real-resource tier"]
    #[serial_test::serial(tty_arbiter)]
    fn consecutive_shell_commands_leave_no_layout_rows_in_history() {
        use super::super::tests::{screen_on, RealTerminal};
        let Some(term) = RealTerminal::open() else {
            return;
        };
        let mut screen = screen_on((term.tty(), term.tty()), 80, 24, 0, 24, &[], (0, 0));
        screen.anchor_footer = true;
        screen.relayout(8, 0).unwrap();
        for (i, (output, x)) in [("Monday\r\n", 0), ("Tuesday", 7)].into_iter().enumerate() {
            screen
                .insert_rows(vec![format!("cmd{i}").into_bytes()])
                .unwrap();
            screen.shutdown(&[]).unwrap();
            term.tty().write_all(output.as_bytes()).unwrap();
            let page = term.screen(|p| p.iter().any(|l| l == output.trim_end()));
            assert!(page.iter().any(|l| l == output.trim_end()), "{page:?}");
            screen
                .finish_command(24, Some((x, term.cursor_row())))
                .unwrap();
            screen.resize(80, 24, 8, 0, None).unwrap();
            let page = term.screen(|p| p[15] == output.trim_end());
            assert_eq!(page[15], output.trim_end(), "{page:?}");
        }
        screen.shutdown(b"done").unwrap();
        let history = term.history(|p| p.iter().any(|l| l == "done"));
        assert_eq!(
            &history[..5],
            ["cmd0", "Monday", "cmd1", "Tuesday", "done"],
            "{history:?}"
        );
    }

    #[cfg(feature = "live-spill")]
    const REPLY: &str = "Alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi.";

    /// Forty numbered rows, then a reply published at the screen's width.
    #[cfg(feature = "live-spill")]
    fn publish_reply<W: Write>(s: &mut Screen<W>) {
        let mut rows: Vec<String> = (0..40).map(|n| format!("T{n:02}")).collect();
        let doc = crate::cockpit::documents::Published::with_links(
            crate::session_history::Document {
                source: [REPLY; 6].join("\n\n").into(),
                color: true,
                reply: false,
            },
            usize::from(s.cols),
            &mut rows,
            false,
        );
        s.insert_rows(rows.into_iter().map(String::into_bytes).collect())
            .unwrap();
        s.scrollback.documents.push_back(doc);
    }

    /// #4093. Zooming a pane left the transcript in its lower half, under
    /// blank rows, and the next grow could not bring the rest back.
    #[test]
    #[ignore = "real tmux terminal; weekly/release real-resource tier"]
    #[serial_test::serial(tty_arbiter)]
    #[cfg(feature = "live-spill")]
    fn a_zoomed_pane_is_filled_and_wrapped_for_its_new_width() {
        use super::super::tests::{screen_on, RealTerminal};
        let Some(term) = RealTerminal::open() else {
            return;
        };
        let mut s = screen_on((term.tty(), term.tty()), 80, 24, 0, 3, &[], (0, 0));
        s.anchor_footer = true;
        // Only the output side belongs to tmux.
        s.can_query_cursor = false;
        let paint = |s: &mut Screen<std::fs::File>| {
            term.paint_block(s.top, 3);
            s.painted_widths = vec![2, 2, 2];
            s.caret_frame = Some(CaretFrame {
                top: s.top,
                block_h: 3,
                cols: s.cols,
                rows: s.rows,
                y: s.top + 1,
                x: 2,
            });
        };
        paint(&mut s);
        let resize = |s: &mut Screen<std::fs::File>, cols: u16, rows: u16| {
            // tmux adds rows at the bottom when it has no history to pull.
            term.screen(|_| true);
            term.tmux(&["clear-history"]);
            term.tmux(&[
                "resize-window",
                "-x",
                &cols.to_string(),
                "-y",
                &rows.to_string(),
            ]);
            let top = term.cursor_row();
            s.resize(cols, rows, 3, 0, Some(top - 1)).unwrap();
            paint(s);
        };
        resize(&mut s, 40, 24);
        publish_reply(&mut s);
        paint(&mut s);
        for (cols, rows) in [(100, 50), (40, 24), (100, 50)] {
            resize(&mut s, cols, rows);
            let want = if cols == 100 { REPLY } else { "T39" };
            let page = term.screen(|p| p.iter().any(|l| l.contains(want)));
            let top = usize::from(s.top);
            assert_eq!(top, usize::from(rows) - 3);
            assert!(!page[top - 1].is_empty(), "{cols}x{rows}: {page:#?}");
            if cols == 100 {
                assert_eq!(s.padding, 0);
                assert!(page[0].starts_with('T'), "{page:#?}");
                let whole = page.iter().filter(|l| l.contains(REPLY)).count();
                assert_eq!(whole, 6, "each paragraph fits one line: {page:#?}");
                let numbered = page
                    .iter()
                    .filter(|l| l.starts_with('T'))
                    .collect::<Vec<_>>();
                assert!(numbered.windows(2).all(|w| w[0] < w[1]), "{numbered:?}");
                assert_eq!(numbered.last().unwrap().as_str(), "T39");
            }
        }
    }

    /// The row numbers a click resolves against follow the new layout.
    #[test]
    #[serial_test::serial(tty_arbiter)]
    #[cfg(feature = "live-spill")]
    fn a_grow_keeps_row_numbers_in_step_with_the_new_wrapping() {
        let (mut s, _) = screen_with_block(40, 24, 21, 3, &[], (0, 21));
        s.anchor_footer = true;
        publish_reply(&mut s);
        let end = s.tail_base + s.tail.len() as u64;
        let entry = || crate::cockpit::session::Disclosure::Activity(Default::default());
        s.insert_rows(vec![b"open me".to_vec()]).unwrap();
        s.disclosures.push((end, entry()));
        s.resize(100, 50, 3, 0, Some(21)).unwrap();
        let (at, _) = s.disclosures[0];
        assert!(at < end, "the reply takes fewer rows now");
        assert_eq!(s.tail[(at - s.tail_base) as usize], b"open me");
        let doc = &s.scrollback.documents[0];
        assert_eq!(doc.original_width, 100);
        assert_eq!(doc.start + doc.count as u64, at);
    }

    /// The pane may hold text newt didn't write. Filling the space above it
    /// with older rows would put the transcript on top of it.
    #[test]
    #[serial_test::serial(tty_arbiter)]
    fn a_grow_never_paints_over_the_output_of_a_command() {
        let (mut s, log) = screen_with_block(80, 24, 21, 3, &[], (0, 21));
        s.anchor_footer = true;
        s.insert_rows((0..40).map(|n| format!("T{n:02}").into_bytes()).collect())
            .unwrap();
        s.shutdown(&[]).unwrap();
        s.finish_command(24, Some((0, 20))).unwrap();
        s.resize(80, 24, 3, 0, None).unwrap();
        s.insert_rows(vec![b"after".to_vec()]).unwrap();
        let before = log.text().len();
        s.resize(80, 50, 3, 0, Some(21)).unwrap();
        let text = log.text()[before..].to_string();
        assert!(!text.contains("T3") && !text.contains("after"), "{text:?}");
    }

    /// Text from before newt started may share the pane. Without a measured
    /// position, or on a terminal that does not reflow, newt cannot tell that
    /// every visible row is its own.
    #[test]
    #[serial_test::serial(tty_arbiter)]
    fn a_grow_leaves_rows_alone_when_they_may_belong_to_the_shell() {
        // 40 rows held, and a grow nobody measured.
        let (mut s, log) = screen_with_block(80, 40, 37, 3, &[], (0, 37));
        s.anchor_footer = true;
        s.insert_rows((0..40).map(|n| format!("T{n:02}").into_bytes()).collect())
            .unwrap();
        let before = log.text().len();
        s.resize(80, 80, 3, 0, None).unwrap();
        assert!(!log.text()[before..].contains("T39"), "unmeasured");
        drop(s);
        // 13 shell rows above 8 of ours, each as wide as the old screen.
        let (mut s, log) = screen_with_block(120, 24, 13, 3, &[], (0, 13));
        s.anchor_footer = true;
        s.insert_rows(vec![vec![b'x'; 120]; 8]).unwrap();
        assert_eq!(s.top, 21);
        let before = log.text().len();
        s.resize(40, 50, 3, 0, Some(21)).unwrap();
        assert!(!log.text()[before..].contains('x'), "narrower and taller");
    }

    /// A click just above the newest rows used to reach a control whose line
    /// the repaint had replaced.
    #[test]
    #[serial_test::serial(tty_arbiter)]
    #[cfg(feature = "live-spill")]
    fn a_repaint_forgets_the_controls_above_an_earlier_command() {
        let (mut s, _) = screen_with_block(80, 24, 21, 3, &[], (0, 21));
        s.anchor_footer = true;
        s.insert_rows((0..30).map(|n| format!("T{n:02}").into_bytes()).collect())
            .unwrap();
        s.scrollback.prior_targets.push((4, 1));
        s.resize(80, 60, 3, 0, Some(21)).unwrap();
        assert_eq!(s.padding, 27);
        assert!(s.scrollback.prior_targets.is_empty());
    }

    /// A pinned session shows older rows in its own window. Its log on the
    /// primary screen holds each row once.
    #[test]
    #[serial_test::serial(tty_arbiter)]
    fn a_grow_repaints_in_docked_mode_only() {
        for pinned in [false, true] {
            let (mut s, log) = screen_with_block(80, 24, 21, 3, &[], (0, 21));
            s.anchor_footer = true;
            s.banner.set_pinned(pinned);
            s.insert_rows((0..60).map(|n| format!("T{n:02}").into_bytes()).collect())
                .unwrap();
            let before = log.text().len();
            s.resize(80, 50, 3, 0, Some(21)).unwrap();
            let text = log.text()[before..].to_string();
            assert_eq!(text.contains("\x1b[1;1H\x1b[2KT13"), !pinned, "{text:?}");
            assert_eq!(text.contains("T59"), !pinned, "{text:?}");
        }
    }

    /// On a terminal without cursor reports, an unknown last column may
    /// reserve one line. It must never reserve the entire unused pane.
    #[test]
    #[ignore = "real tmux terminal; weekly/release real-resource tier"]
    #[serial_test::serial(tty_arbiter)]
    fn quiet_terminal_keeps_command_output_by_the_footer() {
        use super::super::tests::{screen_on, RealTerminal};
        let Some(term) = RealTerminal::open() else {
            return;
        };
        let mut s = screen_on((term.tty(), term.tty()), 80, 24, 0, 24, &[], (0, 0));
        s.anchor_footer = true;
        s.can_query_cursor = false;
        s.relayout(8, 0).unwrap();
        for line in ["Monday\r\n", "Tuesday"] {
            s.insert_rows(vec![b"!date".to_vec()]).unwrap();
            s.begin_command().unwrap();
            term.tty().write_all(line.as_bytes()).unwrap();
            s.finish_command(24, None).unwrap();
            s.resize(80, 24, 8, 0, None).unwrap();
            let page = term.screen(|p| p[14..16].iter().any(|l| l == line.trim_end()));
            assert!(
                page[14..16].iter().any(|l| l == line.trim_end()),
                "{page:?}"
            );
        }
    }

    /// #3793. Do not reveal old scrollback or a clipped part of a line
    /// when a draft or an inspection window gives back its rows.
    #[test]
    #[serial_test::serial(tty_arbiter)]
    fn covering_returns_only_whole_visible_rows_before_the_next_commit() {
        let (mut screen, log) = screen_with_block(12, 8, 5, 3, &[2, 2, 2], (0, 6));
        screen.anchor_footer = true;
        screen
            .tail
            .extend(["past", "A", "B", "C", "wrap this line"].map(|s| s.as_bytes().to_vec()));
        screen.relayout(5, 1).unwrap();
        assert_eq!(screen.top, 2);
        assert_eq!(screen.covered, [b"C".to_vec(), b"wrap this line".to_vec()]);
        screen.relayout(3, 1).unwrap();
        // One row cannot hold the final two-row entry.
        assert!(screen.covered.is_empty());
        assert_eq!(screen.top, 4);
        screen.relayout(2, 1).unwrap();
        assert!(!log.text().contains("past"));
        screen.relayout(7, 1).unwrap();
        screen.insert_rows(vec![b"D".to_vec()]).unwrap();
        assert!(screen.covered.is_empty());
        assert_eq!(screen.tail.back().unwrap(), b"D");
        assert!(!log.text().contains("past"));
        assert_eq!(screen.viewport_rect().bottom(), 8);
    }

    /// The ready screen parked only layout. The cursor moved down by
    /// the number of rows the terminal pulled from native scrollback.
    #[test]
    #[serial_test::serial(tty_arbiter)]
    fn growing_an_empty_primary_returns_shell_rows_to_history() {
        let (mut screen, log) = screen_with_block(103, 40, 0, 3, &[], (0, 0));
        screen.anchor_footer = true;
        screen.forget_caret();
        screen.resize(103, 57, 3, 0, Some(17)).unwrap();
        assert_eq!(log.text().matches('\n').count(), 17, "{:?}", log.text());
        assert_eq!(screen.padding, screen.top);
    }

    /// #3793. On return from a taller inspector the saved viewport can
    /// begin below the new screen. Move the transcript up before painting
    /// the shorter screen's footer or its last lines are overwritten.
    #[test]
    #[serial_test::serial(tty_arbiter)]
    fn a_shorter_primary_keeps_the_last_line_even_without_a_cursor_reply() {
        let (mut screen, log) = screen_with_block(80, 24, 18, 6, &[], (0, 18));
        screen.anchor_footer = true;
        screen.can_query_cursor = false;
        screen.forget_caret();
        screen.resize(36, 13, 5, 1, None).unwrap();
        assert_eq!(screen.top, 7);
        assert_eq!(log.text().matches('\n').count(), 5, "{:?}", log.text());
        assert!(log.text().contains("\x1b[13;1H\x1b[J"), "{:?}", log.text());
    }

    #[test]
    fn erasing_a_full_height_inspector_does_not_archive_it() {
        let mut bytes = Vec::new();
        erase_block(&mut bytes, 0, 1).unwrap();
        let one = String::from_utf8(bytes).unwrap();
        assert!(one.contains("\x1b[2K"), "{one:?}");
        assert!(!one.contains("\x1b[J"));
        let mut bytes = Vec::new();
        erase_block(&mut bytes, 0, 20).unwrap();
        let tall = String::from_utf8(bytes).unwrap();
        assert!(tall.contains("\x1b[2;1H\x1b[J"), "{tall:?}");
        assert!(tall.ends_with("\x1b[1;1H"));
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 20:36 EST | Date: 2026-12-27
