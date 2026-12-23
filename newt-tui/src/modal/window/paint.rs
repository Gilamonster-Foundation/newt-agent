//! Paint exactly the controls that NewtUI will hit-test.
use super::{rect, Window};
use crate::theme::{color, style, Role};
use newt_core::{
    config::DialogStyle,
    interaction_view::{RowKind, ViewRow},
    markup::spans::Emphasis,
};
use newtui::interface::scrollbar::{Axis, Part};
use ratatui::{
    layout::{Alignment, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};

impl Window<'_> {
    pub(crate) fn paint(&self, frame: &mut Frame, selected: Option<usize>) {
        self.paint_choices(frame, selected, &[]);
    }

    pub(crate) fn paint_choices(
        &self,
        frame: &mut Frame,
        selected: Option<usize>,
        rows: &[ViewRow],
    ) {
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
                    Span::styled(" ×", accent),
                    Span::styled("╮", edge),
                ])),
                rect(close),
            );
        }
        if let Some(grip) = view.grip {
            frame.render_widget(Paragraph::new("◢╯").style(edge), rect(grip));
        }
        let vertical = view.response_axis() == Axis::Vertical;
        if let Some(page) = view.response_page() {
            let first = view.buttons[0].index + 1;
            let last = first + view.buttons.len() - 1;
            let width = view.area.width.saturating_sub(10);
            let mut caption = if first == last {
                format!(" {first} of {} ", page.total)
            } else {
                format!(" {first}–{last} of {} ", page.total)
            };
            if newt_core::tty::str_width(&caption) > usize::from(width) {
                caption = format!("{first}/{}", page.total);
            }
            if newt_core::tty::str_width(&caption) <= usize::from(width) {
                frame.render_widget(
                    Paragraph::new(caption)
                        .alignment(Alignment::Center)
                        .style(accent),
                    Rect::new(
                        view.area.x + 4,
                        view.area.y + view.area.height - 1,
                        width,
                        1,
                    ),
                );
            }
            for (target, glyph) in [(page.previous, "◀"), (page.next, "▶")] {
                if let Some(t) = target {
                    frame.render_widget(
                        Paragraph::new(glyph)
                            .alignment(Alignment::Center)
                            .style(accent),
                        rect(t.area),
                    );
                }
            }
        }
        for button in &view.buttons {
            let label = &self.dialog.spec().responses[button.index].label;
            let active = selected == Some(button.index);
            let area = self.button_area(view, button);
            let row = if !active && self.choice_style == DialogStyle::Menu {
                rows.iter()
                    .find(|r| matches!(r.kind, RowKind::Option { index } if index == button.index))
            } else {
                None
            };
            let caption = choice_caption(label, area.width, active, row, accent);
            let style = match (self.choice_style, active) {
                (DialogStyle::Plain, _) => style(Role::Text),
                (_, true) => accent.add_modifier(Modifier::REVERSED),
                (DialogStyle::Buttons, false) => {
                    style(Role::Text).bg(color(Role::CommandBackgroundInactive))
                }
                (DialogStyle::Menu, false) => style(Role::Text),
            };
            frame.render_widget(
                Paragraph::new(caption).style(style).alignment(if vertical {
                    Alignment::Left
                } else {
                    Alignment::Center
                }),
                area,
            );
        }
        for bar in view.scrollbars(0) {
            paint_bar(frame, bar);
        }
    }
}

/// Keep the original shortcut spans up to the clipping point. Brackets
/// in an arbitrary label do not designate shortcuts.
fn choice_caption<'a>(
    label: &str,
    width: u16,
    active: bool,
    row: Option<&'a ViewRow>,
    accent: Style,
) -> Line<'a> {
    let fitted = newt_core::tty::fit_line(label, usize::from(width.saturating_sub(3)));
    let visible = format!("{}{}", fitted.head, fitted.fade);
    let mut caption = vec![Span::raw(if active { "> " } else { "  " })];
    let mut rest = visible.as_str();
    if let Some(row) = row {
        for span in &row.spans {
            let Some(tail) = rest.strip_prefix(&span.text) else {
                break;
            };
            let text = Span::raw(span.text.as_str());
            caption.push(if span.emphasis == Emphasis::Strong {
                text.style(accent)
            } else {
                text
            });
            rest = tail;
        }
    }
    caption.push(Span::raw(format!("{rest}{} ", fitted.ellipsis)));
    Line::from(caption)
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
