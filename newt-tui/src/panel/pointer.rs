//! Translate the rows painted by a Screen back into its own navigation.
//! A click may focus a section of the settings panel. Other rows only move
//! the cursor, except for a click directly on a visible dial arrow.
use super::{Flow, Key, Screen};
use crate::modal::window::Pointer;
use crossterm::event::{MouseButton::Left, MouseEvent, MouseEventKind::*};
use newtui::interface::scrollbar::{Axis, Part, Scrollbar};
use ratatui::{layout::Rect, Frame};

#[cfg(test)]
mod tests;

pub(crate) struct Canvas<'a, 'b> {
    pub(crate) frame: &'a mut Frame<'b>,
    pub(crate) area: Rect,
    pub(crate) targets: &'a mut Targets,
    pub(crate) tabs: Option<super::Tabs>,
}

#[cfg(test)]
impl<'a, 'b> Canvas<'a, 'b> {
    pub(crate) fn full(frame: &'a mut Frame<'b>, targets: &'a mut Targets) -> Self {
        Self {
            area: frame.area(),
            frame,
            targets,
            tabs: None,
        }
    }
}

#[derive(Default)]
pub(crate) struct Targets {
    pub(super) tabs: Vec<(Rect, usize)>,
    pub(crate) preview: Option<usize>,
    body: Rect,
    selected: Option<usize>,
    top: usize,
    count: usize,
    arrows: Option<(u16, u16)>,
    bar: Option<Scrollbar>,
    notes: Vec<usize>,
}

impl Targets {
    /// A row or scrollbar press can transfer focus from the tabs. The
    /// section then owns movement, including the rest of a thumb drag.
    fn focus_preview(&self, screen: &mut dyn Screen) -> Flow {
        self.preview.map_or(Flow::Stay, |tab| screen.focus_tab(tab))
    }

    /// Headings and notices take space on screen but are not cursor stops.
    /// Register them in display order as the panel builds its rows.
    pub(crate) fn notes(&mut self, rows: std::ops::Range<usize>) {
        self.notes.extend(rows);
    }

    fn rank(&self, row: usize) -> usize {
        let preceding = self.notes.partition_point(|&note| note < row);
        let end = self.count.saturating_sub(self.notes.len() + 1);
        row.saturating_sub(preceding).min(end)
    }

    pub(crate) fn list(&mut self, body: Rect, count: usize, top: usize, selected: Option<usize>) {
        self.body = body;
        self.selected = selected;
        self.top = top;
        self.count = count;
    }

    /// Register the arrow cells only on rows that draw a dial.
    pub(crate) fn dial(&mut self, inset: u16, name: &str, value: &str) -> String {
        let left = usize::from(self.body.x + inset) + newt_core::tty::str_width(name);
        let right = left + 3 + newt_core::tty::str_width(value);
        if let (Ok(left), Ok(right)) = (left.try_into(), right.try_into()) {
            self.arrows = Some((left, right));
        }
        format!("‹ {value} ›")
    }

    pub(crate) fn gutter(&mut self, frame: &mut Frame) {
        let mut area = self.body;
        if area.is_empty() {
            return;
        }
        area.width = 1;
        self.bar = Scrollbar::new(
            Axis::Vertical,
            crate::modal::window::to_area(area),
            self.top,
            self.count.saturating_sub(area.height.into()),
            crate::modal::window::symbols(),
        );
        if let Some(bar) = self.bar {
            crate::modal::window::paint_bar(frame, bar);
        }
    }

