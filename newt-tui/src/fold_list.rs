//! #3016: the F4 fold list — the host half of `newtui`'s `fold_list`.
//!
//! The component owns the state: which item is selected, which are unfolded,
//! and where each unfolded window and the list itself are scrolled. An
//! unfolded item opens a window of bounded height, so one long body never
//! pushes the rest of the list off the screen.
//!
//! This module owns what the component does not: titles, bodies, and wrapping
//! at a width. No terminal and no ratatui types here, so every rule is
//! unit-tested. An item is addressed by an opaque `key`; this module does not
//! know how a handle is spelled. Bodies live here, never in the model's
//! SpillStore, and nothing is persisted (#3016 decisions 2 and 3).

use std::ops::Range;

use newt_core::tty::wrap_line;
pub(crate) use newtui::components::fold_list::BarCell;
use newtui::components::fold_list::{FoldLimits, FoldList as Folds, FoldRow, FoldState};
use newtui::{Component as _, Key};

/// Body lines a collapsed item previews before the "more lines" hint.
const PREVIEW_LINES: usize = 3;

struct FoldItem {
    key: String,
    title: String,
    body: Vec<String>,
    /// `body` wrapped at the current width: the rows the component counts.
    wrapped: Vec<String>,
}

/// One drawn row: its text, whether it is the selected item's header, and the
/// cell of its window's scrollbar that belongs beside it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Row {
    pub text: String,
    pub selected: bool,
    pub bar: BarCell,
}

pub(crate) struct FoldList {
    items: Vec<FoldItem>,
    folds: Folds,
    /// The width `wrapped` was cut at; zero until the first render.
    width: usize,
}

impl Default for FoldList {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            folds: Folds::new([], limits(0)),
            width: 0,
        }
    }
}

/// An unfolded window takes at most half the view, so the next item's header
/// stays in sight.
fn limits(height: usize) -> FoldLimits {
    FoldLimits {
        height,
        window: (height / 2).max(PREVIEW_LINES + 1),
        preview: PREVIEW_LINES,
    }
}

impl FoldList {
    /// Add a finished item.
    pub(crate) fn push_finished(
        &mut self,
        key: impl Into<String>,
        title: impl Into<String>,
        body: impl IntoIterator<Item = String>,
    ) {
        let body: Vec<String> = body.into_iter().collect();
        self.folds.push(body.len());
        self.items.push(FoldItem {
            key: key.into(),
            title: title.into(),
            body,
            wrapped: Vec::new(),
        });
        // The next render wraps it.
        self.width = 0;
    }

    /// The selected item's key, for the caller to act on.
    pub(crate) fn selected_key(&self) -> Option<&str> {
        let item = self.items.get(self.folds.selected()?)?;
        Some(item.key.as_str())
    }

    /// Hand one key to the component: arrows and paging scroll the selected
    /// window before they leave it, Tab moves between items, Space folds.
    pub(crate) fn key(&mut self, key: Key) {
        self.folds.handle(key);
    }

    /// Where the selected window is, when it shows less than the whole body.
    pub(crate) fn position(&self) -> Option<String> {
        let item = self.folds.selected()?;
        let (window, rows) = (self.folds.window(item)?, self.folds.rows(item)?);
        (self.folds.state(item) == Some(FoldState::Expanded) && window.len() < rows)
            .then(|| format!("lines {}-{} of {rows}", window.start + 1, window.end))
    }

    /// The list's own scrollbar thumb, as rows of the last rendered height.
    pub(crate) fn scrollbar(&self) -> Option<Range<usize>> {
        self.folds.scrollbar()
    }

