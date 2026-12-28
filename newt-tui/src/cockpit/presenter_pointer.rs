//! The pointer over the cockpit's transcript (#3474).
//!
//! While the cockpit holds the mouse (`[tui] mouse_viewport`), the terminal
//! cannot select text, so the cockpit does: a drag highlights the rows it
//! crosses and the release copies their plain text. As the pointer moves,
//! what a click would act on is highlighted, so the operator can see it
//! before clicking. A press and release with no drag between them is still
//! the click that folds or unfolds the frame under it.
//!
//! Highlights are painted over rows the presenter still owns (on the screen,
//! above the block). They are never part of `tail`. Anything that changes the
//! screen first calls [`Screen::moved_cursor`], which puts the highlighted rows
//! back, so the terminal's scrollback never receives a highlighted row.

use super::*;
use crate::cockpit::ansi::{plain_cells, Join};

/// Background of what a click would act on: a dim grey under the text, so
/// the text stays readable and the highlight is not mistaken for a selection.
const HOVER: &[u8] = b"\x1b[48;5;237m";
/// A selection is reverse video, as a terminal's own selection usually is.
const SELECTED: &[u8] = b"\x1b[7m";
const UNSELECTED: &[u8] = b"\x1b[27m";

/// A screen cell, ordered top to bottom, then left to right.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Cell {
    row: u16,
    col: u16,
}

/// The pointer's state over the transcript.
#[derive(Default)]
pub(super) struct Pointer {
    /// Screen rows painted with a highlight, to put back.
    painted: Vec<u16>,
    /// The rows highlighted because a click there would act on them.
    hover: Vec<u16>,
    /// Where the left button went down, while it is down.
    press: Option<Cell>,
    /// Where a drag from `press` has reached.
    head: Option<Cell>,
}

/// What a release of the left button asks the presenter to do.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Release {
    /// Keep the pressed cell so a release can place the draft caret.
    Click(u16, u16),
    /// A drag selected this text.
    Copy(String),
    Nothing,
}

/// A transcript row on the screen: its screen row, its bytes, and whether it
/// continues the row above (one transcript row wrapped onto several).
struct OnScreen {
    y: u16,
    bytes: Row,
    join: Join,
    /// Logical text in a submitted prompt or an accordion detail.
    authored: Option<std::ops::Range<usize>>,
}

impl OnScreen {
    /// Selection endpoints are inclusive cells. Match the editor at both
    /// edges of a wide glyph and keep combining marks with their base.
    fn selection(&self, from: Cell, to: Cell) -> (String, std::ops::Range<usize>) {
        use crate::rich_input::geometry::cell_offset;
        let text: String = plain_cells(&self.bytes)
            .into_iter()
            .map(|(ch, _)| ch)
            .collect();
        let mut start = if self.y == from.row {
            usize::from(from.col)
        } else {
            0
        };
        let mut end = if self.y == to.row {
            usize::from(to.col) + 1
        } else {
            usize::MAX
        };
        if let Some(cells) = &self.authored {
            start = start.max(cells.start);
            end = end.min(cells.end);
        }
        let bytes = cell_offset(&text, start, false)..cell_offset(&text, end.max(start), true);
        (text, bytes)
    }
}

impl<W: Write> Screen<W> {
    /// Every transcript row wholly on the screen, one per screen row.
    fn transcript_rows(&self) -> Vec<OnScreen> {
        if self.inspection.is_some() {
            return self
                .scrollback
                .page
                .iter()
                .map(|(y, bytes, continues, _, authored)| OnScreen {
                    y: *y,
                    bytes: bytes.clone(),
                    join: *continues,
                    authored: authored.clone(),
                })
                .collect();
        }
        let (first, ys) = self.on_screen();
        let cols = usize::from(self.cols);
        let mut out = Vec::new();
        for (i, (row, y)) in self.tail.range(first..).zip(ys).enumerate() {
            let prompt = self.prompt_at(self.tail_base + (first + i) as u64);
            let mut offset = 0;
            for (n, bytes) in wrap_row(row, cols).into_iter().enumerate() {
                let width = crate::cockpit::ansi::visible_width(&bytes);
                let authored = prompt.map(|row| {
                    let range = row.cells();
                    range.start.saturating_sub(offset)..range.end.saturating_sub(offset).min(width)
                });
                out.push(OnScreen {
                    y: y + n as u16,
                    bytes,
                    join: if n > 0 {
                        Join::Adjacent
                    } else {
                        prompt.map_or(Join::Newline, |row| row.join)
                    },
                    authored,
                });
                offset += width;
            }
        }
        out
    }

