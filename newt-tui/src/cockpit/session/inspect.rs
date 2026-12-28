//! Session focus and pointer translation. The top of the editor block
//! moves when a transcript line is committed or a status row appears.
use super::{Action, Effect, Key, Session, HISTORY, PLAN, START};
#[cfg(feature = "live-spill")]
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use newtui::components::fold_list::FoldRow;

impl Session {
    /// A committed startup summary, past decision or prompt too close to
    /// the top to unfold in place opens its own accordion occurrence.
    #[cfg(feature = "live-spill")]
    pub(in crate::cockpit) fn expand_entry(&mut self, entry: &super::Disclosure) {
        let Some(index) = self.ui.list(HISTORY).and_then(|l| {
            l.items()
                .iter()
                .position(|item| item.id == entry.occurrence())
        }) else {
            return;
        };
        if self.ui.enter(HISTORY) {
            self.ui
                .list_command(newtui::components::accordion::Command::Select(index));
            if self.ui.list(HISTORY).and_then(|l| l.selected_id()) == Some(entry.occurrence()) {
                self.inspect(Key::Right);
            }
        }
    }

    /// A click on the mounted input returns directly from the plan or
    /// history. Leave both reading positions and their folds untouched.
    #[cfg(feature = "live-spill")]
    pub(in crate::cockpit) fn focus_prompt(&mut self) -> bool {
        self.phase == super::Phase::Ready && self.ui.visit(super::PROMPT)
    }

    #[cfg(feature = "live-spill")]
    pub(in crate::cockpit) fn set_history(
        &mut self,
        log: std::sync::Arc<crate::session_history::History>,
    ) {
        self.actions.log = Some(log);
    }

    /// Only the history reader may replay a committed row. Its reading
    /// position can outlive the reader when Esc returns to the editor.
    pub(super) fn skipped(&self) -> usize {
        let Some(list) = self.ui.list(HISTORY) else {
            return 0;
        };
        if self.reading_history() {
            return 0;
        }
        list.layout()
            .iter()
            .take_while(|row| {
                let item = match row {
                    FoldRow::Header { item, .. }
                    | FoldRow::Body { item, .. }
                    | FoldRow::Hint { item, .. } => *item,
                };
                if item == 0 {
                    return self.committed;
                }
                #[cfg(feature = "live-spill")]
                {
                    self.actions.committed(item)
                }
                #[cfg(not(feature = "live-spill"))]
                {
                    false
                }
            })
            .count()
    }

    pub(super) fn inspect(&mut self, key: Key) {
        if self.ui.focused() == Some(PLAN) {
            self.ui.dispatch(key);
            return;
        }
        if key == Key::Home {
            // BackTab moves between occurrences even with open detail.
            let count = self.ui.list(HISTORY).map_or(0, |l| l.items().len());
            for _ in 0..count {
                if self.ui.list(HISTORY).and_then(|l| l.selected_id()) == Some(START) {
                    break;
                }
                self.ui.dispatch(Key::BackTab);
            }
            return;
        }
        let effect = self.ui.dispatch(key).effect;
        self.observe(effect);
    }

    fn observe(&mut self, effect: Effect) {
        let Effect::List(action) = effect else { return };
        let Some(list) = self.ui.list(HISTORY) else {
            return;
        };
        let Some(id) = list.selected_id() else {
            return;
        };
        let top = match action {
            #[cfg(feature = "live-spill")]
            Action::Expansion { open: true, .. } if id != START => {
                self.actions.reopen(id);
                return;
            }
            Action::Following => None,
            Action::Scrolled(row) => list.reading(id).is_some_and(|r| !r.tail).then_some(row),
            Action::Expansion { open: true, .. }
                if id == START && !self.starting() && self.preamble.anchor.is_none() =>
            {
                Some(0)
            }
            _ => return,
        };
        if id == START {
            self.preamble.anchor = top.and_then(|i| self.preamble.rows.get(i).map(|r| r.0));
        } else {
            #[cfg(feature = "live-spill")]
            self.actions.remember(id, top);
        }
    }

    #[cfg(feature = "live-spill")]
    fn hit(&self, mouse: MouseEvent, view: ratatui::layout::Rect) -> Option<(String, u16)> {
        let inline = self.inline(view);
        let (target, area, skipped) = [
            (PLAN, inline.plan, 0),
            (HISTORY, inline.history, inline.skipped),
        ]
        .into_iter()
        .find(|(_, area, _)| area.contains((mouse.column, mouse.row).into()))?;
        let index = skipped + usize::from(mouse.row - area.y);
        let list = self.ui.list(target)?;
        let item = match *list.layout().get(index)? {
            FoldRow::Header { item, .. } if list.can_toggle(&list.items()[item].id) => item,
            FoldRow::Body { item, line, .. }
                if list
                    .entry_window(&list.items()[item].id)
                    .and_then(|w| w.disclosure(0, 0, |_| 0))
                    .is_some_and(|d| d.row == line) =>
            {
                item
            }
            _ => return None,
        };
        let y = self
            .ui
            .region(target)?
            .region
            .area
            .y
            .checked_add(u16::try_from(index).ok()?)?;
        Some((list.items().get(item)?.id.clone(), y))
    }