    /// The rows to draw in `height` rows of `width` columns.
    pub(crate) fn render(&mut self, width: usize, height: usize) -> Vec<Row> {
        let body_width = width.saturating_sub(2).max(1);
        if self.width != body_width {
            self.width = body_width;
            for (idx, item) in self.items.iter_mut().enumerate() {
                item.wrapped = item
                    .body
                    .iter()
                    .flat_map(|line| wrap_line(line, body_width))
                    .collect();
                self.folds.set_rows(idx, item.wrapped.len());
            }
        }
        self.folds.resize(limits(height));
        let row = |text, selected, bar| Row {
            text,
            selected,
            bar,
        };
        self.folds
            .layout()
            .into_iter()
            .map(|drawn| match drawn {
                FoldRow::Header {
                    item,
                    selected,
                    state,
                } => {
                    let mark = match state {
                        FoldState::Plain => ' ',
                        FoldState::Collapsed => '▸',
                        FoldState::Expanded => '▾',
                    };
                    let title = format!("{mark} {}", self.items[item].title);
                    row(
                        wrap_line(&title, width.max(1)).swap_remove(0),
                        selected,
                        BarCell::None,
                    )
                }
                FoldRow::Body { item, line, bar } => {
                    row(format!("  {}", self.items[item].wrapped[line]), false, bar)
                }
                FoldRow::Hint { hidden, .. } => row(
                    format!("  … {hidden} more lines [space to expand]"),
                    false,
                    BarCell::None,
                ),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(n: usize) -> Vec<String> {
        (0..n).map(|i| format!("line {i}")).collect()
    }

    fn texts(rows: &[Row]) -> Vec<&str> {
        rows.iter().map(|r| r.text.as_str()).collect()
    }

    fn list(bodies: &[usize]) -> FoldList {
        let mut l = FoldList::default();
        for (i, n) in bodies.iter().enumerate() {
            l.push_finished(format!("k{i}"), format!("spill {i}"), body(*n));
        }
        l
    }

    #[test]
    fn a_collapsed_item_previews_the_head_with_a_hint() {
        let rows = list(&[10]).render(40, 20);
        assert_eq!(
            texts(&rows),
            [
                "▸ spill 0",
                "  line 0",
                "  line 1",
                "  line 2",
                "  … 7 more lines [space to expand]"
            ]
        );
        assert!(rows[0].selected && !rows[1].selected);
    }

    /// The reason this view moved onto the component: unfolding a long body
    /// used to fill the screen and push every later item off it.
    #[test]
    fn an_unfolded_body_stays_inside_its_window_and_scrolls_there() {
        let mut l = list(&[100, 1]);
        l.key(Key::Char(' '));
        let rows = l.render(40, 20);
        assert_eq!(rows.len(), 1 + 10 + 2, "header, a ten-row window, item 2");
        assert_eq!(rows[0].text, "▾ spill 0");
        assert_eq!(rows[1].bar, BarCell::Thumb, "the window starts at the top");
        assert_eq!(rows[10].bar, BarCell::Track);
        assert_eq!(rows[11].text, "  spill 1", "a short body has no fold");
        assert_eq!(l.position().as_deref(), Some("lines 1-10 of 100"));

        l.key(Key::Down);
        assert_eq!(l.render(40, 20)[1].text, "  line 1");
        l.key(Key::End);
        let rows = l.render(40, 20);
        assert_eq!(rows[10].text, "  line 99");
        assert_eq!(rows[10].bar, BarCell::Thumb, "and ends at the bottom");
        assert_eq!(l.position().as_deref(), Some("lines 91-100 of 100"));

        l.key(Key::Char(' '));
        assert_eq!(l.render(40, 20).len(), 5 + 2);
        assert_eq!(l.position(), None, "a folded item has no window");
    }

    #[test]
    fn arrows_leave_a_window_only_at_its_end_and_tab_always_leaves() {
        let mut l = list(&[8, 8, 8]);
        l.render(40, 12);
        l.key(Key::Down);
        assert_eq!(l.selected_key(), Some("k1"), "a folded item has no window");
        l.key(Key::Char(' '));
        l.key(Key::Down);
        assert_eq!(l.selected_key(), Some("k1"), "the window scrolls first");
        l.key(Key::Tab);
        assert_eq!(l.selected_key(), Some("k2"));
        l.key(Key::BackTab);
        l.key(Key::BackTab);
        l.key(Key::BackTab);
        assert_eq!(l.selected_key(), Some("k0"), "selection clamps");
    }

    #[test]
    fn the_selected_header_stays_on_screen_and_the_list_has_a_scrollbar() {
        let mut l = list(&[8, 8, 8]);
        assert!(l.render(40, 6)[0].selected);
        assert_eq!(l.scrollbar().map(|thumb| thumb.start), Some(0));
        l.key(Key::Tab);
        l.key(Key::Tab);
        let rows = l.render(40, 6);
        assert!(rows.iter().any(|r| r.selected && r.text == "▸ spill 2"));
        assert_eq!(l.scrollbar().map(|thumb| thumb.end), Some(6));
        assert_eq!(list(&[1]).render(40, 6).len(), 2);
        assert_eq!(list(&[1]).scrollbar(), None, "everything fits");
    }

    #[test]
    fn long_lines_wrap_at_the_width_and_a_new_width_recounts_them() {
        let mut l = FoldList::default();
        l.push_finished("a", "A", vec!["word ".repeat(30)]);
        assert_eq!(l.render(200, 20).len(), 2, "one row when it fits");
        let narrow = l.render(12, 20);
        assert_eq!(narrow.len(), 5, "preview and hint once it wraps");
        assert!(narrow[4].text.contains("more lines"));
        l.key(Key::Char(' '));
        l.key(Key::End);
        assert!(
            !l.render(200, 20).is_empty(),
            "the offset re-clamps when the body gets shorter"
        );
    }

    /// PageDown/PageUp on the empty F4 view ("No output retained") panicked
    /// (#3023 review).
    #[test]
    fn an_empty_list_takes_every_key() {
        let mut l = FoldList::default();
        for key in [Key::PageDown, Key::PageUp, Key::End, Key::Char(' ')] {
            l.key(key);
        }
        assert!(l.render(78, 20).is_empty());
        assert_eq!((l.selected_key(), l.position()), (None, None));
    }
}