    fn paint(&mut self, rows: &[(u16, Row)]) -> io::Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        let mut buf = Vec::new();
        for (y, bytes) in rows {
            queue!(buf, MoveTo(0, *y), Clear(ClearType::CurrentLine))?;
            buf.extend_from_slice(bytes);
            buf.extend_from_slice(b"\x1b[0m");
        }
        self.tty.write_all(&buf)?;
        self.tty.flush()
    }

    /// Put every highlighted row back as it was committed, and forget the
    /// hover. A drag in progress keeps its press, so the next move repaints
    /// it. Called from [`Screen::moved_cursor`], before anything changes the
    /// screen, while the rows are still where they were painted.
    pub(super) fn unpaint_pointer(&mut self) -> io::Result<()> {
        let painted = std::mem::take(&mut self.pointer.painted);
        self.pointer.hover.clear();
        let rows: Vec<(u16, Row)> = self
            .transcript_rows()
            .into_iter()
            .filter(|row| painted.contains(&row.y))
            .map(|row| (row.y, row.bytes))
            .collect();
        self.paint(&rows)
    }

    /// Forget the pointer without painting: the terminal has already reflowed
    /// every row (a resize), so nothing is where it was painted.
    pub(super) fn forget_pointer(&mut self) {
        self.pointer = Pointer::default();
    }

    /// Paint `rows` with a highlight and remember them, after the screen has
    /// been told the cursor moved.
    fn highlight(&mut self, rows: Vec<(u16, Row)>) -> io::Result<()> {
        self.moved_cursor()?;
        self.pointer.painted = rows.iter().map(|(y, _)| *y).collect();
        self.paint(&rows)
    }

    /// The pointer moved to screen row `y` with no button down: highlight
    /// what a click there would act on. `true` when anything was painted, so
    /// a move that changes nothing costs no redraw.
    pub(super) fn pointer_moved(&mut self, y: u16) -> io::Result<bool> {
        let target = self.click_target(y);
        if target == self.pointer.hover {
            return Ok(false);
        }
        let cols = usize::from(self.cols) - usize::from(self.scrollback.active);
        let rows: Vec<(u16, Row)> = self
            .transcript_rows()
            .into_iter()
            .filter(|row| target.contains(&row.y))
            .map(|row| (row.y, hovered(&row.bytes, cols)))
            .collect();
        self.highlight(rows)?;
        self.pointer.hover = target;
        Ok(true)
    }

    /// The left button went down at (`col`, `row`).
    pub(super) fn pointer_down(&mut self, col: u16, row: u16) -> io::Result<()> {
        self.moved_cursor()?;
        self.pointer.press = Some(Cell { row, col });
        self.pointer.head = None;
        Ok(())
    }

    /// A drag reached (`col`, `row`): highlight the selection from the press.
    pub(super) fn pointer_drag(&mut self, col: u16, row: u16) -> io::Result<()> {
        let Some(press) = self.pointer.press else {
            return Ok(());
        };
        let head = Cell { row, col };
        self.pointer.head = Some(head);
        let (from, to) = (press.min(head), press.max(head));
        let rows: Vec<(u16, Row)> = self
            .transcript_rows()
            .into_iter()
            .filter(|line| (from.row..=to.row).contains(&line.y))
            .map(|line| {
                let (text, range) = line.selection(from, to);
                let bytes = if line.authored.is_some() {
                    // Preserve the background and chevron outside the drag.
                    // Fill through soft wraps and blank rows, leaving the rail alone.
                    let start = newt_core::tty::str_width(&text[..range.start]);
                    let mut mark = text[range].to_owned();
                    if line.y < to.row {
                        let right = usize::from(self.cols)
                            .saturating_sub(if self.open.is_empty() { 1 } else { 2 });
                        let pad = right.saturating_sub(start + newt_core::tty::str_width(&mark));
                        mark.extend(std::iter::repeat_n(' ', pad));
                    }
                    let mut row = line.bytes;
                    if !mark.is_empty() {
                        row.extend_from_slice(
                            format!("\x1b[{}G\x1b[7m{mark}", start + 1).as_bytes(),
                        );
                    }
                    row
                } else {
                    selected(&text, range)
                };
                (line.y, bytes)
            })
            .collect();
        self.highlight(rows)
    }

    /// The left button came up: a click, or the end of a selection.
    pub(super) fn pointer_up(&mut self) -> io::Result<Release> {
        let (press, head) = (self.pointer.press.take(), self.pointer.head.take());
        let Some(press) = press else {
            return Ok(Release::Nothing);
        };
        let Some(head) = head.filter(|head| *head != press) else {
            return Ok(Release::Click(press.col, press.row));
        };
        let (from, to) = (press.min(head), press.max(head));
        let mut text = String::new();
        let mut authored = false;
        for line in self.transcript_rows() {
            if !(from.row..=to.row).contains(&line.y) {
                continue;
            }
            if line.y > from.row && (!text.is_empty() || authored) {
                match line.join {
                    Join::Newline => {
                        if !authored {
                            text.truncate(text.trim_end_matches(' ').len());
                        }
                        text.push('\n');
                    }
                    Join::Space => text.push(' '),
                    Join::Adjacent => {}
                }
            }
            authored = line.authored.is_some();
            let (row, range) = line.selection(from, to);
            text.push_str(&row[range]);
        }
        if !authored {
            text.truncate(text.trim_end_matches(' ').len());
        }
        self.moved_cursor()?;
        Ok(if text.is_empty() {
            Release::Nothing
        } else {
            Release::Copy(text)
        })
    }
}

