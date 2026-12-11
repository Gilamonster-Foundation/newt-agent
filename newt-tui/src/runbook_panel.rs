//! The RichTUI grid for `/devops runbook setup` (#3547): one row per tool with
//! its level, changed in place. Drawing and navigation perform no I/O; a test
//! call is an intent the session carries out, as in the MCP panel.

use crate::config_panel::{hint_line, render_panel, status_line, RowView};
use crate::list_cursor::ListCursor;
use crate::panel::{Flow, Key, Screen};
use newt_core::config::sends_outward;
use newt_core::runbook_setup::{cycle, level_word, looks_like_it_writes, Candidate};

const ROWS: usize = 16;

pub(crate) struct RunbookPanel {
    pub(crate) list: Vec<Candidate>,
    cursor: ListCursor,
    test: Option<usize>,
    pub(crate) saved: bool,
    pub(crate) note: String,
}

impl RunbookPanel {
    pub(crate) fn new(list: Vec<Candidate>) -> Self {
        Self {
            cursor: ListCursor::new(list.len(), ROWS, 0),
            list,
            test: None,
            saved: false,
            note: String::new(),
        }
    }

    /// The tool the operator asked to test, if any (one-shot).
    pub(crate) fn take_test(&mut self) -> Option<usize> {
        self.test.take()
    }

    fn rows(&self) -> Vec<RowView> {
        let top = self.cursor.top();
        self.list
            .iter()
            .enumerate()
            .skip(top)
            .take(ROWS)
            .map(|(i, c)| RowView {
                label: "",
                value: format!(
                    "{:<5} {}{}{}",
                    level_word(c.level),
                    c.name,
                    if looks_like_it_writes(&c.name) {
                        "  (looks like it writes)"
                    } else {
                        ""
                    },
                    if c.level == c.suggested {
                        ""
                    } else {
                        "  (changed)"
                    }
                ),
                provenance: String::new(),
                selected: i == self.cursor.at(),
                editable: false,
            })
            .collect()
    }
}

impl Screen for RunbookPanel {
    fn draw(&self, frame: &mut ratatui::Frame) {
        let bottom = if self.note.is_empty() {
            hint_line("↑↓ move · ←→ level · r read · t test · Enter save · Esc cancel")
        } else {
            status_line(&self.note)
        };
        render_panel(frame, "Runbook tools", &self.rows(), bottom, 0, 0);
    }

    fn key(&mut self, key: Key) -> Flow {
        self.note.clear();
        let at = self.cursor.at();
        match key {
            Key::Esc | Key::Ctrl('c') => return Flow::Close(false),
            Key::Enter => {
                self.saved = true;
                return Flow::Close(true);
            }
            Key::Up | Key::Char('k') => self.cursor.step(-1),
            Key::Down | Key::Char('j') => self.cursor.step(1),
            Key::Right | Key::Char('l') => {
                if let Some(item) = self.list.get_mut(at) {
                    cycle(item, true);
                }
            }
            Key::Left | Key::Char('h') => {
                if let Some(item) = self.list.get_mut(at) {
                    cycle(item, false);
                }
            }
            Key::Char('r') if at < self.list.len() => {
                let name = self.list[at].name.clone();
                if sends_outward(&name) {
                    self.note = format!("{name} sends outward, so it stays at ask first");
                } else {
                    self.list[at].level = Some(newt_core::ToolLevel::Read);
                    self.note = format!("{name} is now read");
                }
            }
            Key::Char('t') if at < self.list.len() => {
                self.test = Some(at);
                return Flow::Close(true);
            }
            _ => {}
        }
        Flow::Stay
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use newt_core::ToolLevel;

    fn panel() -> RunbookPanel {
        let item = |name: &str, level| Candidate {
            name: name.into(),
            suggested: level,
            level,
        };
        RunbookPanel::new(vec![
            item("docs__search", Some(ToolLevel::Read)),
            item("slack__send_message", Some(ToolLevel::Ask)),
            item("db__drop_table", None),
        ])
    }

    #[test]
    fn arrows_change_the_selected_tools_level_and_enter_saves() {
        let mut p = panel();
        assert_eq!(p.key(Key::Right), Flow::Stay);
        assert_eq!(p.list[0].level, Some(ToolLevel::Ask));
        p.key(Key::Down);
        p.key(Key::Down);
        p.key(Key::Right);
        // #3642: a tool that looks like it writes skips read when cycling.
        assert_eq!(p.list[2].level, Some(ToolLevel::Ask));
        assert_eq!(p.key(Key::Enter), Flow::Close(true));
        assert!(p.saved);
    }

    #[test]
    fn no_key_puts_a_sending_tool_above_ask() {
        let mut p = panel();
        p.key(Key::Down);
        for key in [
            Key::Right,
            Key::Right,
            Key::Right,
            Key::Left,
            Key::Left,
            Key::Left,
        ] {
            p.key(key);
            assert_ne!(p.list[1].level, Some(ToolLevel::Read));
        }
    }

    #[test]
    fn esc_cancels_without_saving_and_t_asks_for_a_test() {
        let mut p = panel();
        p.key(Key::Right);
        assert_eq!(p.key(Key::Esc), Flow::Close(false));
        assert!(!p.saved);
        let mut p = panel();
        p.key(Key::Down);
        assert_eq!(p.key(Key::Char('t')), Flow::Close(true));
        assert_eq!(p.take_test(), Some(1));
        assert_eq!(p.take_test(), None);
        assert!(!p.saved);
    }

    #[test]
    fn rows_name_each_tool_and_mark_changes() {
        let mut p = panel();
        p.key(Key::Right);
        let rows = p.rows();
        assert_eq!(rows.len(), 3);
        assert!(rows[0].selected && rows[0].value.contains("(changed)"));
        assert!(!rows[1].selected && !rows[1].value.contains("(changed)"));
    }

    /// #3642: `r` reaches read for a write-looking tool, never for a sending one.
    #[test]
    fn r_sets_a_write_like_tool_to_read_but_never_a_sending_one() {
        let mut p = panel();
        p.key(Key::Down);
        p.key(Key::Down);
        p.key(Key::Char('r'));
        assert_eq!(p.list[2].level, Some(ToolLevel::Read));
        let rows = p.rows();
        assert!(rows[2].value.contains("(looks like it writes)"));
        let mut p = panel();
        p.key(Key::Down);
        p.key(Key::Char('r'));
        assert_eq!(p.list[1].level, Some(ToolLevel::Ask));
        assert!(p.note.contains("stays at ask"), "{}", p.note);
    }
}