    fn target(&self, x: u16, y: u16) -> Option<Target> {
        if let Some((_, index)) = self
            .tabs
            .iter()
            .find(|(rect, _)| rect.contains((x, y).into()))
        {
            return Some(Target::Tab(*index));
        }
        if self.selected.is_none() || !self.body.contains((x, y).into()) {
            return None;
        }
        let index = self.top + usize::from(y - self.body.y);
        if index >= self.count || self.notes.binary_search(&index).is_ok() {
            return None;
        }
        if self.selected == Some(index) {
            if let Some((left, right)) = self.arrows {
                if x == left {
                    return Some(Target::Arrow(index, Key::Left));
                }
                if x == right {
                    return Some(Target::Arrow(index, Key::Right));
                }
            }
        }
        Some(Target::Row(index))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Target {
    Tab(usize),
    Row(usize),
    Arrow(usize, Key),
}

#[derive(Default)]
pub(super) struct Mouse {
    held: Option<Target>,
    thumb: Option<Scrollbar>,
}

fn move_by(screen: &mut dyn Screen, delta: isize) -> Flow {
    let key = if delta < 0 { Key::Up } else { Key::Down };
    for _ in 0..delta.unsigned_abs() {
        if let closed @ Flow::Close(_) = screen.key(key) {
            return closed;
        }
    }
    Flow::Stay
}

impl Mouse {
    pub(super) fn handle(
        &mut self,
        screen: &mut dyn Screen,
        targets: &Targets,
        event: MouseEvent,
        pointer: Pointer,
    ) -> Flow {
        if pointer != Pointer::Body {
            *self = Self::default();
            return if pointer == Pointer::Close {
                screen.key(Key::Esc)
            } else {
                Flow::Stay
            };
        }
        let (x, y) = (event.column, event.row);
        // Tabs are clickable even over an empty or linked section.
        if targets.selected.is_none() && targets.tabs.is_empty() {
            *self = Self::default();
            return Flow::Stay;
        }
        let at = targets.selected.unwrap_or_default();
        let go = |to: usize| targets.rank(to) as isize - targets.rank(at) as isize;
        // In the backend chooser Down means "edit". A wheel or track click
        // at the end of a list must not turn into an unrelated command.
        let step = |delta: isize| {
            let last = targets.rank(targets.count);
            let at = targets.rank(at);
            at.saturating_add_signed(delta).min(last) as isize - at as isize
        };
        let scroll = |top: usize| {
            // ListCursor reveals the selection at the bottom of a scrolled view.
            if top == 0 {
                0
            } else {
                top + usize::from(targets.body.height.saturating_sub(1))
            }
        };
        match event.kind {
            ScrollUp | ScrollDown => {
                *self = Self::default();
                if targets.preview.is_some() {
                    return screen.key(if event.kind == ScrollUp {
                        Key::Up
                    } else {
                        Key::Down
                    });
                }
                if targets.selected.is_none() {
                    return Flow::Stay;
                }
                return move_by(screen, step(if event.kind == ScrollUp { -1 } else { 1 }));
            }
            Down(Left) => {
                *self = Self::default();
                if let Some(bar) = targets.bar.filter(|_| targets.selected.is_some()) {
                    if let Some(part) = bar.hit(x, y) {
                        if let closed @ Flow::Close(_) = targets.focus_preview(screen) {
                            return closed;
                        }
                        return match part {
                            Part::Thumb => {
                                self.thumb = Some(bar);
                                Flow::Stay
                            }
                            Part::Backward => move_by(screen, step(-1)),
                            Part::Forward => move_by(screen, step(1)),
                            Part::Track => move_by(screen, go(scroll(bar.seek(x, y)))),
                        };
                    }
                }
                self.held = targets.target(x, y);
            }
            Drag(Left) => {
                self.held = None;
                if let Some(bar) = self.thumb {
                    return move_by(screen, go(scroll(bar.drag_to(x, y))));
                }
            }
            Up(Left) => {
                self.thumb = None;
                if let Some(target) = self
                    .held
                    .take()
                    .filter(|t| Some(*t) == targets.target(x, y))
                {
                    return match target {
                        Target::Tab(index) => screen.focus_tab(index),
                        Target::Arrow(_, key) => screen.key(key),
                        Target::Row(index) => match targets.focus_preview(screen) {
                            Flow::Stay => move_by(screen, go(index)),
                            closed => closed,
                        },
                    };
                }
            }
            _ => {}
        }
        Flow::Stay
    }
}
