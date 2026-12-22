//! Paint exactly the controls that NewtUI will hit-test.
use super::{rect, Window};
use crate::theme::{style, Role};
use newtui::interface::scrollbar::Part;
use ratatui::{
    layout::{Alignment, Rect},
    style::Modifier,
    text::Line,
    widgets::Paragraph,
    Frame,
};

impl Window<'_> {
    pub(crate) fn paint(&self, frame: &mut Frame, selected: Option<usize>) {
        let Some(view) = self.dialog.view() else {
            return;
        };
        let edge = style(Role::ModalBorder);
        let accent = style(Role::Accent).add_modifier(Modifier::BOLD);
        if self.nested {
            let viewport = rect(self.dialog.runtime().viewport());
            let label = if self.folded {
                "▶ Pending request   F6 expand"
            } else {
                "▼ Pending request   F6 fold"
            };
            frame.render_widget(
                Paragraph::new(label).style(accent),
                Rect {
                    height: viewport.height.min(1),
                    ..viewport
                },
            );
        }
        if let Some(close) = view.close {
            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    ratatui::text::Span::styled(" ×", accent),
                    ratatui::text::Span::styled("╮", edge),
                ])),
                rect(close),
            );
        }
        if let Some(grip) = view.grip {
            frame.render_widget(Paragraph::new("◢╯").style(edge), rect(grip));
        }
        for button in &view.buttons {
            let label = &self.dialog.spec().responses[button.index].label;
            let active = selected == Some(button.index);
            let prefix = if active { "> " } else { "  " };
            let area = rect(button.area);
            let width = usize::from(area.width.saturating_sub(3));
            let fitted = newt_core::tty::fit_line(label, width);
            let caption = format!("{prefix}{}{}{} ", fitted.head, fitted.fade, fitted.ellipsis);
            let style = if active {
                accent.add_modifier(Modifier::REVERSED)
            } else {
                style(Role::Text).add_modifier(Modifier::UNDERLINED)
            };
            frame.render_widget(
                Paragraph::new(caption)
                    .style(style)
                    .alignment(Alignment::Center),
                area,
            );
        }
        for bar in view.scrollbars(0) {
            paint_bar(frame, bar);
        }
    }
}

pub(crate) fn paint_bar(frame: &mut Frame, bar: newtui::interface::scrollbar::Scrollbar) {
    let gutter = rect(bar.area());
    for y in gutter.y..gutter.bottom() {
        for x in gutter.x..gutter.right() {
            let Some(part) = bar.hit(x, y) else { continue };
            let ink = if part == Part::Thumb {
                style(Role::Accent).add_modifier(Modifier::BOLD)
            } else {
                style(Role::ModalBorder)
            };
            frame.render_widget(
                Line::styled(bar.symbols.glyph(part).to_string(), ink),
                Rect::new(x, y, 1, 1),
            );
        }
    }
}
