//! NewtUI lays out the full terminal. The inline surface leaves unused
//! space and already published rows to native scrollback. Both painting
//! and pointer input use this translation into the actual viewport.
use super::{Session, Slot, HISTORY, PLAN, PROMPT};
use ratatui::layout::Rect;

pub(super) struct Inline {
    pub banner: Rect,
    pub history: Rect,
    pub plan: Rect,
    pub editor: Rect,
    pub skipped: usize,
}

impl Inline {
    pub(super) fn height(&self) -> u16 {
        self.banner.height + self.history.height + self.plan.height + self.editor.height
    }
}

impl Session {
    pub(super) fn region_height(&self, node: &str) -> u16 {
        self.ui.region(node).map_or(0, |p| p.region.area.height)
    }

    pub(super) fn inline(&self, view: Rect) -> Inline {
        let band = |y: u16, height| Rect::new(view.x, y, view.width, height).intersection(view);
        let footer = self.region_height(PROMPT).min(view.height);
        let editor = band(view.bottom() - footer, footer);
        let detached = self.top_rows();
        let list = |id, skip| {
            let Some(p) = self.ui.region(id) else {
                return Rect::default();
            };
            let rows = p.region.rows.len().saturating_sub(skip) as u16;
            let top = match self.ui.layout().node(id).and_then(|n| n.slot) {
                Some(Slot::AboveInput) => editor.y.saturating_sub(rows),
                _ => view
                    .y
                    .saturating_add(p.region.area.y.saturating_sub(detached)),
            };
            band(top, rows)
        };
        let skipped = self.skipped();
        Inline {
            banner: band(
                view.y,
                self.region_height("banner").saturating_sub(detached),
            ),
            history: list(HISTORY, skipped),
            plan: list(PLAN, 0),
            editor,
            skipped,
        }
    }
}
