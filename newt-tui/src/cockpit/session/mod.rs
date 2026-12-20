//! Session state for the Unix presenter. This layer retains only preamble
//! rows already approved for display and never writes them to a conversation.
#[cfg(feature = "live-spill")]
mod actions;
#[cfg(all(test, feature = "live-spill"))]
mod actions_test;
mod inspect;
mod paint;
pub(crate) mod plan;
#[cfg(test)]
mod plan_test;
#[cfg(test)]
mod tests;

use super::ansi::{plain_cells, wrap_row, Row};
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use newt_core::ColorMode;
use newtui::{
    components::accordion::{Action, Item},
    interface::{
        runtime::{Effect, Entry, Extent, Inputs, Runtime},
        Address, Bindings, Definition, Node, Pin, Policy, Role, Slot, Source,
    },
    layout::{frame::Anchor, Rect},
    Key,
};
use std::collections::VecDeque;

const START: &str = "startup";
const SOURCE: &str = "preamble";
const PLAN: &str = "plan";
const HISTORY: &str = "history";
const PROMPT: &str = "prompt";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Phase {
    Starting,
    Ready,
    Failed,
    Cancelled,
}

impl Phase {
    fn label(self) -> &'static str {
        match self {
            Self::Starting => "Starting session",
            Self::Ready => "Session ready",
            Self::Failed => "Startup failed",
            Self::Cancelled => "Startup cancelled",
        }
    }
}

/// Messages from the session thread, over the existing surface channel.
#[derive(Debug)]
pub(crate) enum Signal {
    Plan(plan::Reader),
    Configure {
        sticky: bool,
        percent: u8,
        preview: u16,
        color: ColorMode,
    },
    Finish(Phase),
}

fn layout(sticky: bool, percent: u8, preview: u16) -> newtui::interface::Bound {
    let pin = if sticky { Pin::OnReach } else { Pin::Scroll };
    let policy = Policy {
        window_percent: percent.clamp(1, 100),
        preview_rows: preview,
        ..Policy::default()
    };
    Definition::new(Node::frame(
        "session",
        [
            Node::status("banner", "status", pin)
                .at(Slot::Header)
                .style(Role::Status),
            Node::accordion(HISTORY, "events", policy).at(Slot::Body),
            Node::accordion(
                PLAN,
                "steps",
                Policy {
                    window_percent: 30,
                    hide_when_empty: true,
                    ..Policy::default()
                },
            )
            .at(Slot::AboveInput),
            Node::gated_input(PROMPT, "draft", u16::MAX, "ready")
                .at(Slot::Footer)
                .style(Role::Input),
        ],
    ))
    .bind(&Bindings::from([
        ("status", Source::Status),
        ("events", Source::Entries),
        ("steps", Source::Entries),
        ("draft", Source::Editor),
        ("ready", Source::Flag),
    ]))
    .expect("built-in session bindings")
}

#[derive(Default)]
struct Preamble {
    lines: VecDeque<String>,
    omitted: usize,
    rows: Vec<(usize, String)>,
    width: Option<u16>,
    // Set by the reader only. A wide reflow may display an earlier
    // row without changing the byte we want to return to.
    anchor: Option<usize>,
}
impl Preamble {
    fn append(&mut self, lines: &[Row]) {
        for line in lines {
            let text: String = plain_cells(line)
                .into_iter()
                .map(|(c, _)| c)
                .filter(|c| !c.is_control())
                .take(4096)
                .collect();
            if text.trim().is_empty() {
                continue;
            }
            if self.lines.len() == super::presenter::TAIL_ROWS {
                if let Some(old) = self.lines.pop_front() {
                    self.omitted += old.len() + 1;
                }
            }
            self.lines.push_back(text);
            self.width = None;
        }
    }

    fn wrap(&mut self, width: u16) {
        if self.width == Some(width) {
            return;
        }
        self.width = Some(width);
        self.rows.clear();
        let mut start = self.omitted;
        for line in &self.lines {
            for bytes in wrap_row(line.as_bytes(), usize::from(width.saturating_sub(3))) {
                let len = bytes.len();
                self.rows
                    .push((start, String::from_utf8_lossy(&bytes).into_owned()));
                start += len;
            }
            start += 1;
        }
    }
}

