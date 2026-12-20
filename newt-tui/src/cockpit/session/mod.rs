//! Session state for the Unix presenter. This layer retains only preamble
//! rows already approved for display and never writes them to a conversation.
mod paint;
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
#[derive(Debug, Clone, Copy)]
pub(crate) enum Signal {
    Configure {
        sticky: bool,
        percent: u8,
        color: ColorMode,
    },
    Finish(Phase),
}

fn layout(sticky: bool, percent: u8) -> newtui::interface::Bound {
    let pin = if sticky { Pin::OnReach } else { Pin::Scroll };
    let policy = Policy {
        window_percent: percent.clamp(1, 100),
        ..Policy::default()
    };
    Definition::new(Node::frame(
        "session",
        [
            Node::status("banner", "status", pin)
                .at(Slot::Header)
                .style(Role::Status),
            Node::accordion(HISTORY, "events", policy).at(Slot::Body),
            Node::gated_input(PROMPT, "draft", u16::MAX, "ready")
                .at(Slot::Footer)
                .style(Role::Input),
        ],
    ))
    .bind(&Bindings::from([
        ("status", Source::Status),
        ("events", Source::Entries),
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
    color: ColorMode,
    committed: bool,
    editor_rows: u16,
    height: u16,
}

impl Session {
    pub(super) fn new(color: bool) -> Self {
        Self {
            ui: Runtime::new(layout(true, 40), PROMPT),
            inputs: Inputs::default(),
            phase: Phase::Starting,
            preamble: Preamble::default(),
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
            Signal::Configure {
                sticky,
                percent,
                color,
            } => {
                self.color = color;
                self.ui
                    .reconcile(layout(sticky, percent), &self.inputs, Rect::default())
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
        if self.committed {
            return Vec::new();
        }
        self.committed = true;
        self.transition(Phase::Failed);
        let mut lines = vec![self.phase.label().into()];
        if self.phase != Phase::Ready {
            lines.extend(self.preamble.lines.iter().cloned());
        }
        lines
    }

    pub(super) fn inspecting(&self) -> bool {
        self.ui.focused() == Some(HISTORY)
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
        if event.code == KeyCode::F(6) {
            if self.inspecting() {
                self.ui.back();
            } else {
                self.ui.enter(HISTORY);
            }
            return true;
        }
        if self.inspecting() {
            let key = match event.code {
                KeyCode::BackTab => Key::BackTab,
                KeyCode::End => Key::End,
                KeyCode::Home => Key::Home,
                KeyCode::PageUp => Key::PageUp,
                KeyCode::PageDown => Key::PageDown,
                code => crate::panel::key_from_event(code, ctrl),
            };
            match self.ui.dispatch(key).effect {
                Effect::List(Action::Scrolled(row)) => {
                    self.preamble.anchor = self.preamble.rows.get(row).map(|r| r.0);
                }
                Effect::List(Action::Following) if self.starting() => self.preamble.anchor = None,
                _ => {}
            }
            return true;
        }
        self.phase != Phase::Ready && event.code != KeyCode::Esc
    }

    pub(super) fn measure(&mut self, cols: u16, rows: u16, editor: u16) -> u16 {
        self.preamble.wrap(cols);
        let count = self.preamble.rows.len();
        let status = format!(
            "{} lines{}",
            count,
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
            if self.phase == Phase::Starting {
                Anchor::Tail
            } else {
                Anchor::Body(0)
            },
        );
        self.inputs
            .entries
            .insert("events".into(), vec![Entry::Activity(startup)]);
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
        self.editor_rows = self.region_height(PROMPT);
        let visible = self.region_height("banner") + self.history_rows() + self.editor_rows;
        self.height = if self.starting() {
            rows
        } else {
            visible.min(rows)
        };
        self.height
    }

    fn history_rows(&self) -> u16 {
        if self.committed && !self.inspecting() {
            return 0;
        }
        self.ui
            .region(HISTORY)
            .map_or(0, |p| p.region.rows.len() as u16)
    }

    fn region_height(&self, node: &str) -> u16 {
        self.ui.region(node).map_or(0, |p| p.region.area.height)
    }
}
