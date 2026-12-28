//! Terminal cells occupied by a single wrapped Stream draft.
use newt_core::tty::{
    str_width,
    width::{strip_ansi, visible_char_indices},
};
use ratatui::{style::Style, text::Span};
use std::borrow::Cow;

/// An edit to the displayed line. Never insert padding in the submitted
/// draft or in the recall history.
struct Fill {
    at: usize,
    spaces: usize,
    tab: bool,
}

#[derive(Default)]
pub(super) struct Layout {
    cols: usize,
    pub(super) rows: usize,
    pub(super) cursor_row: usize,
    pub(super) cursor_col: usize,
    reflow_cell: usize,
    fills: Vec<Fill>,
}

impl Layout {
    pub(super) fn measure(prompt: &str, buf: &str, cursor: usize, cols: usize) -> Self {
        let cols = cols.max(1);
        let mut visible = if prompt.contains('\x1b') {
            Cow::Owned(strip_ansi(prompt))
        } else {
            Cow::Borrowed(prompt)
        };
        let prefix = visible.len();
        // A modifier in the draft can join the prompt's last character.
        // Ordinary ASCII drafts need no copy or grapheme scan.
        let ascii = buf.is_ascii();
        if !ascii {
            visible.to_mut().push_str(buf);
        }
        let mut fills = Vec::new();
        let (mut cells, mut caret, mut gaps) = (0, 0, 0);
        let mut byte = 0;
        for glyph in Span::raw(visible.as_ref()).styled_graphemes(Style::default()) {
            let column = cells % cols;
            if glyph.symbol == "\t" {
                // A horizontal tab stops at the last column. Emit spaces
                // so terminals with custom tab stops follow this layout.
                let spaces = if column == 0 && cells > 0 {
                    0
                } else {
                    (8 - column % 8).min(cols - column - 1)
                };
                fills.push(Fill {
                    at: byte,
                    spaces,
                    tab: true,
                });
                cells += spaces;
            } else {
                let width = str_width(glyph.symbol).min(cols);
                let remaining = cols - column;
                if width > remaining {
                    // Some terminals print a narrow base at the margin
                    // before its variation selector arrives. Wrap it first.
                    fills.push(Fill {
                        at: byte,
                        spaces: remaining,
                        tab: false,
                    });
                    cells += remaining;
                    if byte < prefix + cursor {
                        gaps += remaining;
                    }
                }
                cells += width;
            }
            if byte < prefix + cursor {
                caret = cells;
            }
            byte += glyph.symbol.len();
        }
        if ascii {
            cells += buf.len();
            caret += cursor;
        }
        if prefix != prompt.len() && !fills.is_empty() {
            // Map each visible byte offset back to its original position
            // without rewriting ANSI colors or hyperlink targets.
            let mut chars = visible_char_indices(prompt);
            let mut offset = 0;
            for fill in &mut fills {
                if fill.at >= prefix {
                    fill.at += prompt.len() - prefix;
                    continue;
                }
                for (raw, c) in chars.by_ref() {
                    let found = offset == fill.at;
                    offset += c.len_utf8();
                    if found {
                        fill.at = raw;
                        break;
                    }
                }
            }
        }
        Self {
            cols,
            rows: cells.saturating_sub(1) / cols + 1,
            cursor_row: caret / cols,
            cursor_col: caret % cols,
            reflow_cell: (caret - gaps).min(cells.saturating_sub(gaps + 1)),
            fills,
        }
    }

    pub(super) fn write_to(
        &self,
        out: &mut impl std::io::Write,
        prompt: &str,
        buf: &str,
    ) -> std::io::Result<()> {
        if self.fills.is_empty() {
            return write!(out, "{prompt}{buf}");
        }
        let text = format!("{prompt}{buf}");
        let mut start = 0;
        for fill in &self.fills {
            out.write_all(&text.as_bytes()[start..fill.at])?;
            for _ in 0..fill.spaces {
                out.write_all(b" ")?;
            }
            start = fill.at + usize::from(fill.tab);
        }
        out.write_all(&text.as_bytes()[start..])
    }

