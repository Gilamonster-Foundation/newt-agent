//! Session state for the Unix presenter. This layer retains only preamble
//! rows already approved for display and never writes them to a conversation.
#[cfg(feature = "live-spill")]
mod actions;
#[cfg(feature = "live-spill")]
pub(super) use actions::{Detail, Disclosure};
#[cfg(all(test, feature = "live-spill"))]
mod actions_test;
mod banner;
mod inline;
mod inspect;
mod layout;
#[cfg(test)]
mod layout_test;
pub(super) mod paint;
pub(crate) mod plan;
#[cfg(test)]
mod plan_test;
#[cfg(test)]
mod tests;

use super::ansi::{plain_cells, Row};
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use newt_core::ColorMode;
use newtui::{
    components::accordion::{Action, Item},
    interface::{
        runtime::{Effect, Entry, Extent, Inputs, Runtime},
        Address, Slot,
    },
    layout::{frame::Anchor, Rect},
    Key, Keymap,
};
use std::collections::VecDeque;

const START: &str = "startup";
const SOURCE: &str = "preamble";
const PLAN: &str = "plan";
const HISTORY: &str = "history";
const TRANSCRIPT: &str = "transcript";
const PROMPT: &str = "prompt";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Phase {
    Starting,
    Ready,
    Failed,
    Cancelled,
}

impl Phase {
    fn label(self, color: ColorMode) -> &'static str {
        match self {
            Self::Starting => "Starting session",
            Self::Ready if color.is_mono() => "Initialization - Session ready",
            Self::Ready => "Initialization · Session ready",
            Self::Failed => "Startup failed",
            Self::Cancelled => "Startup cancelled",
        }
    }
}

/// Messages from the session thread, over the existing surface channel.
#[derive(Debug)]
pub(crate) enum Signal {
    Plan(plan::Reader),
    ProposedPlan(u64),
    ApprovedPlan(u64),
    Configure {
        sticky: bool,
        header: newt_core::config::HeaderSize,
        percent: u8,
        preview: u16,
        color: ColorMode,
    },
    Finish(Phase),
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
        let width = usize::from(width.saturating_sub(3)).max(1);
        for line in &self.lines {
            for (_, part) in crate::rich_input::geometry::wrap_segments(line, width, width) {
                let len = part.len();
                self.rows.push((start, part));
                start += len;
            }
            start += 1;
        }
    }
}

pub(super) struct Session {
    brand: banner::Brand,
    header: newt_core::config::HeaderSize,
    /// Rows a window hosted in the body asks for; 0 without one.
    hosted: u16,
    /// What the operator was reading when a blocking window opened, and the
    /// frame a small terminal had suspended then.
    before_window: Option<(Runtime, Option<newtui::interface::Bound>)>,
    ui: Runtime,
    focus_keys: Keymap<KeyCode, &'static str>,
    layout_path: Option<std::path::PathBuf>,
    suspended_frame: Option<newtui::interface::Bound>,
    inputs: Inputs,
    phase: Phase,
    preamble: Preamble,
    plan: plan::Plan,
    #[cfg(feature = "live-spill")]
    actions: actions::Actions,
    #[cfg(feature = "live-spill")]
    pressed: Option<(u16, u16, String)>,
    color: ColorMode,
    committed: bool,
    height: u16,
}

impl Session {
    pub(super) fn new(color: bool) -> Self {
        // Host shortcuts and their labels share one map. Layout files
        // cannot intercept a key meant for the editor.
        let mut focus_keys = Keymap::new();
        focus_keys.bind(KeyCode::F(6), HISTORY);
        focus_keys.bind(KeyCode::F(7), PLAN);
        focus_keys.bind(KeyCode::F(8), TRANSCRIPT);
        Self {
            brand: banner::Brand::load(),
            header: Default::default(),
            hosted: 0,
            before_window: None,
            ui: Runtime::new(layout::BUILTIN.clone(), PROMPT),
            focus_keys,
            layout_path: None,
            suspended_frame: None,
            inputs: Inputs::default(),
            phase: Phase::Starting,
            preamble: Preamble::default(),
            plan: plan::Plan::default(),
            #[cfg(feature = "live-spill")]
            actions: actions::Actions::default(),
            #[cfg(feature = "live-spill")]
            pressed: None,
            // No color still allows Unicode. Only an explicit monochrome
            // setting on Configure requests ASCII controls.
            color: if color {
                ColorMode::Auto
            } else {
                ColorMode::Never
            },
            committed: false,
            height: 1,
        }
    }

