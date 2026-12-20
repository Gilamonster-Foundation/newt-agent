//! Paint only the rows the cockpit owns. The existing editor draws itself
//! into the returned rectangle with its normal modes, selection and caret.
use super::{Phase, Session, HISTORY};
use newt_core::ColorMode;
use newtui::components::fold_list::FoldRow;
use ratatui::{
    layout::Rect,
    style::{Color, Modifier, Style},
    widgets::{Block, Paragraph},
    Frame,
};

pub(super) fn input_style(color: ColorMode) -> Style {
    match color {
        ColorMode::Light => Style::default()
            .bg(Color::Rgb(247, 245, 240))
            .fg(Color::Black),
        ColorMode::Mono | ColorMode::Never => Style::default().add_modifier(Modifier::BOLD),
        _ => Style::default().bg(Color::Rgb(42, 44, 48)).fg(Color::White),
    }
}

impl Session {
    pub(in crate::cockpit) fn paint(
        &self,
        frame: &mut Frame<'_>,
        model: &str,
        working: bool,
    ) -> Option<Rect> {
        let area = frame.area();
        if area.is_empty() {
            return None;
        }
        let banner = self.region_height("banner");
        let editor_height = self.editor_rows.min(area.height);
        let editor = Rect::new(
            area.left(),
            area.bottom() - editor_height,
            area.width,
            editor_height,
        );
        let line = |n: u16| Rect::new(area.x, area.y + n, area.width, 1).intersection(area);
        let state = match self.phase {
            Phase::Ready if working => "Working",
            Phase::Ready => "Ready",
            Phase::Starting => "Starting",
            Phase::Failed => "Failed",
            Phase::Cancelled => "Cancelled",
        };
        if banner > 0 {
            let title = if area.width < 14 {
                state.to_owned()
            } else {
                format!(" Newt  {state}  {model}")
            };
            frame.render_widget(
                Paragraph::new(title).style(Style::default().add_modifier(Modifier::BOLD)),
                line(0),
            );
        }
        if banner > 1 {
            frame.render_widget(Paragraph::new(" F6 history   Esc return"), line(1));
        }
        let list = self.ui.list(HISTORY).expect("history binding");
        for (i, row) in list
            .layout()
            .into_iter()
            .skip(self.skipped())
            .take(self.history_rows().into())
            .enumerate()
        {
            let position = banner + i as u16;
            if area.y.saturating_add(position) >= editor.y {
                break;
            }
            let (text, style) = match row {
                FoldRow::Header { item, selected, .. } => {
                    let data = &list.items()[item];
                    let mark = if data.detail.is_none() {
                        "-"
                    } else if list.reading(&data.id).is_some_and(|r| r.expanded) {
                        "v"
                    } else {
                        ">"
                    };
                    let hint = if self.inspecting() {
                        "Esc return"
                    } else {
                        "F6 inspect"
                    };
                    let text = if item == 0 {
                        format!("{mark} {}   {}   {hint}", data.summary, data.status)
                    } else {
                        format!("{mark} {}", data.summary)
                    };
                    let style = if selected && self.inspecting() {
                        Style::default().add_modifier(Modifier::REVERSED)
                    } else {
                        Style::default()
                    };
                    (text, style)
                }
                FoldRow::Body { item: 0, line, .. } => {
                    let Some((_, text)) = self.preamble.rows.get(line) else {
                        continue;
                    };
                    (format!(" | {text}"), Style::default())
                }
                #[cfg(feature = "live-spill")]
                FoldRow::Body { item, line, .. } => {
                    let Some(text) = self.actions.text(item, line) else {
                        continue;
                    };
                    (text, Style::default())
                }
                #[cfg(not(feature = "live-spill"))]
                FoldRow::Body { .. } => continue,
                FoldRow::Hint { .. } => continue,
            };
            frame.render_widget(Paragraph::new(text).style(style), line(position));
        }
        if self.phase == Phase::Ready {
            return Some(editor);
        }
        let style = input_style(self.color);
        frame.render_widget(Block::default().style(style), editor);
        let cue = match (self.phase, area.width) {
            (Phase::Starting, 0..=11) => "Disabled",
            (Phase::Starting, 12..=27) => "Starting [disabled]",
            (Phase::Starting, _) => " > Starting...   input disabled",
            (Phase::Cancelled, _) => "Startup cancelled",
            _ => "Startup failed",
        };
        frame.render_widget(
            Paragraph::new(cue).style(style),
            Rect::new(editor.x, editor.y, editor.width, 1),
        );
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{backend::TestBackend, Terminal};
    #[test]
    fn first_frame_uses_every_input_row_and_a_text_cue_without_color() {
        for mode in [ColorMode::Light, ColorMode::Dark, ColorMode::Mono] {
            let mut s = Session::new(true);
            s.color = mode;
            s.measure(42, 18, 3);
            let mut term = Terminal::new(TestBackend::new(42, 18)).unwrap();
            term.draw(|f| assert!(s.paint(f, "offline", false).is_none()))
                .unwrap();
            let buf = term.backend().buffer();
            let text = (0..42).map(|x| buf[(x, 15)].symbol()).collect::<String>();
            assert!(text.contains("Starting") && text.contains("input disabled"));
            for y in 15..18 {
                assert_eq!(
                    buf[(41, y)].bg,
                    input_style(mode).bg.unwrap_or(Color::Reset)
                );
            }
        }
    }
}
