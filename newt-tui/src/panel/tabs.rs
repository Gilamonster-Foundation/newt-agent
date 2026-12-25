//! A measured header for the existing NewtUI dialog. The shell owns navigation.
//! The same whole-label rectangles drive painting and pointer input.
use super::Canvas;
use crate::{
    config_panel::{fit_cell, hint_line},
    modal::{Chrome, Detail, Regions},
    theme::{style, Role},
};
use newt_core::tty::str_width;
use ratatui::{
    layout::Rect,
    style::Modifier,
    text::Line,
    widgets::{Block, Paragraph},
};

pub(crate) const TAB_ROWS: u16 = 2;

pub(crate) struct Tabs {
    pub(crate) title: String,
    pub(crate) subtitle: Option<String>,
    /// Original section index, label and accelerator, in visible order.
    pub(crate) items: Vec<(usize, &'static str, char)>,
    pub(crate) selected: Option<usize>,
    /// When the tabs own the keys, show their legend and preview the form.
    pub(crate) navigation: Option<Line<'static>>,
}

struct Tab {
    index: usize,
    label: String,
    area: Rect,
}

impl Tabs {
    fn layout(&self, area: Rect) -> Vec<Tab> {
        let width = Block::bordered().inner(area).width;
        if width == 0 {
            return Vec::new();
        }
        // Drop shortcut badges, then padding, before hiding any names. Only
        // a name too wide for a whole row ever needs to be shortened.
        enum Labels {
            Shortcuts,
            Padded,
            Names,
        }
        let mut tabs = Vec::with_capacity(self.items.len());
        'layout: for labels in [Labels::Shortcuts, Labels::Padded, Labels::Names] {
            tabs.clear();
            let (mut x, mut y) = (0u16, 0u16);
            for &(index, name, accel) in &self.items {
                let label = match labels {
                    Labels::Shortcuts => format!(" [{accel}] {name} "),
                    Labels::Padded => format!(" {name} "),
                    Labels::Names => fit_cell(name, width.into()),
                };
                let cols = u16::try_from(str_width(&label)).unwrap_or(u16::MAX);
                if x > 0 && cols > width.saturating_sub(x) {
                    x = 0;
                    y = y.saturating_add(1);
                }
                if (cols > width || y >= TAB_ROWS) && !matches!(labels, Labels::Names) {
                    continue 'layout;
                }
                tabs.push(Tab {
                    index,
                    label,
                    area: Rect::new(x, y, cols, 1),
                });
                x = x.saturating_add(cols).saturating_add(1);
            }
            break;
        }
        tabs
    }
}

impl Canvas<'_, '_> {
    /// Prefer a complete set of essential keys to a clipped help line.
    pub(crate) fn key_hint(&self, variants: &[&'static str]) -> Line<'static> {
        let width = usize::from(self.area.width.saturating_sub(3));
        let hint = variants
            .iter()
            .copied()
            .find(|s| str_width(s) <= width)
            .or_else(|| variants.last().copied())
            .unwrap_or_default();
        let full = hint_line(hint);
        if full.width() <= width {
            full
        } else {
            Line::styled(hint, style(Role::Dim))
        }
    }

    /// Paint the shared border and legend once, whether this panel is hosted
    /// in a tab or opened on its own.
    pub(crate) fn panel(&mut self, title: &str, detail: Detail, bottom: Line<'_>) -> Regions {
        let mut tabs = self.tabs.take();
        let items = tabs
            .as_ref()
            .map(|t| t.layout(self.area))
            .unwrap_or_default();
        let rows = items.last().map_or(0, |t| t.area.bottom()).min(TAB_ROWS);
        let regions = Regions::project(self.area, detail, true, rows);
        let subtitle = tabs.as_mut().and_then(|t| t.subtitle.take());
        regions.draw(
            self.frame,
            &Chrome {
                title: tabs.as_ref().map_or(title, |t| &t.title),
                subtitle,
                ..Default::default()
            },
        );
        let mut bottom = bottom;
        if let Some(tabs) = tabs {
            if let Some(navigation) = tabs.navigation {
                bottom = navigation;
                self.targets.preview = tabs.selected;
            }
            let band = regions.tabs;
            let top = items
                .iter()
                .find(|tab| Some(tab.index) == tabs.selected)
                .map_or(0, |tab| tab.area.bottom().saturating_sub(band.height));
            for tab in items {
                if tab.area.y < top || tab.area.y - top >= band.height {
                    continue;
                }
                let area = Rect::new(
                    band.x + tab.area.x,
                    band.y + (tab.area.y - top),
                    tab.area.width,
                    1,
                );
                let face = if Some(tab.index) == tabs.selected {
                    let focus = if self.targets.preview.is_some() {
                        Modifier::REVERSED
                    } else {
                        Modifier::UNDERLINED
                    };
                    style(Role::SelectedLabel).add_modifier(Modifier::BOLD | focus)
                } else {
                    style(Role::Text)
                };
                self.frame
                    .render_widget(Paragraph::new(tab.label).style(face), area);
                self.targets.tabs.push((area, tab.index));
            }
        }
        let mut legend = regions.legend;
        legend.x = legend.x.saturating_add(1);
        legend.width = legend.width.saturating_sub(1);
        self.frame.render_widget(Paragraph::new(bottom), legend);
        regions
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_tabs_use_display_columns_and_keep_original_ids_through_reflow() {
        let tabs = Tabs {
            title: "Example".into(),
            subtitle: None,
            selected: Some(5),
            items: vec![(2, "漢字", 'a'), (5, "Wide label", 'b'), (8, "Editor", 'c')],
            navigation: None,
        };
        for width in 0..60 {
            let cells = tabs.layout(Rect::new(7, 4, width, 10));
            if width <= 2 {
                assert!(cells.is_empty());
                continue;
            }
            assert_eq!(cells.len(), tabs.items.len());
            for (cell, &(index, name, _)) in cells.iter().zip(&tabs.items) {
                assert_eq!(cell.index, index);
                assert!(cell.area.right() <= width - 2);
                assert_eq!(usize::from(cell.area.width), str_width(&cell.label));
                if str_width(name) <= usize::from(width - 2) {
                    assert!(cell.label.contains(name));
                }
            }
            for pair in cells.windows(2) {
                let (a, b) = (pair[0].area, pair[1].area);
                assert!(b.y > a.y || b.x > a.right());
            }
        }
    }
}