/// A row as it shows under the pointer: its text on the hover background,
/// to the edge of the screen.
fn hovered(row: &[u8], cols: usize) -> Row {
    let cells = plain_cells(row);
    let width: usize = cells.iter().map(|(_, width)| width).sum();
    let mut out = HOVER.to_vec();
    out.extend(cells.iter().map(|(ch, _)| ch).collect::<String>().bytes());
    out.extend(std::iter::repeat_n(b' ', cols.saturating_sub(width)));
    out
}

/// A plain transcript row with the selected bytes in reverse video.
fn selected(text: &str, range: std::ops::Range<usize>) -> Row {
    let mut out = text.as_bytes()[..range.start].to_vec();
    if !range.is_empty() {
        out.extend_from_slice(SELECTED);
        out.extend_from_slice(&text.as_bytes()[range.clone()]);
        out.extend_from_slice(UNSELECTED);
    }
    out.extend_from_slice(&text.as_bytes()[range.end..]);
    out
}

/// The bytes that put `text` on the clipboard through the terminal (OSC 52).
pub(super) fn osc52(text: &str) -> Vec<u8> {
    use base64::Engine;
    let encoded = base64::engine::general_purpose::STANDARD.encode(text);
    format!("\x1b]52;c;{encoded}\x07").into_bytes()
}

/// How a selection reaches the clipboard.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Clipboard {
    /// `pbcopy`: a local macOS session, where a multiplexer between newt and
    /// the terminal may not pass OSC 52 on.
    Pbcopy,
    /// OSC 52, written to the terminal: everywhere else, and over SSH, where
    /// only the terminal can reach the operator's clipboard.
    Osc52,
}