    /// Use the same visible source rows as paint. Never copy a clipped
    /// header, a disclosure control, or any of the draft underneath.
    #[cfg(feature = "live-spill")]
    pub(in crate::cockpit) fn inspection_rows(
        &self,
        view: ratatui::layout::Rect,
        mut emit: impl FnMut(u16, crate::cockpit::prompt::PromptRow, bool),
    ) {
        use crate::cockpit::{ansi::Join, prompt::PromptRow};
        let inline = self.inline(view);
        let list = self.ui.list(HISTORY).expect("bound history");
        for (y, row) in (inline.history.y..inline.history.bottom())
            .zip(list.layout().into_iter().skip(inline.skipped))
        {
            let FoldRow::Body { item, line, .. } = row else {
                continue;
            };
            if item == 0 {
                let Some((start, text)) = self.preamble.rows.get(line) else {
                    continue;
                };
                let adjacent = line > 0 && {
                    let (prev, part) = &self.preamble.rows[line - 1];
                    prev + part.len() == *start
                };
                emit(
                    y,
                    PromptRow {
                        first: false,
                        color: self.color,
                        text: text.clone(),
                        join: if adjacent {
                            Join::Adjacent
                        } else {
                            Join::Newline
                        },
                    },
                    false,
                );
            } else if let Some((block, voice, false)) =
                self.actions.block(item, line, list, self.color)
            {
                emit(
                    y,
                    block,
                    voice == Some(crate::session_history::Voice::Human),
                );
            }
        }
    }

    /// Keyboard navigation may move to the next header at a boundary.
    /// Wheel ticks over a scrollable body stay with that occurrence.
    #[cfg(feature = "live-spill")]
    fn wheel(&mut self, mouse: MouseEvent, view: ratatui::layout::Rect) {
        use newtui::components::accordion::Command;
        let up = crate::reading::wheel(mouse.kind) == Some(-1);
        let inline = self.inline(view);
        if self.reading_history() && inline.history.contains((mouse.column, mouse.row).into()) {
            let row = inline.skipped + usize::from(mouse.row - inline.history.y);
            let list = self.ui.list(HISTORY).expect("bound history");
            if let Some(&FoldRow::Body { item, .. }) = list.layout().get(row) {
                let id = &list.items()[item].id;
                if let Some(window) = list.entry_window(id) {
                    if window.hidden_before() + window.hidden_after() > 0 {
                        if (up && window.hidden_before() == 0)
                            || (!up && window.hidden_after() == 0)
                            || window.disclosure(0, 0, |_| 0).is_some()
                        {
                            return;
                        }
                        if list.selected_id() != Some(id) {
                            self.ui.list_command(Command::Select(item));
                        }
                    }
                }
            }
        }
        self.inspect(if up { Key::Up } else { Key::Down });
    }

    /// A press that turns into a drag, or whose item moves during a
    /// refresh, cannot toggle the action that subsequently takes its place.
    #[cfg(feature = "live-spill")]
    pub(in crate::cockpit) fn pointer(
        &mut self,
        mouse: MouseEvent,
        view: ratatui::layout::Rect,
    ) -> bool {
        match mouse.kind {
            // The focused accordion owns navigation. Falling through here
            // would release mouse reporting on the first upward tick.
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown if self.inspecting() => {
                self.wheel(mouse, view);
                true
            }
            MouseEventKind::Down(MouseButton::Left) => {
                self.pressed = self
                    .hit(mouse, view)
                    .map(|(id, _)| (mouse.column, mouse.row, id));
                self.pressed.is_some()
            }
            MouseEventKind::Drag(MouseButton::Left) if self.pressed.is_some() => {
                self.pressed = None;
                true
            }
            MouseEventKind::Up(MouseButton::Left) => {
                let Some((x, y, expected)) = self.pressed.take() else {
                    return false;
                };
                if (x, y) == (mouse.column, mouse.row) {
                    if let Some((id, row)) = self.hit(mouse, view) {
                        if id == expected {
                            let effect = self.ui.click(x - view.x, row).effect;
                            if self.ui.focused() == Some(HISTORY) {
                                // Closing a past decision with the mouse ends
                                // its read-only visit. F6 navigation and active
                                // tool windows retain their normal focus.
                                if matches!(&effect, Effect::List(Action::Expansion {open:false,id}) if self.actions.decision(id))
                                {
                                    self.focus_prompt();
                                } else {
                                    self.observe(effect);
                                }
                            }
                        }
                    }
                }
                true
            }
            _ => false,
        }
    }
}

/// Returning to the prompt by pointer must respect the same readiness
/// boundary as typing, even with history open during a slow startup.
#[cfg(all(test, feature = "live-spill"))]
#[test]
fn clicks_cannot_focus_the_prompt_before_readiness() {
    use super::{Phase, PROMPT};
    for phase in [Phase::Ready, Phase::Failed, Phase::Cancelled] {
        let mut s = Session::new(true);
        s.measure(80, 24, 3);
        assert!(s.ui.enter(HISTORY));
        assert!(!s.focus_prompt());
        assert!(s.inspecting());
        assert!(s.transition(phase));
        s.measure(80, 24, 3);
        assert_eq!(s.focus_prompt(), phase == Phase::Ready);
        assert_eq!(s.ui.focused() == Some(PROMPT), phase == Phase::Ready);
    }
}
