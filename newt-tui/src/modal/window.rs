//! A NewtUI dialog borrows its runtime for one terminal loan. The host binds
//! the ordered choices and paints the projected cells. No request text,
//! authority, editor buffer or saved session lives in the layout.
use crate::scrollbar::{SCROLL_ABOVE, SCROLL_BELOW, SCROLL_THUMB, SCROLL_TRACK};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, MouseButton, MouseEvent, MouseEventKind};
use newt_core::config::{DialogLayout, DialogStyle};
use newtui::{
    components::accordion::Item,
    interface::{
        dialog::{
            Button, Command, Dialog, Dimension, Hit, Projection, Response, ResponseLayout, Step,
        },
        documents::{self, Format},
        runtime::{Entry, Inputs, Runtime},
        scrollbar::{Axis, Scrollbars, Symbols},
        Address, Bindings, Control, Definition, Source,
    },
    layout::{ModalSize, Rect as Area, SizeKey},
};
use ratatui::layout::Rect;
use std::sync::LazyLock;

mod paint;
pub(crate) use paint::paint_bar;

pub(crate) fn symbols() -> Symbols {
    Symbols {
        arrows: Some((SCROLL_ABOVE, SCROLL_BELOW)),
        track: SCROLL_TRACK,
        thumb: SCROLL_THUMB,
    }
}

const HISTORY: &str = "history";
const ACTIVE: &str = "pending";
const DISMISS: &str = "dismiss";

static TEMPLATE: LazyLock<(Definition, Bindings)> = LazyLock::new(|| {
    let bindings = Bindings::from([
        ("events", Source::Entries),
        ("content", Source::Host),
        ("legend", Source::Host),
    ]);
    let bound = documents::read(
        include_str!("../../assets/window.yaml"),
        Format::Yaml,
        &bindings,
    )
    .expect("bundled NewtUI window");
    (bound.definition().clone(), bindings)
});

pub(crate) fn to_area(
    Rect {
        x,
        y,
        width,
        height,
    }: Rect,
) -> Area {
    Area {
        x,
        y,
        width,
        height,
    }
}

pub(crate) fn rect(a: Area) -> Rect {
    Rect::new(a.x, a.y, a.width, a.height)
}

fn compact(viewport: Area) -> bool {
    viewport.width < 56 || viewport.height < 8
}

/// An ordinary panel uses the whole loan. A timeline dialog lives in the
/// visible body of a single live entry. Each loan has its own runtime.
pub(crate) struct Layout {
    runtime: Runtime,
    nested: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Content {
    Wrapped,
    Answer,
    Verbatim,
}

impl Layout {
    pub(crate) fn panel() -> Self {
        Self::build(false, &[], Content::Wrapped)
    }

    pub(crate) fn viewer() -> Self {
        Self::build(false, &[], Content::Verbatim)
    }

    pub(crate) fn question(nested: bool) -> Self {
        Self::build(nested, &[], Content::Answer)
    }

    pub(crate) fn choices(nested: bool, labels: &[String]) -> Self {
        Self::build(nested, labels, Content::Wrapped)
    }

    fn build(nested: bool, labels: &[String], content: Content) -> Self {
        let (template, bindings) = &*TEMPLATE;
        let mut definition = template.clone();
        let Control::Frame(children) = &mut definition.root.control else {
            unreachable!("bundled session frame")
        };
        let spec = children[0].dialog.as_mut().expect("history dialog");
        assert!(spec.modal && spec.on_close == DISMISS && spec.responses.is_empty());
        spec.responses = labels
            .iter()
            .enumerate()
            .map(|(i, label)| {
                let caption = label.split_whitespace().collect::<Vec<_>>().join(" ");
                Response {
                    label: if caption.is_empty() || caption.chars().any(char::is_control) {
                        format!("Choice {}", i + 1)
                    } else {
                        caption
                    },
                    value: i.to_string(),
                }
            })
            .collect();
        if content == Content::Answer {
            spec.blocks.push(spec.blocks[1].clone());
        }
        if content == Content::Verbatim {
            spec.blocks[0].wrap = false;
        }
        if !nested && (content == Content::Answer || !labels.is_empty()) {
            spec.height = Dimension::Percent(100);
        }
        let layout = definition
            .bind(bindings)
            .expect("host-generated dialog choices");
        Self {
            runtime: Runtime::new(layout, HISTORY),
            nested,
        }
    }