pub(super) fn clipboard(macos: bool, ssh: bool) -> Clipboard {
    if macos && !ssh {
        Clipboard::Pbcopy
    } else {
        Clipboard::Osc52
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{screen_with_block, Boundaries};
    use super::*;

    const COLS: u16 = 20;
    const ROWS: u16 = 8;

    /// A 20x8 screen with a two-row block and `rows` committed above it.
    fn screen_with(rows: &[&str]) -> (Screen<Boundaries>, Boundaries) {
        let (mut screen, log) = screen_with_block(COLS, ROWS, 0, 2, &[], (0, 0));
        screen
            .insert_rows(rows.iter().map(|row| row.as_bytes().to_vec()).collect())
            .unwrap();
        (screen, log)
    }

    /// The screen row `text` sits on.
    fn row_of(screen: &Screen<Boundaries>, text: &str) -> u16 {
        screen
            .transcript_rows()
            .into_iter()
            .find(|row| row.bytes == text.as_bytes())
            .map(|row| row.y)
            .unwrap()
    }

    #[serial_test::serial(tty_arbiter)]
    #[test]
    fn a_drag_selects_across_rows_and_the_release_copies_the_text() {
        let (mut screen, log) = screen_with(&["alpha beta", "gamma delta"]);
        let y = row_of(&screen, "alpha beta");
        screen.pointer_down(6, y).unwrap();
        screen.pointer_drag(4, y + 1).unwrap();
        assert!(
            log.text().contains("alpha \u{1b}[7mbeta"),
            "{:?}",
            log.text()
        );
        let before = log.text().len();
        assert_eq!(
            screen.pointer_up().unwrap(),
            Release::Copy("beta\ngamma".into())
        );
        let after = &log.text()[before..];
        assert!(
            after.contains("alpha beta")
                && after.contains("gamma delta")
                && !after.contains("\u{1b}[7m"),
            "the selection is put back as committed: {after:?}"
        );
        assert!(screen.pointer.painted.is_empty());
    }

    /// An excerpt the fold model recognises, on a 40-column screen.
    const EXCERPT: [&str; 4] = [
        "▒ 1",
        "▲ 98 lines hidden  [/spill open [abc]]",
        "▓ 100",
        "…",
    ];

    #[serial_test::serial(tty_arbiter)]
    #[test]
    fn the_pointer_over_an_excerpt_highlights_it_once_and_leaving_puts_it_back() {
        let (mut screen, log) = screen_with_block(40, 12, 0, 2, &[], (0, 0));
        let mut rows = vec!["before"];
        rows.extend(EXCERPT);
        rows.push("after");
        screen
            .insert_rows(rows.iter().map(|row| row.as_bytes().to_vec()).collect())
            .unwrap();
        let marker = screen
            .transcript_rows()
            .into_iter()
            .find(|row| row.bytes.starts_with("▲".as_bytes()))
            .unwrap()
            .y;
        let excerpt = screen.click_target(marker);
        assert_eq!(excerpt.len(), 3, "▒ ▲ ▓ are the excerpt: {excerpt:?}");
        assert!(
            screen.pointer_moved(marker).unwrap(),
            "the excerpt highlights"
        );
        assert_eq!(screen.pointer.painted, excerpt, "every row of it");
        assert!(log.text().contains("\u{1b}[48;5;237m▲ 98 lines hidden"));
        let before = log.text().len();
        assert!(
            !screen.pointer_moved(marker + 1).unwrap(),
            "same excerpt: nothing to paint"
        );
        assert_eq!(log.text().len(), before);
        // A draw that leaves the rows where they are keeps the highlight.
        let status = screen.status_rows;
        screen.relayout(screen.block_h - status, status).unwrap();
        assert_eq!(screen.pointer.painted, excerpt);
        let outside = marker + 2;
        assert!(
            screen.pointer_moved(outside).unwrap(),
            "leaving puts it back"
        );
        assert!(screen.pointer.painted.is_empty());
        assert!(log.text()[before..].contains("\u{1b}[2K▲ 98 lines hidden"));
    }

    #[serial_test::serial(tty_arbiter)]
    #[test]
    fn a_wrapped_row_copies_as_one_line() {
        let (mut screen, _) = screen_with(&["0123456789abcdefghijKLMNO", "next"]);
        let y = row_of(&screen, "0123456789abcdefghij");
        screen.pointer_down(15, y).unwrap();
        screen.pointer_drag(2, y + 1).unwrap();
        assert_eq!(
            screen.pointer_up().unwrap(),
            Release::Copy("fghijKLM".into())
        );
    }

    /// Discarding the column turned every click on a prompt into a
    /// request to fold the entire row.
    #[serial_test::serial(tty_arbiter)]
    #[test]
    fn a_press_and_release_without_a_drag_keeps_both_coordinates() {
        let (mut screen, _) = screen_with(&["alpha"]);
        let y = row_of(&screen, "alpha");
        screen.pointer_down(2, y).unwrap();
        assert_eq!(screen.pointer_up().unwrap(), Release::Click(2, y));
        assert_eq!(screen.pointer_up().unwrap(), Release::Nothing);
    }

    #[serial_test::serial(tty_arbiter)]
    #[test]
    fn new_output_puts_a_highlighted_row_back_before_it_scrolls() {
        let (mut screen, log) = screen_with(&["alpha beta"]);
        let y = row_of(&screen, "alpha beta");
        screen.pointer_down(0, y).unwrap();
        screen.pointer_drag(4, y).unwrap();
        let before = log.text().len();
        screen.insert_rows(vec![b"more".to_vec()]).unwrap();
        let after = &log.text()[before..];
        let restored = after.find("alpha beta").expect("the row is put back");
        let scrolled = after.find("more").unwrap();
        assert!(
            restored < scrolled,
            "put back before the new row: {after:?}"
        );
        assert!(screen.pointer.painted.is_empty());
    }

    #[test]
    fn hover_paints_the_text_on_a_background_to_the_edge() {
        assert_eq!(
            hovered(b"\x1b[1mab\x1b[0m", 4),
            b"\x1b[48;5;237mab  ".to_vec()
        );
    }

    #[test]
    fn a_selection_is_reverse_video_over_its_columns_only() {
        assert_eq!(
            selected("a你bc", 1..5),
            "a\u{1b}[7m你b\u{1b}[27mc".as_bytes().to_vec()
        );
    }

    #[test]
    fn the_clipboard_is_pbcopy_on_a_local_mac_and_osc52_otherwise() {
        assert_eq!(clipboard(true, false), Clipboard::Pbcopy);
        assert_eq!(clipboard(true, true), Clipboard::Osc52);
        assert_eq!(clipboard(false, false), Clipboard::Osc52);
        assert_eq!(osc52("hi"), b"\x1b]52;c;aGk=\x07".to_vec());
    }
}
