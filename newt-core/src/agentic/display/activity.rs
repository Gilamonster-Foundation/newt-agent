//! Give each accepted display its own live sink and one terminal transition.
//! The presentation layer can never call the tool or edit a conversation.
use super::ToolDisplay;
use crate::agentic::{ActionOutcome, FileChangePresentation, LiveOutput, ToolActivity};
use std::{io::Write, sync::Arc};

pub(super) struct Action {
    pub(super) sink: Arc<dyn ToolActivity>,
    pub(super) exit_code: Option<i64>,
    execution: Option<crate::ExecOutcome>,
    stopped: Option<ActionOutcome>,
}

impl Action {
    pub(super) fn new(sink: Arc<dyn ToolActivity>) -> Self {
        Self {
            sink,
            exit_code: None,
            execution: None,
            stopped: None,
        }
    }

    pub(super) fn finish(
        self,
        result: &str,
        raw: &str,
        displayed: &str,
        change: Option<&FileChangePresentation>,
    ) {
        let outcome = self.stopped.unwrap_or_else(|| ActionOutcome::Returned {
            ok: crate::agentic::tools::tool_ok(result, self.execution),
            execution: self.execution,
            exit_code: self.exit_code,
        });
        if let Some((body, stats)) = change.and_then(|c| c.activity_diff(raw, displayed)) {
            self.sink.complete(outcome, &body, Some(stats));
        } else {
            self.sink.complete(outcome, displayed, None);
        }
    }
}

impl<W: Write> ToolDisplay<W> {
    pub(crate) fn activity_stream(&self) -> Option<Arc<dyn LiveOutput>> {
        self.action
            .as_ref()
            .map(|a| a.sink.clone() as Arc<dyn LiveOutput>)
    }

    pub(crate) fn execution(&mut self, execution: Option<crate::ExecOutcome>) {
        if let Some(a) = self.action.as_mut() {
            a.execution = execution;
        }
    }

    pub(crate) fn interrupt(&mut self, before_start: bool) {
        if let Some(a) = self.action.as_mut() {
            a.stopped = Some(if before_start {
                ActionOutcome::Cancelled
            } else {
                ActionOutcome::Interrupted
            });
        }
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:03 EST | Date: 2026-12-25
