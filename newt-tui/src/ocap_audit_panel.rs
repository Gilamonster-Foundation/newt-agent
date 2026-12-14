//! `/ocap audit` panel: draws the approvals and returns the row the operator
//! picked. No I/O; chat confirms, removes and redraws (same split as `/mcp`).

use crate::config_panel::{hint_line, render_panel, RowView};
use crate::list_cursor::ListCursor;
use crate::ocap_audit::AuditRow;
use crate::panel::{Flow, Key, Screen};

const VISIBLE: usize = 12;

pub(crate) struct OcapAuditPanel {
    rows: Vec<AuditRow>,
    cursor: ListCursor,
    picked: Option<usize>,
    /// Status lines above the rows (last result, problems, saved grants).
    lines: Vec<String>,
    holders: Option<String>,
}

impl OcapAuditPanel {
    pub(crate) fn new(rows: Vec<AuditRow>, lines: Vec<String>, holders: Option<String>) -> Self {
        let mut panel = Self {
            rows: Vec::new(),
            cursor: ListCursor::new(0, VISIBLE, 0),
            picked: None,
            lines: Vec::new(),
            holders,
        };
        panel.refresh(rows, lines);
        panel
    }

    pub(crate) fn refresh(&mut self, rows: Vec<AuditRow>, lines: Vec<String>) {
        self.lines = lines;
        self.cursor = ListCursor::new(rows.len(), VISIBLE, self.cursor.at());
        self.rows = rows;
        self.picked = None;
    }

    /// The row Enter chose, consumed exactly once.
    pub(crate) fn take_pick(&mut self) -> Option<AuditRow> {
        self.picked.take().and_then(|at| self.rows.get(at).cloned())
    }

    fn views(&self) -> Vec<RowView> {
        let status = self.lines.iter().map(|line| RowView {
            label: "",
            value: line.clone(),
            provenance: String::new(),
            selected: false,
            editable: false,
        });
        let empty = self.rows.is_empty().then(|| RowView {
            label: "",
            value: "No session allows and no approve.toml entries".into(),
            provenance: String::new(),
            selected: false,
            editable: false,
        });
        status
            .chain(empty)
            .chain(self.rows.iter().enumerate().map(|(at, row)| RowView {
                label: "",
                value: row.label(),
                provenance: row.note(self.holders.as_deref()),
                selected: self.cursor.at() == at,
                editable: false,
            }))
            .collect()
    }
}

impl Screen for OcapAuditPanel {
    fn draw(&self, frame: &mut ratatui::Frame) {
        render_panel(
            frame,
            "ocap audit",
            &self.views(),
            hint_line("↑↓ select · Enter remove (asks first) · Esc back"),
            0,
            38,
        );
    }

    fn key(&mut self, key: Key) -> Flow {
        match key {
            Key::Esc | Key::Ctrl('c') | Key::Ctrl('d') => {
                self.picked = None;
                return Flow::Close(false);
            }
            Key::Up | Key::Char('k') => self.cursor.step(-1),
            Key::Down | Key::Char('j') => self.cursor.step(1),
            Key::Char('g') => self.cursor.home(),
            Key::Char('G') => self.cursor.end(),
            Key::Enter if !self.rows.is_empty() => {
                self.picked = Some(self.cursor.at());
                return Flow::Close(true);
            }
            _ => {}
        }
        Flow::Stay
    }
}

pub(crate) fn run(
    panel: &mut OcapAuditPanel,
    window: Option<crate::session_worker::PanelWindow>,
) -> std::io::Result<Option<AuditRow>> {
    panel.picked = None;
    crate::panel::drive(panel, crate::permissions_panel::height(), window.as_ref())?;
    Ok(panel.take_pick())
}

#[cfg(test)]
mod tests {
    use super::*;
    use newt_policy::DenialKind;

    fn row(target: &str) -> AuditRow {
        AuditRow::Session {
            kind: DenialKind::Exec,
            target: target.into(),
        }
    }

    #[test]
    fn enter_returns_the_selected_row_once_and_esc_returns_nothing() {
        let mut panel = OcapAuditPanel::new(vec![row("a"), row("b")], Vec::new(), None);
        panel.key(Key::Down);
        assert_eq!(panel.key(Key::Enter), Flow::Close(true));
        assert_eq!(panel.take_pick(), Some(row("b")));
        assert_eq!(panel.take_pick(), None);
        panel.key(Key::Enter);
        assert_eq!(panel.key(Key::Esc), Flow::Close(false));
        assert_eq!(panel.take_pick(), None);
    }

    #[test]
    fn an_empty_panel_has_nothing_to_pick() {
        let mut panel = OcapAuditPanel::new(Vec::new(), Vec::new(), None);
        assert_eq!(panel.key(Key::Enter), Flow::Stay);
        assert_eq!(panel.take_pick(), None);
    }

    /// One screen as plain text: status lines above the rows, each row with
    /// its note (review r1 P3-2, P3-6).
    #[test]
    fn draw_shows_the_status_lines_and_each_rows_note() {
        let mut panel = OcapAuditPanel::new(
            vec![row("jq")],
            vec!["Removed session allow: x. The next request prompts.".into()],
            Some("a running /flock member keeps the authority".into()),
        );
        panel.key(Key::Down);
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(140, 14)).unwrap();
        terminal.draw(|frame| panel.draw(frame)).unwrap();
        let screen: String = terminal
            .backend()
            .buffer()
            .content()
            .chunks(140)
            .map(|line| {
                line.iter()
                    .map(|c| c.symbol())
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect::<Vec<_>>()
            .join("\n");
        eprintln!("{screen}");
        assert!(screen.contains("Removed session allow"), "{screen}");
        assert!(
            screen.contains("session  exec     jq") && screen.contains("/flock member"),
            "{screen}"
        );
    }
}
