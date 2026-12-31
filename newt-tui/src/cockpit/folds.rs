//! A completed spill, unfolded where it sits in the transcript.
//!
//! A long tool result is committed as an excerpt: head rows, a `▲ N lines
//! hidden` marker naming its handle, tail rows. While those rows are still on
//! the screen the presenter can repaint them, so the excerpt can open into a
//! window over the retained body and close back to the same rows. Rows that
//! have scrolled into the terminal's own scrollback cannot be repainted, and
//! are never touched.
//!
//! Pure: this module finds excerpts in rows of text and draws an open window
//! as rows. Where the rows are on the screen, and what to repaint, is
//! [`super::presenter`]'s. The window's size, offset and scrollbar thumb are
//! `newtui`'s `fold_list` component.

use std::sync::Arc;

use super::prompt::PromptRow;
#[cfg(test)]
use newt_core::ColorMode;
use newtui::components::fold_list::{thumb, FoldLimits, FoldList};
use newtui::{Component as _, Key};

use super::ansi::{clip_to_width, visible_width, Row};

/// The fewest body rows worth opening a window for: one more than an excerpt
/// already shows.
pub(crate) const MIN_WINDOW: usize = 4;

/// A committed excerpt among transcript rows: `len` rows from `start`, and the
/// spill handle its marker names.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Excerpt {
    pub start: usize,
    pub len: usize,
    pub handle: String,
}