    pub(super) fn signal(&mut self, signal: Signal) {
        match signal {
            Signal::Plan(read) => self.plan.read = Some(read),
            Signal::ProposedPlan(mount) => self.plan.pending = Some(mount),
            Signal::ApprovedPlan(mount) => {
                if self.plan.pending == Some(mount) {
                    self.plan.pending = None;
                }
            }
            Signal::Configure {
                sticky,
                header,
                percent,
                preview,
                color,
            } => {
                self.color = color;
                self.header = header;
                self.configure(sticky, percent, preview);
            }
            Signal::Finish(phase) => {
                self.transition(phase);
            }
        }
    }

    pub(super) fn starting(&self) -> bool {
        self.phase == Phase::Starting
    }

    /// The same sanitized rows as the progress panel, held for review.
    pub(super) fn pending_plan(&self) -> Option<&[String]> {
        (self.plan.pending.is_some() && !self.plan.rows.is_empty())
            .then_some(self.plan.rows.as_slice())
    }

    /// A blocking window has the keys. Until it closes the frame is laid out
    /// as at the prompt, so the newest output is in view.
    pub(super) fn window_opened(&mut self) {
        if self.inspecting() {
            self.before_window = Some((self.ui.clone(), self.suspended_frame.clone()));
            self.ui.enter(PROMPT);
        }
    }

    /// The operator is back in the history or the plan, as they left it.
    pub(super) fn window_closed(&mut self) {
        #[cfg(feature = "live-spill")]
        self.return_command();
        if let Some(view) = self.before_window.take() {
            (self.ui, self.suspended_frame) = view;
        }
    }

    /// Host a window that asks for `rows` of the body; 0 gives them back.
    #[cfg(feature = "live-spill")]
    pub(super) fn host(&mut self, rows: u16) {
        self.hosted = rows;
    }

    pub(super) fn hosting(&self) -> bool {
        self.hosted > 0
    }

    /// The hosted window's rows: the last ones of the body that ends at `end`.
    pub(super) fn lent(&self, end: u16) -> u16 {
        self.hosted.min(end.saturating_sub(self.top_rows()))
    }

    pub(super) fn transcript_hint(&self) -> Option<String> {
        self.focus_keys
            .keys_for(&TRANSCRIPT)
            .next()
            .map(|key| key.to_string())
    }

