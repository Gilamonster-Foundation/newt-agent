//! Paint only the rows the cockpit owns. The existing editor draws itself
//! into the returned rectangle with its normal modes, selection and caret.
use super::{Phase, Session, HISTORY, PLAN};
use newt_core::ColorMode;
use newtui::components::fold_list::{FoldRow, FoldState};
use ratatui::{
    layout::Rect,
    style::{Color, Modifier, Style},
    widgets::{Block, Paragraph},
    Frame,
};
use std::fmt::Write as _;

pub(super) const COLLAPSED: char = '▶';

fn disclosure(state: FoldState) -> char {
    match state {
        FoldState::Collapsed => COLLAPSED,
        FoldState::Expanded => '▼',
        FoldState::Plain => '-',
    }
}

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
        let inline = self.inline(area);
        let editor = inline.editor;
        let banner = inline.banner.height;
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
                let label = self
                    .ui
                    .layout()
                    .node("banner")
                    .and_then(|node| node.label.as_deref())
                    .unwrap_or("Newt");
                format!(" {label}  {state}  {model}")
            };
            frame.render_widget(
                Paragraph::new(title).style(Style::default().add_modifier(Modifier::BOLD)),
                line(0),
            );
        }
        if banner > 1 {
            let mut hints = String::from(" ");
            for id in [HISTORY, PLAN] {
                if let Some(key) = self.focus_keys.keys_for(&id).next() {
                    let _ = write!(hints, "{key} {id}   ");
                }
            }
            hints.push_str("Esc return");
            frame.render_widget(Paragraph::new(hints), line(1));
        }
        self.paint_plan(frame, inline.plan);
        let list = self.ui.list(HISTORY).expect("history binding");
        for (i, row) in list
            .layout()
            .into_iter()
            .skip(inline.skipped)
            .take(inline.history.height.into())
            .enumerate()
        {
            let position = inline.history.y - area.y + i as u16;
            let (text, style) = match row {
                FoldRow::Header {
                    item,
                    selected,
                    state,
                } => {
                    let data = &list.items()[item];
                    let mark = disclosure(state);
                    let text = if item == 0 {
                        let mut title = format!("{mark} {}   {}", data.summary, data.status);
                        if self.inspecting() {
                            title.push_str("   Esc return");
                        } else if let Some(key) = self.focus_keys.keys_for(&HISTORY).next() {
                            let _ = write!(title, "   {key} inspect");
                        }
                        title
                    } else {
                        format!("{mark} {}", data.summary)
                    };
                    let style = if selected && self.ui.focused() == Some(HISTORY) {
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
                    use crate::session_history::Voice;
                    let Some((text, voice)) = self.actions.text(item, line, list) else {
                        continue;
                    };
                    let mut style = match voice {
                        Some(Voice::Human) => input_style(self.color).add_modifier(Modifier::BOLD),
                        Some(Voice::Assistant) => Style::default().add_modifier(Modifier::ITALIC),
                        None => Style::default(),
                    };
                    if voice.is_some()
                        && self.ui.focused() == Some(HISTORY)
                        && list.selected_id() == Some(&list.items()[item].id)
                    {
                        style = style.add_modifier(Modifier::REVERSED);
                    }
                    (text, style)
                }
                #[cfg(not(feature = "live-spill"))]
                FoldRow::Body { .. } => continue,
                FoldRow::Hint { .. } => continue,
            };
            frame.render_widget(Paragraph::new(text).style(style), line(position));
        }
        let style = input_style(self.color);
        frame.render_widget(Block::default().style(style), editor);
        if self.phase == Phase::Ready {
            return Some(editor);
        }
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

    fn paint_plan(&self, frame: &mut Frame<'_>, area: Rect) {
        if area.is_empty() {
            return;
        }
        let Some(list) = self.ui.list(PLAN) else {
            return;
        };
        for (i, row) in list
            .layout()
            .into_iter()
            .take(area.height.into())
            .enumerate()
        {
            let (text, style) = match row {
                FoldRow::Header { item, state, .. } => {
                    let item = &list.items()[item];
                    let mark = disclosure(state);
                    let style = if self.ui.focused() == Some(PLAN) {
                        Style::default().add_modifier(Modifier::REVERSED)
                    } else {
                        Style::default().add_modifier(Modifier::BOLD)
                    };
                    (format!("{mark} {}", item.summary), style)
                }
                FoldRow::Body { line, .. } => {
                    let Some(label) = self.plan.rows.get(line) else {
                        continue;
                    };
                    (label.clone(), Style::default())
                }
                FoldRow::Hint { .. } => continue,
            };
            frame.render_widget(
                Paragraph::new(text).style(style),
                Rect::new(area.x, area.y + i as u16, area.width, 1),
            );
        }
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