pub(super) struct Session {
    ui: Runtime,
    inputs: Inputs,
    phase: Phase,
    preamble: Preamble,
    plan: plan::Plan,
    #[cfg(feature = "live-spill")]
    actions: actions::Actions,
    #[cfg(feature = "live-spill")]
    preview: u16,
    #[cfg(feature = "live-spill")]
    pressed: Option<(u16, u16, String)>,
    color: ColorMode,
    committed: bool,
    editor_rows: u16,
    height: u16,
}

impl Session {
    pub(super) fn new(color: bool) -> Self {
        Self {
            ui: Runtime::new(layout(true, 40, 3), PROMPT),
            inputs: Inputs::default(),
            phase: Phase::Starting,
            preamble: Preamble::default(),
            plan: plan::Plan::default(),
            #[cfg(feature = "live-spill")]
            actions: actions::Actions::default(),
            #[cfg(feature = "live-spill")]
            preview: 3,
            #[cfg(feature = "live-spill")]
            pressed: None,
            color: if color {
                ColorMode::Auto
            } else {
                ColorMode::Mono
            },
            committed: false,
            editor_rows: 1,
            height: 1,
        }
    }

    pub(super) fn signal(&mut self, signal: Signal) {
        match signal {
            Signal::Plan(read) => self.plan.read = Some(read),
            Signal::Configure {
                sticky,
                percent,
                preview,
                color,
            } => {
                self.color = color;
                #[cfg(feature = "live-spill")]
                {
                    self.preview = preview;
                }
                self.ui
                    .reconcile(
                        layout(sticky, percent, preview),
                        &self.inputs,
                        Rect::default(),
                    )
                    .expect("unique startup occurrence");
            }
            Signal::Finish(phase) => {
                self.transition(phase);
            }
        }
    }

    pub(super) fn starting(&self) -> bool {
        self.phase == Phase::Starting
    }

    pub(super) fn transition(&mut self, phase: Phase) -> bool {
        if !self.starting() || phase == Phase::Starting {
            return false;
        }
        self.phase = phase;
        true
    }

    pub(super) fn capture(&mut self, rows: &[Row]) -> bool {
        if !self.starting() {
            return false;
        }
        self.preamble.append(rows);
        true
    }

    /// Publish one summary when the first subsequent output displaces it.
    /// Before readiness a disconnect means failure, never implicit success.
    pub(super) fn finished_lines(&mut self) -> Vec<String> {
        let mut lines = Vec::new();
        if !self.committed {
            self.committed = true;
            self.transition(Phase::Failed);
            lines.push(self.phase.label().into());
            if self.phase != Phase::Ready {
                lines.extend(self.preamble.lines.iter().cloned());
            }
        }
        #[cfg(feature = "live-spill")]
        self.actions
            .publish(self.preamble.width.unwrap_or(80), self.preview, &mut lines);
        lines
    }

    pub(super) fn inspecting(&self) -> bool {
        matches!(self.ui.focused(), Some(HISTORY | PLAN))
    }

