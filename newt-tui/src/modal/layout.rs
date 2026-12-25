//! Bind the trusted window layout once. Only sizes and presence flags cross
//! this boundary. Hosts still own the actual text, editor and decisions.
use newtui::interface::{
    documents::{self, Format},
    runtime::{Extent, Inputs, Runtime},
    Bindings, Source,
};
use ratatui::{layout::Rect, widgets::Block};
use std::sync::LazyLock;

static WINDOW: LazyLock<Runtime> = LazyLock::new(|| {
    let bindings = Bindings::from([
        ("tabs", Source::Host),
        ("heading", Source::Status),
        ("content", Source::Host),
        ("preview", Source::Host),
        ("answer", Source::Editor),
        ("legend", Source::Host),
        ("has_tabs", Source::Flag),
        ("has_heading", Source::Flag),
        ("has_preview", Source::Flag),
        ("has_answer", Source::Flag),
        ("has_legend", Source::Flag),
    ]);
    let bound = documents::read(
        include_str!("../../assets/modal.yaml"),
        Format::Yaml,
        &bindings,
    )
    .expect("embedded Rich dialog layout");
    Runtime::new(bound, "content")
});

/// Extra content the host wants to keep outside the scrolling body.
#[derive(Clone, Copy)]
pub(crate) enum Detail {
    None,
    Answer,
    Preview(u16),
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    Heading,
}

/// Absolute coordinates, including when a dialog is lent only a few rows
/// below the transcript. Draw and navigation use the same projection.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Regions {
    pub(super) outer: Rect,
    pub(crate) tabs: Rect,
    pub(crate) body: Rect,
    pub(crate) detail: Rect,
    pub(crate) legend: Rect,
}

impl Regions {
    pub(crate) fn new(area: Rect, detail: Detail) -> Self {
        Self::project(area, detail, true, 0)
    }

    pub(crate) fn project(outer: Rect, detail: Detail, legend: bool, tabs: u16) -> Self {
        let inner = Block::bordered().inner(outer);
        let mut inputs = Inputs::default();
        let flags = &mut inputs.metrics.flags;
        flags.insert("has_legend".into(), legend);
        flags.insert("has_tabs".into(), tabs > 0);
        if tabs > 0 {
            inputs
                .metrics
                .sizes
                .insert("tabs".into(), Extent::rows(tabs.into()));
            // A tall preview can scroll or shrink without folding the tab strip.
            inputs
                .metrics
                .anchors
                .insert("window".into(), newtui::layout::frame::Anchor::Flow(0));
        }
        let name = match detail {
            Detail::None | Detail::Preview(0) => None,
            Detail::Answer => Some("answer"),
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            Detail::Heading => Some("heading"),
            Detail::Preview(rows) => {
                inputs
                    .metrics
                    .sizes
                    .insert("preview".into(), Extent::rows(rows.into()));
                Some("preview")
            }
        };
        if let Some(name) = name {
            flags.insert(format!("has_{name}"), true);
        }
        let mut window = WINDOW.clone();
        let Rect {
            x,
            y,
            width,
            height,
        } = inner;
        window
            .refresh(
                &inputs,
                newtui::layout::Rect {
                    x,
                    y,
                    width,
                    height,
                },
            )
            .expect("dialog layout has no repeated entries");
        let region = |id| {
            let rect = window
                .region(id)
                .expect("visible dialog control")
                .region
                .area;
            Rect::new(rect.x, rect.y, rect.width, rect.height)
        };
        Self {
            outer,
            tabs: if tabs > 0 {
                region("tabs")
            } else {
                Rect::default()
            },
            body: region("content"),
            detail: name.map(region).unwrap_or_default(),
            legend: if legend {
                region("legend")
            } else {
                Rect::default()
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tabs_keep_their_rows_above_a_shrinking_preview() {
        let area = Rect::new(7, 12, 40, 9);
        let regions = Regions::project(area, Detail::Preview(6), true, 2);
        assert_eq!(regions.tabs, Rect::new(8, 13, 38, 2));
        assert_eq!(regions.body, Rect::new(8, 15, 38, 1));
        assert_eq!(regions.detail, Rect::new(8, 16, 38, 3));
        assert_eq!(regions.legend, Rect::new(8, 19, 38, 1));
    }

    #[test]
    fn inline_window_uses_absolute_coordinates_and_reserves_each_row_once() {
        let area = Rect::new(7, 12, 40, 9);
        let plain = Regions::new(area, Detail::None);
        assert_eq!(plain.body, Rect::new(8, 13, 38, 6));
        assert_eq!(plain.legend, Rect::new(8, 19, 38, 1));
        let form = Regions::new(area, Detail::Answer);
        assert_eq!(form.body, Rect::new(8, 13, 38, 5));
        assert_eq!(form.detail, Rect::new(8, 18, 38, 1));
        assert_eq!(form.legend, plain.legend);
        let preview = Regions::new(area, Detail::Preview(10));
        assert_eq!(preview.body, Rect::new(8, 13, 38, 1));
        assert_eq!(preview.detail, Rect::new(8, 14, 38, 5));
        assert_eq!(preview.legend, plain.legend);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_directory_heading_only_uses_space_after_the_list_and_keys_fit() {
        let files = Regions::new(Rect::new(2, 11, 80, 6), Detail::Heading);
        assert_eq!(files.detail, Rect::new(3, 12, 78, 1));
        assert_eq!(files.body, Rect::new(3, 13, 78, 2));
        assert_eq!(files.legend, Rect::new(3, 15, 78, 1));
        let tiny = Regions::new(Rect::new(2, 11, 80, 4), Detail::Heading);
        assert!(tiny.detail.is_empty());
        assert_eq!(tiny.body.height, 1);
        assert_eq!(tiny.legend.height, 1);
    }

    #[test]
    fn each_region_fits_even_when_the_terminal_disappears_during_resize() {
        for width in [0, 1, 2, 3, 80] {
            for height in 0..=12 {
                let area = Rect::new(5, 8, width, height);
                let inner = Block::bordered().inner(area);
                for (detail, tabs) in [
                    (Detail::None, 0),
                    (Detail::Answer, 0),
                    (Detail::Preview(0), 0),
                    (Detail::Preview(6), 0),
                    (Detail::None, 1),
                    (Detail::Preview(6), 2),
                ] {
                    let parts = Regions::project(area, detail, true, tabs);
                    let mut rows = Vec::new();
                    for rect in [parts.tabs, parts.body, parts.detail, parts.legend] {
                        if !rect.is_empty() {
                            assert_eq!(rect.x, inner.x);
                            assert_eq!(rect.width, inner.width);
                            rows.extend(rect.y..rect.bottom());
                        }
                    }
                    let expected: Vec<_> = (inner.y..inner.bottom())
                        .filter(|_| inner.width > 0)
                        .collect();
                    assert_eq!(rows, expected, "{parts:?}");
                }
            }
        }
    }
}
