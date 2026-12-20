//! Session focus and pointer translation. The top of the editor block
//! moves when a transcript line is committed or a status row appears.
use super::{Action, Effect, Key, Session, HISTORY, PLAN, START};
#[cfg(feature = "live-spill")]
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use newtui::components::fold_list::FoldRow;

impl Session {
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

    /// The editor need not repeat the prefix already committed to the
    /// terminal. While detached, keep showing the selected history window.
    pub(super) fn skipped(&self) -> usize {
        let Some(list) = self.ui.list(HISTORY) else {
            return 0;
        };
        if self.ui.focused() == Some(HISTORY) || !list.following() {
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
        if !view.contains((mouse.column, mouse.row).into()) {
            return None;
        }
        let local = mouse.row.checked_sub(view.y)?;
        let editor_top = view.height.saturating_sub(self.editor_rows);
        if local >= editor_top {
            return None;
        }
        let start = editor_top.saturating_sub(self.region_height(PLAN));
        let (target, index) = if local >= start {
            (PLAN, usize::from(local - start))
        } else {
            let y = local.checked_sub(self.region_height("banner"))?;
            if y >= self.history_rows() {
                return None;
            }
            (HISTORY, self.skipped() + usize::from(y))
        };
        let list = self.ui.list(target)?;
        let item = match *list.layout().get(index)? {
            FoldRow::Header { item, .. } => item,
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

    /// A press that turns into a drag, or whose item moves during a
    /// refresh, cannot toggle the action that subsequently takes its place.
    #[cfg(feature = "live-spill")]
    pub(in crate::cockpit) fn pointer(
        &mut self,
        mouse: MouseEvent,
        view: ratatui::layout::Rect,
    ) -> bool {
        match mouse.kind {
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
                            let effect = self.ui.click(x, row).effect;
                            if self.ui.focused() == Some(HISTORY) {
                                self.observe(effect);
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