    /// The mounted editor still handles its full native event vocabulary.
    /// While disabled or inspecting, no key or paste can reach its queue.
    pub(super) fn intercept(&mut self, event: &Event) -> bool {
        let Event::Key(event) = event else {
            return matches!(event, Event::Paste(_))
                && (self.phase != Phase::Ready || self.inspecting());
        };
        let ctrl = event.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && event.code == KeyCode::Char('c') {
            return false;
        }
        if event.kind != KeyEventKind::Press {
            return self.inspecting() || self.phase != Phase::Ready;
        }
        if event.code == KeyCode::F(7) {
            if self.ui.focused() == Some(PLAN) {
                self.ui.back();
            } else if self.ui.enter(PLAN)
                && self
                    .ui
                    .list(PLAN)
                    .is_some_and(|l| l.selected_id().is_none())
            {
                // A replaced list drops its old selection. Select the new
                // plan on entry so the very first Left or Enter works.
                self.ui.dispatch(Key::End);
            }
            return true;
        }
        if event.code == KeyCode::F(6) {
            if self.ui.focused() == Some(HISTORY) {
                self.ui.back();
            } else if self.ui.enter(HISTORY) && self.ui.list(HISTORY).is_some_and(|l| l.following())
            {
                // Following the tail and keyboard selection are independent.
                // F6 starts on the newest live action unless the reader
                // already chose a position to keep.
                self.inspect(Key::End);
            }
            return true;
        }
        if self.inspecting() {
            if self.ui.focused() == Some(PLAN) && event.code == KeyCode::Delete {
                if self
                    .plan
                    .dismiss(self.inputs.entries.entry("steps".into()).or_default())
                {
                    self.ui.back();
                }
                return true;
            }
            let key = match event.code {
                KeyCode::BackTab => Key::BackTab,
                KeyCode::End => Key::End,
                KeyCode::Home => Key::Home,
                KeyCode::PageUp => Key::PageUp,
                KeyCode::PageDown => Key::PageDown,
                code => crate::panel::key_from_event(code, ctrl),
            };
            self.inspect(key);
            return true;
        }
        self.phase != Phase::Ready && event.code != KeyCode::Esc
    }

    pub(super) fn measure(&mut self, cols: u16, rows: u16, editor: u16) -> u16 {
        let editor = editor.min((rows / 2).max(3)).min(rows);
        self.preamble.wrap(cols);
        let steps = self.inputs.entries.entry("steps".into()).or_default();
        if self.plan.measure(steps) && self.ui.focused() == Some(PLAN) {
            self.ui.back();
        }
        let count = self.preamble.rows.len();
        let status = format!(
            "{} {}{}",
            count,
            if count == 1 { "line" } else { "lines" },
            if self.preamble.omitted > 0 {
                " (truncated)"
            } else {
                ""
            }
        );
        let startup = Item::new(START, self.phase.label(), &status)
            .active(self.starting())
            .detail(SOURCE, count);
        let banner = if cols >= 30 && rows >= 10 { 3 } else { 1 };
        let metrics = &mut self.inputs.metrics;
        metrics
            .sizes
            .insert("draft".into(), Extent::rows(editor.into()));
        metrics.sizes.insert("status".into(), Extent::rows(banner));
        metrics
            .flags
            .insert("ready".into(), self.phase == Phase::Ready);
        metrics.anchors.insert(
            "session".into(),
            if self.phase == Phase::Starting || self.committed {
                Anchor::Tail
            } else {
                Anchor::Body(0)
            },
        );
        let events = self.inputs.entries.entry("events".into()).or_default();
        events.clear();
        events.push(Entry::Activity(startup));
        #[cfg(feature = "live-spill")]
        self.actions.extend(events, &self.ui, cols);
        self.ui
            .refresh(
                &self.inputs,
                Rect {
                    width: cols,
                    height: rows,
                    ..Rect::default()
                },
            )
            .expect("unique startup occurrence");
        if let Some(byte) = self.preamble.anchor {
            let row = self
                .preamble
                .rows
                .partition_point(|(start, _)| *start <= byte)
                .saturating_sub(1);
            self.ui
                .restore_row(&Address::node(HISTORY).occurrence(START), SOURCE, row);
        }
        #[cfg(feature = "live-spill")]
        self.actions.restore(&mut self.ui);
        self.editor_rows = self.region_height(PROMPT);
        let visible = self.region_height("banner")
            + self.history_rows()
            + self.region_height(PLAN)
            + self.editor_rows;
        self.height = if self.starting() {
            rows
        } else {
            visible.min(rows)
        };
        self.height
    }

    fn history_rows(&self) -> u16 {
        self.ui.region(HISTORY).map_or(0, |p| {
            p.region.rows.len().saturating_sub(self.skipped()) as u16
        })
    }

    fn region_height(&self, node: &str) -> u16 {
        self.ui.region(node).map_or(0, |p| p.region.area.height)
    }
}