    pub(crate) fn open(&mut self) -> Window<'_> {
        let mut owner = Address::node(HISTORY);
        if self.nested {
            owner = owner.occurrence(ACTIVE);
            self.runtime
                .refresh(&items(true, 1), Area::default())
                .expect("one live entry");
        }
        let mut dialog = Dialog::open(&mut self.runtime, owner, |token| {
            if token == DISMISS {
                Some(None)
            } else {
                token.parse::<usize>().ok().map(Some)
            }
        })
        .expect("only host-bound responses");
        let mut choice_style = DialogStyle::default();
        if !dialog.spec().responses.is_empty() {
            let (style, layout) = crate::settings_form::dialog_preferences();
            choice_style = style;
            dialog.set_response_layout(match layout {
                DialogLayout::Row => ResponseLayout::Horizontal,
                DialogLayout::Column => ResponseLayout::Vertical,
                DialogLayout::Auto => {
                    let width = dialog
                        .spec()
                        .responses
                        .iter()
                        .map(|response| newt_core::tty::str_width(&response.label))
                        .max()
                        .unwrap_or_default()
                        .saturating_add(3);
                    ResponseLayout::Auto {
                        min_width: u16::try_from(width).unwrap_or(u16::MAX),
                    }
                }
            });
        }
        dialog.set_scrollbars(Scrollbars {
            vertical: Some(symbols()),
            horizontal: (!dialog.spec().blocks[0].wrap).then_some(Symbols {
                arrows: Some(('◀', '▶')),
                track: '─',
                thumb: SCROLL_THUMB,
            }),
        });
        Window {
            dialog,
            nested: self.nested,
            choice_style,
            folded: false,
            sized_for: Area::default(),
            hand_sized: false,
            before_zoom: None,
            press: None,
            preview: None,
        }
    }
}

fn items(open: bool, rows: u16) -> Inputs {
    let mut inputs = Inputs::default();
    inputs.entries.insert(
        "events".into(),
        vec![Entry::Activity(
            Item::new(ACTIVE, "Pending request", "")
                .active(open)
                .child("content", rows.max(1).into()),
        )],
    );
    inputs
}

pub(crate) struct Window<'a> {
    dialog: Dialog<'a, Option<usize>>,
    nested: bool,
    choice_style: DialogStyle,
    folded: bool,
    /// The viewport the dialog's size was last chosen for.
    sized_for: Area,
    hand_sized: bool,
    before_zoom: Option<Rect>,
    press: Option<Hit>,
    /// A cropped caption needs a separate, deliberate confirmation.
    preview: Option<usize>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Pointer {
    Ignored,
    Body,
    Scroll { top: usize, left: usize },
    Preview(usize),
    Chosen(usize),
    Close,
}