    pub(super) fn transcript_key(&self, code: KeyCode) -> bool {
        self.focus_keys.get(&code) == Some(&TRANSCRIPT)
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
    /// MCP setup also ends an interruptible turn. Keep capturing its output
    /// until the session reports readiness, cancellation or a disconnect.
    pub(super) fn finished_lines(&mut self) -> Vec<String> {
        if self.starting() {
            return Vec::new();
        }
        let mut lines = Vec::new();
        let first = !self.committed;
        if first {
            self.committed = true;
            if self.phase == Phase::Ready && !self.preamble.lines.is_empty() {
                lines.push(format!(
                    "{} {}",
                    paint::collapsed(self.color),
                    self.phase.label(self.color)
                ));
            } else {
                lines.push(self.phase.label(self.color).into());
                lines.extend(self.preamble.lines.iter().cloned());
            }
        }
        // A turn can finish before the next layout pass. Observe its final
        // step here too, then let the normal transcript writer own the rows.
        self.measure_plan();
        for (summary, rows) in self.plan.finished.drain(..) {
            #[cfg(feature = "live-spill")]
            if self
                .actions
                .log
                .as_ref()
                .is_some_and(|log| log.completed_plan(&summary, &rows))
            {
                continue;
            }
            // No archive or no free history slot. Keep the plain checklist.
            lines.push(summary);
            lines.extend(rows);
        }
        #[cfg(feature = "live-spill")]
        self.actions.publish(
            self.preamble.width.unwrap_or(80),
            self.preview_rows(),
            self.pinned(),
            self.color,
            &mut lines,
        );
        #[cfg(feature = "live-spill")]
        if first && self.phase == Phase::Ready && !self.preamble.lines.is_empty() {
            self.actions
                .disclosures
                .push((0, Disclosure::Initialization));
        }
        lines
    }

    #[cfg(feature = "live-spill")]
    pub(super) fn take_disclosures(&mut self) -> Vec<(usize, Disclosure)> {
        std::mem::take(&mut self.actions.disclosures)
    }

    #[cfg(feature = "live-spill")]
    pub(super) fn take_documents(&mut self) -> Vec<super::documents::Published> {
        std::mem::take(&mut self.actions.documents)
    }

    pub(super) fn inspecting(&self) -> bool {
        matches!(self.ui.focused(), Some(HISTORY | PLAN))
    }

    /// A plan opened from the prompt stays inline. When the reader has
    /// scrolled back in history, keep that view while they inspect the plan.
    pub(super) fn reading_history(&self) -> bool {
        self.ui.focused() == Some(HISTORY)
            || (self.ui.focused() == Some(PLAN)
                && self.ui.list(HISTORY).is_some_and(|l| !l.following()))
    }

    pub(super) fn plan_rows(&self) -> u16 {
        self.ui
            .region(PLAN)
            .map_or(0, |p| p.region.rows.len() as u16)
    }

    pub(super) fn plan_ready(&self) -> bool {
        !self.starting() && !self.plan.finished.is_empty()
    }

    fn measure_plan(&mut self) {
        let steps = self.inputs.entries.entry("steps".into()).or_default();
        if self.plan.measure(steps) && self.ui.focused() == Some(PLAN) {
            self.ui.back();
        }
    }

    /// The mounted editor still handles its full native event vocabulary.
    /// While disabled or inspecting, no key or paste can reach its queue.
    pub(super) fn intercept(&mut self, event: &Event) -> bool {
        let Event::Key(event) = event else {
            return matches!(event, Event::Paste(_))
                && (self.phase != Phase::Ready || self.inspecting());
        };
        let ctrl = event.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl
            && (event.code == KeyCode::Char('c')
                || (self.starting() && event.code == KeyCode::Char('d')))
        {
            return false;
        }
        if event.kind != KeyEventKind::Press {
            return self.inspecting() || self.phase != Phase::Ready;
        }
        if let Some(&id) = self.focus_keys.get(&event.code) {
            if id == TRANSCRIPT {
                // The transcript is a pager request, not a focusable pane.
                return self.inspecting() || self.phase != Phase::Ready;
            }
            if self.ui.focused() == Some(id) {
                self.ui.back();
            } else if self.ui.enter(id)
                && self.ui.list(id).is_some_and(|list| match id {
                    HISTORY => list.following(),
                    _ => list.selected_id().is_none(),
                })
            {
                // Start on the newest live action or a replacement plan,
                // preserving any position the reader already chose.
                self.inspect(Key::End);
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
            self.inspect(key);
            return true;
        }
        self.phase != Phase::Ready && event.code != KeyCode::Esc
    }

    /// The footer's height. A hosted window that does not fit under the whole
    /// header takes all but one of its rows, before it is itself cut short.
    pub(super) fn measure(&mut self, cols: u16, rows: u16, editor: u16) -> u16 {
        let footer = self.lay_out(cols, rows, editor, false);
        if rows.saturating_sub(footer + self.top_rows()) >= self.hosted {
            return footer;
        }
        self.lay_out(cols, rows, editor, true)
    }

    fn lay_out(&mut self, cols: u16, rows: u16, editor: u16, folded: bool) -> u16 {
        self.fit_header(cols, rows);
        let editor = editor.min((rows / 2).max(3)).min(rows);
        self.preamble.wrap(cols);
        self.measure_plan();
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
        let startup = Item::new(START, self.phase.label(self.color), &status)
            .active(self.starting())
            .detail(SOURCE, count);
        // Reopen the startup art with its messages, even after a
        // scroll-away header has given its place to the transcript.
        let initialization = self.committed
            && self.reading_history()
            && self.ui.list(HISTORY).is_some_and(|l| {
                l.selected_id() == Some(START) && l.reading(START).is_some_and(|r| r.expanded)
            });
        let banner = if folded {
            1
        } else {
            self.brand.height(cols, rows, self.header)
        };
        let pinned = self.pinned();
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
            if !pinned && self.committed && !initialization {
                Anchor::Body(0)
            } else if self.phase == Phase::Starting && (banner < 8 || !pinned) {
                Anchor::Tail
            } else {
                // Transcript rows scroll independently below a fixed header.
                Anchor::Flow(0)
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
        self.height = if self.starting() || self.reading_history() {
            rows
        } else {
            self.inline(ratatui::layout::Rect::new(0, 0, cols, rows))
                .height()
        };
        self.height
    }
}

/// MCP connection tracking ends a turn before the chat loop signals readiness.
/// Publishing at that boundary used to freeze the disabled editor in Failed.
#[test]
fn publishing_during_setup_does_not_finish_the_session() {
    let mut session = Session::new(false);
    let enter = Event::Key(KeyCode::Enter.into());
    assert!(session.capture(&[b"connecting".to_vec()]));
    assert!(session.finished_lines().is_empty());
    assert!(session.capture(&[b"1 skipped".to_vec()]));
    assert!(session.intercept(&enter));
    assert!(session.transition(Phase::Ready));
    assert!(!session.intercept(&enter));
    assert_eq!(
        session.finished_lines(),
        ["▶ Initialization · Session ready"]
    );
    assert!(session.finished_lines().is_empty());
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 07:53 EST | Date: 2026-12-26
