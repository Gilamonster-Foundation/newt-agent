//! A live call cannot write terminal bytes. The presentation worker feeds
//! the same decoder as the spill viewer. Freeze the final frame until the
//! dispatcher supplies the independent, authoritative result.
use super::{summary::Label, ActionOutcome, History, LiveOutputStream, ToolActivity};
use crate::spill_view::{SpillStream, SpillView};
use newt_core::agentic::LiveOutput;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex, MutexGuard,
};

pub(super) struct Call {
    history: Arc<History>,
    id: String,
    label: Label,
    stream: Arc<Stream>,
    closed: AtomicBool,
}

impl Call {
    pub(super) fn new(
        history: Arc<History>,
        id: String,
        label: Label,
        stream: Arc<Stream>,
    ) -> Self {
        Self {
            history,
            id,
            label,
            stream,
            closed: AtomicBool::new(false),
        }
    }
}

#[derive(Default)]
pub(super) struct Stream(Mutex<State>);

impl std::fmt::Debug for Stream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Stream").finish_non_exhaustive()
    }
}

#[derive(Default)]
struct State {
    generation: Option<u64>,
    accepting: bool,
    live: Option<SpillView>,
    cached: Option<Arc<[String]>>,
}

impl Stream {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub(super) fn snapshot(&self) -> (Arc<[String]>, usize) {
        let mut state = self.lock();
        let Some(view) = &state.live else {
            return (Arc::default(), 0);
        };
        let omitted = view.dropped_line_count();
        if let Some(lines) = &state.cached {
            return (lines.clone(), omitted);
        }
        let lines: Arc<[String]> = view
            .retained_display_lines()
            .into_iter()
            .map(|s| newt_core::redact_secrets(&s))
            .collect();
        state.cached = Some(lines.clone());
        (lines, omitted)
    }
}

impl LiveOutput for Call {
    fn activity_id(&self) -> Option<&str> {
        Some(&self.id)
    }

    fn start(&self, generation: u64) {
        let mut state = self.stream.lock();
        if self.closed.load(Ordering::Acquire) || state.generation.is_some_and(|n| generation <= n)
        {
            return;
        }
        *state = State {
            generation: Some(generation),
            accepting: true,
            live: Some(SpillView::with_limits(80, 1, 512, 4096)),
            cached: None,
        };
    }

    fn write(&self, generation: u64, stream: LiveOutputStream, chunk: &[u8]) {
        let mut state = self.stream.lock();
        if state.generation != Some(generation) || !state.accepting {
            return;
        }
        let channel = match stream {
            LiveOutputStream::Stdout => SpillStream::Stdout,
            LiveOutputStream::Stderr => SpillStream::Stderr,
        };
        if let Some(view) = &mut state.live {
            view.push_stream_bytes(channel, chunk);
        }
        state.cached = None;
    }

    fn finish(&self, generation: u64) {
        let mut state = self.stream.lock();
        if state.generation != Some(generation) || !state.accepting {
            return;
        }
        if let Some(view) = &mut state.live {
            view.finish();
        }
        state.accepting = false;
        state.cached = None;
    }

    fn abandon(&self, generation: u64) {
        let mut state = self.stream.lock();
        if state.generation.is_none_or(|n| generation >= n) {
            *state = State {
                generation: Some(generation),
                ..State::default()
            };
        }
    }
}

impl ToolActivity for Call {
    fn report(&self, markdown: &str, color: bool) -> bool {
        let document = super::Document::new(markdown, color, false);
        let mut log = self.history.lock();
        let Some(entry) = log.items.iter_mut().find(|e| e.id == self.id) else {
            return false;
        };
        if self.closed.load(Ordering::Acquire) || entry.document.is_some() {
            return false;
        }
        entry.document = Some(document);
        true
    }

    fn complete(&self, outcome: ActionOutcome, body: &str, changes: Option<(usize, usize)>) {
        if self.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        self.stream.lock().accepting = false;
        let summary = self.label.done(outcome, body, changes);
        self.history.complete(&self.id, summary, body);
        *self.stream.lock() = State::default();
    }
}

impl Drop for Call {
    fn drop(&mut self) {
        self.complete(ActionOutcome::Interrupted, "", None);
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:42 EST | Date: 2026-12-26