/// A row's text without its styling.
fn plain(row: &[u8]) -> String {
    let mut out = Vec::with_capacity(row.len());
    let mut bytes = row.iter().copied();
    while let Some(byte) = bytes.next() {
        if byte != 0x1b {
            out.push(byte);
        } else if bytes.next() == Some(b'[') {
            // A control sequence ends on its first byte in `@`..=`~`.
            bytes.find(|b| (0x40..=0x7e).contains(b));
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The handle inside `/spill open [...]` and the number of rows in its marker.
/// ToolDisplay wraps long markers with a two-space continuation gutter.
fn marker(rows: &[String]) -> Option<(String, usize)> {
    let mut parts = rows.iter();
    let mut part = parts.next()?.strip_prefix("▲ ")?;
    let mut text = std::borrow::Cow::Borrowed(part);
    while !part.contains(']') {
        part = parts.next()?.strip_prefix("  ")?;
        text.to_mut().push_str(part);
    }
    Some((spill_handle(&text)?.to_owned(), rows.len() - parts.len()))
}

pub(super) fn spill_handle(text: &str) -> Option<&str> {
    let (_, rest) = text.split_once("/spill open [")?;
    let (handle, _) = rest.split_once(']')?;
    (!handle.is_empty()).then_some(handle)
}

/// Every committed excerpt in `rows`, top to bottom.
pub(crate) fn excerpts<'a>(rows: impl IntoIterator<Item = &'a [u8]>) -> Vec<Excerpt> {
    let text: Vec<String> = rows.into_iter().map(plain).collect();
    let mut found = Vec::new();
    let mut at = 0;
    while at < text.len() {
        let Some((handle, marker_rows)) = marker(&text[at..]) else {
            at += 1;
            continue;
        };
        let mut start = at;
        while start > 0 && text[start - 1].starts_with("▒ ") {
            start -= 1;
        }
        // Tail rows carry `▒`, and the last one `▓`.
        let mut end = at + marker_rows;
        while end < text.len() && text[end].starts_with("▒ ") {
            end += 1;
        }
        if end < text.len() && text[end].starts_with("▓ ") {
            end += 1;
        }
        found.push(Excerpt {
            start,
            len: end - start,
            handle,
        });
        at = end;
    }
    found
}

/// An open window over one retained body.
pub(crate) struct Window {
    lines: Lines,
    fold: FoldList,
}

pub(super) enum Lines {
    Spill(Arc<[String]>),
    Prompt(Vec<PromptRow>),
}

impl Lines {
    pub fn len(&self) -> usize {
        match self {
            Self::Spill(lines) => lines.len(),
            Self::Prompt(lines) => lines.len(),
        }
    }
}

impl Window {
    /// Open `lines` in a window of at most `rows` body rows.
    pub(super) fn new(lines: Lines, rows: usize) -> Self {
        let rows = rows.max(1);
        let mut fold = FoldList::new(
            [lines.len()],
            FoldLimits {
                height: rows + 1,
                window: rows,
                preview: 0,
            },
        );
        fold.set_expanded(0, true);
        Self { lines, fold }
    }

    pub(super) fn prompt_at(&self, row: usize) -> Option<&PromptRow> {
        let Lines::Prompt(lines) = &self.lines else {
            return None;
        };
        lines.get(self.shown().nth(row)?)
    }

    /// The body lines in view.
    fn shown(&self) -> std::ops::Range<usize> {
        self.fold.window(0).unwrap_or(0..0)
    }

    /// Rows this window draws: its header, then the lines in view.
    pub(crate) fn height(&self) -> usize {
        1 + self.shown().len()
    }

    /// Spill controls lead the result. A prompt keeps its quoted text
    /// contiguous, with its only control just below the last visible line.
    pub(crate) fn control_row(&self) -> usize {
        if matches!(self.lines, Lines::Prompt(_)) {
            self.shown().len()
        } else {
            0
        }
    }

    /// Scroll with a key. `true` when the view moved.
    pub(crate) fn key(&mut self, key: Key) -> bool {
        let before = self.shown();
        self.fold.handle(key);
        self.shown() != before
    }

    /// Scroll by `delta` lines (negative is up). `true` when the view moved.
    pub(crate) fn scroll(&mut self, delta: isize) -> bool {
        let before = self.shown();
        self.fold.scroll(0, delta);
        self.shown() != before
    }

    /// The window as `cols`-wide rows, one screen row each.
    pub(crate) fn rows(&self, cols: usize, focused: bool) -> Vec<Row> {
        let shown = self.shown();
        let total = self.lines.len();
        let bar = thumb(total, shown.len(), shown.start);
        let prompt = self.prompt_at(0);
        let ascii = prompt.is_some_and(|row| row.color.is_mono());
        let keys = if focused {
            " · ↑↓ scroll · Space fold · Tab next · Esc prompt"
        } else {
            " · F4 focuses"
        };
        let mut rows = Vec::with_capacity(self.height());
        if prompt.is_none() {
            let head = format!(
                "▾ lines {}-{} of {total}{keys}",
                (shown.start + 1).min(total),
                shown.end
            );
            let mut head = clip_to_width(head.as_bytes(), cols.saturating_sub(1));
            if focused {
                head.splice(0..0, *b"\x1b[7m");
            }
            rows.push(head);
        }
        // Indent, text, one blank, the scrollbar, and the last column left
        // free: a glyph there is where a miscounted width would wrap.
        let text_cols = cols.saturating_sub(5).max(1);
        for at in shown.clone() {
            let mut row = match &self.lines {
                Lines::Prompt(lines) => lines[at]
                    .render(if bar.is_some() { text_cols + 3 } else { cols })
                    .into_bytes(),
                Lines::Spill(lines) => {
                    let safe: String = lines[at]
                        .chars()
                        .map(|c| if c.is_control() { ' ' } else { c })
                        .collect();
                    let mut row = b"  ".to_vec();
                    row.extend(clip_to_width(safe.as_bytes(), text_cols));
                    row
                }
            };
            if bar.is_some() || prompt.is_none() {
                let pad = (text_cols + 3).saturating_sub(visible_width(&row));
                row.extend(std::iter::repeat_n(b' ', pad));
            }
            match &bar {
                None => {}
                Some(thumb) if thumb.contains(&(at - shown.start)) => {
                    row.extend_from_slice(if ascii { b"#" } else { "█".as_bytes() });
                }
                Some(_) if ascii => row.push(b'|'),
                Some(_) => row.extend_from_slice("\x1b[90m░".as_bytes()),
            }
            rows.push(row);
        }
        if prompt.is_some() {
            rows.push(clip_to_width(
                if ascii {
                    b"v less..."
                } else {
                    "▾ less...".as_bytes()
                },
                cols.saturating_sub(1),
            ));
        }
        rows
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(text: &[&str]) -> Vec<Vec<u8>> {
        text.iter().map(|t| t.as_bytes().to_vec()).collect()
    }

    fn body(n: usize) -> Arc<[String]> {
        (1..=n).map(|i| format!("line {i}")).collect()
    }

    fn prompt(n: usize, color: ColorMode) -> Lines {
        Lines::Prompt(
            body(n)
                .iter()
                .flat_map(|line| {
                    PromptRow::wrap(line, 40, color, false, super::super::ansi::Join::Newline)
                })
                .collect(),
        )
    }

    fn text(rows: &[Row]) -> Vec<String> {
        rows.iter().map(|r| plain(r)).collect()
    }

    /// The collapse affordance used to split the quoted paragraph in
    /// half and append key hints even after focus returned to the draft.
    #[test]
    fn prompt_window_keeps_the_quote_together_and_ends_with_less() {
        let mut w = Window::new(prompt(3, ColorMode::Never), 2);
        for focused in [true, false] {
            let rows = text(&w.rows(80, focused));
            assert!(rows[0].starts_with("  line 1"));
            assert!(rows[1].starts_with("  line 2"));
            assert_eq!(rows[2], "▾ less...");
        }
        assert!(w.key(Key::End));
        let rows = text(&w.rows(80, true));
        assert!(rows[1].starts_with("  line 3"));
        assert_eq!(rows[2], "▾ less...");
    }

    /// #3794. The open quote uses the same controls as its preview.
    #[test]
    fn mono_quotes_use_ascii_for_the_scrollbar_and_the_fold_control() {
        let mut window = Window::new(prompt(5, ColorMode::Mono), 2);
        for key in [Key::Home, Key::End] {
            window.key(key);
            let rows = window.rows(50, true);
            assert!(rows.iter().all(|r| r.is_ascii() && !r.contains(&0x1b)));
            assert!(rows[..2].iter().any(|r| r.ends_with(b"#")));
            assert!(rows[..2].iter().any(|r| r.ends_with(b"|")));
            assert_eq!(rows[2], b"v less...");
        }
    }

    #[test]
    fn an_excerpt_is_its_marker_with_the_head_and_tail_rows_around_it() {
        let transcript = rows(&[
            "⚙  run_command: seq 1 300",
            "\x1b[38;5;244m▒ 1\x1b[0m",
            "\x1b[38;5;244m▲ 298 lines hidden  [F4 unfolds · /spill open [uspoy6dm]]\x1b[0m",
            "▓ 300",
            "…",
            "⚙  list_dir: /etc",
            "▒ a",
            "▒ b",
            "▲ 70 lines hidden  [/spill open [uljhqv2y]]",
            "▒ y",
            "▓ z",
            "…",
        ]);
        assert_eq!(
            excerpts(transcript.iter().map(Vec::as_slice)),
            [
                Excerpt {
                    start: 1,
                    len: 3,
                    handle: "uspoy6dm".into()
                },
                Excerpt {
                    start: 6,
                    len: 5,
                    handle: "uljhqv2y".into()
                },
            ]
        );
    }

    #[test]
    fn wrapped_spill_markers_keep_their_handle_and_cover_every_row() {
        // ToolDisplay preserves spaces when wrapping, and replaces the
        // two-cell gutter with spaces on each continuation.
        for width in [16, 24, 40, 52, 80] {
            let mut transcript = vec![b"tool".to_vec(), "▒ start".as_bytes().to_vec()];
            let hint = "40 lines hidden  [F4 unfolds · /spill open [uspoy6dm]]";
            for (i, part) in newt_core::tty::wrap_line(hint, width - 2)
                .into_iter()
                .enumerate()
            {
                let gutter = if i == 0 { "▲ " } else { "  " };
                transcript.push(format!("\x1b[90m{gutter}{part}\x1b[0m").into_bytes());
            }
            transcript.push("▓ end".as_bytes().to_vec());
            transcript.push(b"  unrelated".to_vec());
            assert_eq!(
                excerpts(transcript.iter().map(Vec::as_slice)),
                [Excerpt {
                    start: 1,
                    len: transcript.len() - 2,
                    handle: "uspoy6dm".into(),
                }],
                "width {width}"
            );
        }
    }

    #[test]
    fn rows_that_only_look_like_a_marker_are_not_excerpts() {
        let transcript = rows(&[
            "▲ 3 lines hidden  [/spill N raises this view]",
            "  /spill open [abc]",
            "▲ 3 lines hidden  [F4 unfolds · ",
            "/spill open [abc]]",
            "▲ 3 lines hidden  [/spill open []]",
            "  ▲ 9 lines hidden  [/spill open [abc]]",
            "▒ loose head",
            "▓ loose tail",
        ]);
        assert_eq!(excerpts(transcript.iter().map(Vec::as_slice)), []);
    }

    #[test]
    fn a_window_shows_a_bounded_slice_with_a_thumb_and_scrolls() {
        let mut window = Window::new(Lines::Spill(body(100)), 6);
        assert_eq!(window.height(), 7);
        let drawn = text(&window.rows(40, false));
        assert_eq!(drawn[0], "▾ lines 1-6 of 100 · F4 focuses");
        assert_eq!(drawn[1], format!("{:<38}█", "  line 1"));
        assert_eq!(drawn[6], format!("{:<38}░", "  line 6"));
        assert!(
            drawn.iter().all(|row| visible_width(row.as_bytes()) < 40),
            "the last column stays free: {drawn:?}"
        );

        assert!(window.key(Key::Down));
        assert!(text(&window.rows(40, false))[1].starts_with("  line 2 "));
        assert!(window.key(Key::End));
        assert!(!window.key(Key::End), "already at the end");
        let drawn = text(&window.rows(40, true));
        assert!(drawn[0].starts_with("▾ lines 95-100 of 100 · ↑↓"));
        assert_eq!(drawn[6], format!("{:<38}█", "  line 100"));
        assert!(window.scroll(-3));
        assert!(text(&window.rows(40, true))[1].starts_with("  line 92 "));
    }

    #[test]
    fn a_body_that_fits_has_no_scrollbar_and_control_bytes_never_reach_the_row() {
        let lines: Arc<[String]> =
            ["plain".to_string(), "bell\u{7}here\u{1b}[2J".to_string()].into();
        let window = Window::new(Lines::Spill(lines), 6);
        assert_eq!(window.height(), 3);
        let drawn = window.rows(40, false);
        assert_eq!(text(&drawn)[1].trim_end(), "  plain");
        assert!(!drawn[2].contains(&0x1b) && !drawn[2].contains(&7));
        let focused = window.rows(40, true);
        assert!(
            focused[0].starts_with(b"\x1b[7m"),
            "focus reverses the header"
        );
    }

    #[test]
    fn a_long_line_is_clipped_to_one_row() {
        let lines: Arc<[String]> = ["x".repeat(500)].into();
        let drawn = Window::new(Lines::Spill(lines), 6).rows(20, false);
        assert!(drawn.iter().all(|row| visible_width(row) < 20));
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 10:47 EST | Date: 2026-12-25
