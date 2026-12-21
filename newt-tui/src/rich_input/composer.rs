//! The Rich editor supplies wrapped heights and retains the draft, selection
//! and key bindings. NewtUI places the editor and its neighbouring widgets.
use newtui::interface::{
    documents::{self, Format},
    runtime::{Extent, Inputs, Runtime},
    Bindings, Source,
};
use ratatui::layout::Rect;
use std::sync::LazyLock;

static COMPOSER: LazyLock<Runtime> = LazyLock::new(|| {
    let bindings = Bindings::from([
        ("activity", Source::Status),
        ("identity", Source::Status),
        ("palette", Source::Host),
        ("draft", Source::Editor),
        ("command", Source::Editor),
        ("agents", Source::Host),
        ("message", Source::Host),
        ("status", Source::Host),
        ("tabs", Source::Host),
        ("has_activity", Source::Flag),
        ("has_identity", Source::Flag),
        ("has_palette", Source::Flag),
        ("has_command", Source::Flag),
        ("has_agents", Source::Flag),
        ("has_message", Source::Flag),
        ("has_status", Source::Flag),
        ("has_tabs", Source::Flag),
    ]);
    let layout = documents::read(
        include_str!("../../assets/composer.yaml"),
        Format::Yaml,
        &bindings,
    )
    .expect("embedded Rich composer layout");
    Runtime::new(layout, "draft")
});

/// Everything around the editor. Both terminal drivers measure this before
/// requesting space. A session can grant less space than was requested.
#[derive(Clone, Copy)]
pub(super) struct ChromeRows {
    pub(super) activity: bool,
    pub(super) identity: u16,
    pub(super) agents: usize,
    pub(super) message: u16,
    pub(super) tabs: u16,
}

impl ChromeRows {
    pub(super) fn total(self) -> u16 {
        // One machine status line under the prompt.
        1u16.saturating_add(u16::from(self.activity))
            .saturating_add(self.identity)
            .saturating_add(u16::try_from(self.agents).unwrap_or(u16::MAX))
            .saturating_add(self.message)
            .saturating_add(self.tabs)
    }

    pub(super) fn project(self, area: Rect, palette: usize, command: bool) -> Projection {
        let mut inputs = Inputs::default();
        let metrics = &mut inputs.metrics;
        // A palette may have been measured before a plan expanded. Fit its
        // selection above the draft. If there is no spare row, temporarily
        // fold the surrounding information while the palette owns the keys.
        let spare = area.height.saturating_sub(self.total()).saturating_sub(1);
        let compact = palette > 0 && !command && area.height > 1 && spare == 0;
        let active = 1 + u16::from(compact);
        let status = area.height > active;
        let tabs = self.tabs > 0 && area.height > active + 1;
        let menu = if compact {
            area.height - 1 - u16::from(status) - u16::from(tabs)
        } else {
            spare
        };
        let context = |rows| if compact { 0 } else { rows };
        for (id, rows) in [
            ("activity", context(usize::from(self.activity))),
            ("identity", context(usize::from(self.identity))),
            ("palette", palette.min(menu.into())),
            ("command", usize::from(command)),
            ("agents", context(self.agents)),
            ("message", context(usize::from(self.message))),
            ("status", usize::from(status)),
            ("tabs", usize::from(tabs)),
        ] {
            if rows > 0 {
                metrics.flags.insert(format!("has_{id}"), true);
                metrics.sizes.insert(id.into(), Extent::rows(rows));
            }
        }
        let mut runtime = COMPOSER.clone();
        let Rect {
            x,
            y,
            width,
            height,
        } = area;
        runtime
            .refresh(
                &inputs,
                newtui::layout::Rect {
                    x,
                    y,
                    width,
                    height,
                },
            )
            .expect("composer layout has no repeated entries");
        Projection(runtime)
    }
}

pub(super) struct Projection(Runtime);

/// A one-row menu shares its row with the editable draft. Leave at least
/// half the width for typing and mark a truncated command explicitly.
pub(super) fn inline_menu(
    area: Rect,
    palette: &crate::palette::PaletteState,
) -> Option<(Rect, Rect, ratatui::text::Line<'static>)> {
    if area.width < 10 {
        return None;
    }
    let target = palette.completion()?;
    let fit = newt_core::tty::fit_line(
        &format!(" ↵ {}", target.trim_end()),
        usize::from(area.width / 2),
    );
    let line = ratatui::text::Line::styled(
        format!("{}{}{}", fit.head, fit.fade, fit.ellipsis),
        crate::theme::style(crate::theme::Role::Muted),
    );
    let width = u16::try_from(line.width()).ok()?.min(area.width / 2);
    let draft = Rect {
        width: area.width - width,
        ..area
    };
    let cue = Rect {
        x: draft.right(),
        width,
        ..area
    };
    Some((draft, cue, line))
}

impl Projection {
    pub(super) fn area(&self, id: &str) -> Rect {
        self.0.region(id).map_or_else(Rect::default, |placement| {
            let r = placement.region.area;
            Rect::new(r.x, r.y, r.width, r.height)
        })
    }
}