    /// An exact fill leaves the cursor on the last printed cell. After a
    /// resize, rewind only rows we own with or without terminal reflow.
    pub(super) fn rewind(&self, cols: usize) -> u16 {
        let row = self.cursor_row.min(self.rows.saturating_sub(1));
        let above = if self.cols == cols {
            row
        } else {
            row.min(self.reflow_cell / cols.max(1))
        };
        u16::try_from(above).unwrap_or(u16::MAX)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(prompt_w: usize, buf: &str, cursor: usize, cols: usize) -> (usize, usize, usize) {
        let draw = Layout::measure(&" ".repeat(prompt_w), buf, cursor, cols);
        (draw.rows, draw.cursor_row, draw.cursor_col)
    }

    /// #3804. Byte offsets are different from cell offsets after the
    /// first wide glyph. Each gap belongs to the display only.
    #[test]
    fn two_wide_margins_keep_the_draft_unchanged() {
        let text = "界x❤\u{fe0f}z";
        let mut draft = super::super::ReadState::default();
        draft.insert_str(text);
        let draw = Layout::measure("abc", &draft.buf, draft.cursor, 4);
        let mut rendered = Vec::new();
        draw.write_to(&mut rendered, "abc", &draft.buf).unwrap();
        assert_eq!(rendered, "abc 界x ❤\u{fe0f}z".as_bytes());
        assert_eq!((draw.rows, draw.cursor_col), (3, 3));
        assert_eq!(draft.buf, text);
    }

    /// The wide character skips one cell in a four-column terminal.
    /// Growing to six columns can remove that gap and put the entire
    /// buffer on one row. Repainting must leave the preceding row alone.
    #[test]
    fn width_change_can_remove_padding_before_a_wide_glyph() {
        let draw = Layout::measure("\x1b[32mabc\x1b[0m", "界z", "界z".len(), 4);
        assert_eq!((draw.rows, draw.cursor_row, draw.cursor_col), (2, 1, 3));
        assert_eq!(draw.rewind(4), 1);
        assert_eq!(draw.rewind(6), 0);
        assert_eq!(draw.rewind(2), 1);
    }

    #[test]
    fn layout_wraps_and_places_cursor() {
        // cols=10, prompt width 4 ("[t] "), buffer "abcdefgh" (8) → 12 cells → 2 rows.
        let (rows, crow, ccol) = layout(4, "abcdefgh", 8, 10);
        assert_eq!(rows, 2);
        // cursor at end: cell 12 → row 1, col 2.
        assert_eq!((crow, ccol), (1, 2));
        // empty buffer is one row; cursor sits right after the prompt.
        assert_eq!(layout(4, "", 0, 10), (1, 0, 4));
        // exact-fill: prompt 2 + buf 8 = 10 cells = 1 row; cursor at end wraps to row 1 col 0.
        let (rows, crow, ccol) = layout(2, "abcdefgh", 8, 10);
        assert_eq!((rows, crow, ccol), (1, 1, 0));
    }

    /// #3804. Counting a combining mark as a second cell made an exact
    /// fill rewind into the transcript. A wide glyph cannot straddle rows.
    #[test]
    fn stream_wraps_display_cells_at_the_right_margin() {
        for narrow in ["e\u{301}", "a\u{308}"] {
            assert_eq!(layout(3, narrow, narrow.len(), 4), (1, 1, 0));
        }
        for wide in ["界", "👩‍💻"] {
            assert_eq!(layout(2, wide, wide.len(), 4), (1, 1, 0));
            assert_eq!(layout(3, wide, wide.len(), 4), (2, 1, 2));
            assert_eq!(layout(3, &format!("{wide}z"), wide.len(), 4), (2, 1, 2));
        }
    }

    /// #1409. For ASCII, every byte occupies one column. Check the
    /// cursor and the total row count independently at several widths.
    #[test]
    fn layout_invariants_hold_at_every_width() {
        for cols in [1usize, 2, 7, 10, 13, 40, 80, 200] {
            for prompt_w in [0usize, 1, 4, 11] {
                for buf in ["", "a", "abcdefgh", "hello world, a longer buffer"] {
                    for cursor in [0usize, buf.len() / 2, buf.len()] {
                        // Only split on a char boundary; `layout` slices by byte.
                        if !buf.is_char_boundary(cursor) {
                            continue;
                        }
                        let (rows, crow, ccol) = layout(prompt_w, buf, cursor, cols);
                        let cell = prompt_w + buf[..cursor].chars().count();
                        let total = prompt_w + buf.chars().count();

                        let want_rows = if total == 0 {
                            1
                        } else {
                            (total - 1) / cols + 1
                        };
                        assert_eq!(
                            rows, want_rows,
                            "rows at cols={cols} prompt_w={prompt_w} buf={buf:?}"
                        );
                        assert_eq!(
                            (crow, ccol),
                            (cell / cols, cell % cols),
                            "cursor cell {cell} at cols={cols} prompt_w={prompt_w} buf={buf:?}"
                        );
                        assert!(ccol < cols, "column must stay inside the terminal");
                        assert!(rows >= 1, "a rendered line always occupies a row");
                    }
                }
            }
        }
    }

    /// #1409. A detached or freshly resized terminal can report zero
    /// columns. Treat it as one column to avoid division by zero.
    #[test]
    fn layout_survives_a_zero_width_terminal() {
        assert_eq!(layout(0, "", 0, 0), (1, 0, 0));
        // Every cell lands on its own row when the clamp makes cols == 1.
        // prompt(1) + "ab"(2) = 3 cells → 3 rows; the cursor sits at cell 3,
        // i.e. row 3 — one past the last occupied row. That is the PENDING-WRAP
        // position, and `crow == rows` is correct rather than off-by-one: the
        // terminal has not yet scrolled the next row into existence.
        // `render` leaves the cursor on the last printed row until the
        // following glyph wraps. The exact-fill assertion in
        // `layout_wraps_and_places_cursor` — layout(2, "abcdefgh", 8, 10) ==
        // (1, 1, 0) — is the same situation at a realistic width.
        let (rows, crow, ccol) = layout(1, "ab", 2, 0);
        assert_eq!((rows, crow, ccol), (3, 3, 0));
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 18:51 EST | Date: 2026-12-27