impl Window<'_> {
    pub(crate) fn area(&self) -> Rect {
        self.dialog
            .view()
            .map_or_else(Rect::default, |p| rect(p.area))
    }

    pub(crate) fn folded(&self) -> bool {
        self.folded
    }

    /// Consume the disclosure key and, while folded, the first Enter.
    /// The host keeps the draft and its own cancel semantics.
    pub(crate) fn disclosure(&mut self, key: KeyEvent) -> bool {
        key.kind == KeyEventKind::Press
            && key.modifiers.is_empty()
            && (key.code == KeyCode::F(6) || (self.folded && key.code == KeyCode::Enter))
            && self.toggle()
    }

    pub(crate) fn has_buttons(&self) -> bool {
        self.dialog
            .view()
            .is_some_and(|view| !view.buttons.is_empty())
    }

    /// A compact button occupies only its padded caption within the
    /// projected slot. Use the same rectangle for painting and input.
    fn button_area(&self, view: &Projection, button: &Button) -> Rect {
        let mut area = rect(button.area);
        if self.choice_style == DialogStyle::Buttons {
            let label = &self.dialog.spec().responses[button.index].label;
            let width = newt_core::tty::str_width(label).saturating_add(3);
            let width = area.width.min(u16::try_from(width).unwrap_or(u16::MAX));
            if view.response_axis() == Axis::Horizontal {
                area.x += (area.width - width) / 2;
            }
            area.width = width;
        }
        area
    }

    pub(crate) fn cropped(&self, i: usize) -> bool {
        let width = self
            .dialog
            .view()
            .and_then(|view| view.buttons.iter().find(|b| b.index == i))
            .map_or(0, |b| b.area.width.saturating_sub(3));
        self.dialog
            .spec()
            .responses
            .get(i)
            .is_some_and(|r| newt_core::tty::str_width(&r.label) > usize::from(width))
    }

    pub(crate) fn toggle(&mut self) -> bool {
        if self.nested {
            self.folded = !self.folded;
            self.refresh(self.dialog.runtime().viewport());
        }
        self.nested
    }

    fn refresh(&mut self, viewport: Area) {
        // A drag can change the rows on loan several times before release.
        // A real terminal resize cancels capture in the event loop.
        if self.press != Some(Hit::TitleBar) {
            self.cancel_press();
        }
        if self.nested {
            self.dialog
                .refresh(
                    &items(!self.folded, viewport.height.saturating_sub(1)),
                    viewport,
                )
                .expect("one live entry");
        } else {
            self.dialog.resize(viewport);
        }
    }

    /// Keyboard sizing changes the host's loan and the window it contains.
    /// A grip override otherwise keeps clamping the window inside a larger loan.
    pub(crate) fn size_request(
        &mut self,
        size: &mut ModalSize,
        intent: SizeKey,
        granted: u16,
    ) -> Option<u16> {
        if !matches!(intent, SizeKey::To(_)) {
            self.cancel_press();
        }
        let area = self.area();
        let requested = size.apply(intent, granted);
        match intent {
            SizeKey::Zoom if size.zoomed() => {
                self.before_zoom = self.hand_sized.then_some(area);
                self.dialog.resize_to(u16::MAX, u16::MAX);
            }
            SizeKey::Zoom => {
                if let Some(old) = self.before_zoom.take() {
                    self.dialog.resize_to(old.width, old.height);
                } else {
                    self.hand_sized = false;
                    self.dialog.reset_size();
                }
            }
            _ if self.hand_sized => {
                self.before_zoom = None;
                let mut inner = ModalSize::new(area.height);
                if let Some(height) = inner.apply(intent, area.height) {
                    self.dialog.resize_to(area.width, height);
                }
            }
            _ => self.dialog.reset_size(),
        }
        requested
    }

    /// Use the document width and the host's granted height on a temporary
    /// screen. Zoom fills that screen. After either, a grip can resize again.
    pub(crate) fn fit_panel(&mut self, area: Rect, granted: u16, zoom: bool) {
        self.cancel_press();
        self.dialog.reset_size();
        let width = self.project(area, None, |_| 0).area.width;
        // Resetting the requested size also clears the compact width.
        // A repeated resize skips the viewport change in measure(), so
        // apply that width on every fit. Ordinary redraws keep grip edits.
        let fill = zoom || compact(to_area(area));
        self.dialog
            .resize_to(if fill { area.width } else { width }, granted);
    }

    pub(crate) fn project(
        &mut self,
        area: Rect,
        selected: Option<usize>,
        measure: impl Fn(u16) -> usize,
    ) -> &Projection {
        self.measure(area, selected, |width| (0, measure(width)))
    }

    /// A read-only preformatted block keeps one visual row per source line.
    /// Reserve a separate track below wide content, above the fixed legend.
    pub(crate) fn reader(
        &mut self,
        area: Rect,
        columns: usize,
        lines: usize,
        top: &mut usize,
        left: &mut usize,
    ) -> super::Regions {
        let view = self.measure(area, None, |_| (columns, lines));
        let mut regions = super::Regions::new(rect(view.area), super::Detail::None);
        if let Some(gutter) = view.scrollbar(0, Axis::Horizontal) {
            regions.body.height = gutter.area().y.saturating_sub(regions.body.y);
        }
        if !regions.body.is_empty() {
            (*top, *left) = self.scroll(*top, *left);
        }
        regions
    }

    fn measure(
        &mut self,
        area: Rect,
        selected: Option<usize>,
        measure: impl Fn(u16) -> (usize, usize),
    ) -> &Projection {
        let viewport = to_area(area);
        // The one row a folded request keeps is not a size for its dialog,
        // which opens again as the operator left it.
        if viewport != self.sized_for && !(self.folded && viewport.height == 1) {
            if compact(viewport) {
                self.dialog.resize_to(viewport.width, viewport.height);
            } else if compact(self.sized_for) {
                self.dialog.reset_size();
            }
            self.sized_for = viewport;
        }
        if self.dialog.runtime().viewport() != viewport {
            self.refresh(viewport);
        }
        if let (Some(next), Some(now)) = (selected, self.dialog.selected()) {
            let count = self.dialog.spec().responses.len();
            for _ in 0..(next + count - now) % count {
                self.dialog.command(Command::Next);
            }
        }
        self.dialog.project(|block, width| {
            if block.source == "content" {
                measure(width)
            } else {
                (0, 1)
            }
        })
    }

    /// Synchronize host keyboard navigation with the projected scrollbars.
    pub(crate) fn scroll_to(&mut self, top: usize) {
        self.scroll(top, 0);
    }

    fn scroll(&mut self, top: usize, left: usize) -> (usize, usize) {
        let Some(block) = self
            .dialog
            .view()
            .and_then(|view| view.blocks.first())
            .copied()
        else {
            return (0, 0);
        };
        let row = top.min(block.last_row);
        let column = left.min(block.last_column);
        if (row, column) != (block.row, block.column) {
            self.dialog.scroll_at(
                block.area.x,
                block.area.y,
                row as isize - block.row as isize,
                column as isize - block.column as isize,
            );
        }
        (row, column)
    }

    pub(crate) fn cancel_press(&mut self) {
        self.press = None;
        self.preview = None;
        self.dialog.release();
    }

    /// A title that fills the height on loan controls the top edge.
    /// Shorter windows move within the existing loan. Use the same hit as
    /// ordinary title dragging so a margin or close button cannot resize.
    pub(crate) fn edge_size(&self, event: MouseEvent, area: Rect) -> Option<SizeKey> {
        (event.kind == MouseEventKind::Drag(MouseButton::Left)
            && self.press == Some(Hit::TitleBar)
            && self.area().height == area.height
            && event.row != area.y)
            .then(|| SizeKey::To(area.bottom().saturating_sub(event.row)))
    }

    pub(crate) fn resizing(&self) -> bool {
        self.press == Some(Hit::Resize)
    }

    /// Did the operator drag a corner, and has no key reset the size since?
    pub(crate) fn hand_sized(&self) -> bool {
        self.hand_sized
    }

    /// Only a matching press and release commits a choice. Drags never
    /// click through to a button or to the editor behind the dialog.
    pub(crate) fn pointer(&mut self, event: MouseEvent) -> Pointer {
        use MouseButton::Left;
        use MouseEventKind::*;
        let (x, y) = (event.column, event.row);
        let hit = self.dialog.view().and_then(|view| {
            view.hit(x, y).filter(|hit| match hit {
                Hit::Response(index) => view.buttons.iter().any(|b| {
                    b.index == *index && self.button_area(view, b).contains((x, y).into())
                }),
                _ => true,
            })
        });
        match event.kind {
            Down(Left) => {
                let previous = self.preview;
                self.cancel_press();
                self.preview = previous.filter(|&i| hit == Some(Hit::Response(i)));
                let viewport = rect(self.dialog.runtime().viewport());
                if self.nested && viewport.y == y && viewport.contains((x, y).into()) {
                    self.toggle();
                    return Pointer::Ignored;
                }
                if let Some(i) = self
                    .dialog
                    .view()
                    .and_then(Projection::response_page)
                    .and_then(|page| page.target(x, y))
                {
                    // A page control only reveals another choice. In particular
                    // the release cannot click the newly displayed button.
                    self.dialog.click(x, y);
                    return Pointer::Preview(i);
                }
                self.press = hit;
                match hit {
                    Some(Hit::Response(_) | Hit::Close) | None => return Pointer::Ignored,
                    Some(Hit::Block(_) | Hit::Surface) => return Pointer::Body,
                    _ => {
                        self.dialog.click(x, y);
                    }
                }
            }
            Drag(Left) => {
                self.preview = None;
                if matches!(self.press, Some(Hit::Block(_) | Hit::Surface)) {
                    return Pointer::Body;
                }
                if matches!(self.press, Some(Hit::Response(_) | Hit::Close)) {
                    self.press = None;
                }
                self.hand_sized |= self.resizing();
                self.dialog.drag(x, y);
            }
            Up(Left) => {
                self.dialog.release();
                if matches!(self.press, Some(Hit::Block(_) | Hit::Surface)) {
                    self.press = None;
                    return Pointer::Body;
                }
                if self.press.take() == hit && matches!(hit, Some(Hit::Response(_) | Hit::Close)) {
                    if let Some(Hit::Response(i)) = hit {
                        if self.cropped(i) && self.preview != Some(i) {
                            self.preview = Some(i);
                            return Pointer::Preview(i);
                        }
                    }
                    // A panel or inspector may go back one level on close.
                    if hit == Some(Hit::Close) && self.dialog.spec().responses.is_empty() {
                        return Pointer::Close;
                    }
                    return match self.dialog.click(x, y) {
                        Step::Closed(_) => Pointer::Close,
                        Step::Completed(Some(i)) => Pointer::Chosen(i),
                        _ => Pointer::Ignored,
                    };
                }
                return Pointer::Ignored;
            }
            ScrollUp | ScrollDown | ScrollLeft | ScrollRight if hit.is_some() => {
                self.cancel_press();
                let (rows, cols) = match event.kind {
                    ScrollLeft => (0, -4),
                    ScrollRight => (0, 4),
                    kind => (crate::reading::wheel(kind).unwrap_or_default(), 0),
                };
                if self
                    .dialog
                    .view()
                    .is_some_and(|v| v.blocks[0].last_row == 0 && v.blocks[0].last_column == 0)
                    || !self.dialog.scroll_at(x, y, rows, cols)
                {
                    return Pointer::Body;
                }
            }
            _ => return Pointer::Ignored,
        }
        self.dialog
            .view()
            .and_then(|v| v.blocks.first())
            .map_or(Pointer::Ignored, |b| Pointer::Scroll {
                top: b.row,
                left: b.column,
            })
    }
}

/// Give tests that assert exact coordinates a stable menu even when
/// the developer has saved compact buttons or a forced direction.
#[cfg(test)]
pub(crate) fn default_choice_fixture() -> newt_core::test_guard::GlobalSettingsGuard {
    let guard = newt_core::test_guard::GlobalSettingsGuard::acquire();
    newt_core::process_env::set_var("NEWT_DIALOG_LAYOUT", "auto");
    newt_core::process_env::set_var("NEWT_DIALOG_STYLE", "menu");
    guard
}

#[cfg(test)]
mod tests;

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:27 EST | Date: 2026-12-27
