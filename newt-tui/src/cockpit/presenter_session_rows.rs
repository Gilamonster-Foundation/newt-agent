//! A session inspection window borrows the visible end of the transcript.
//! On release only those rows may be restored. Once a row has entered
//! native scrollback it must never be copied out of the replay cache.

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
        self.banner = Default::default();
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
