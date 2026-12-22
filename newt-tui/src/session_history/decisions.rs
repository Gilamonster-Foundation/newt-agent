//! Read-only history of completed questions. Only the host can append an
//! occurrence. There is no route back to a live answer channel from here.
use super::{Detail, History};
use crate::chat::ReadOutcome;
use newt_interaction::{ControlKind, InteractionDefinition};
use newt_policy::HumanQuestionOutcome;

impl History {
    /// The terminal saw a submission. It cannot claim that policy granted
    /// authority or that the operation succeeded. Keep those events separate.
    pub(crate) fn decision(
        &self,
        definition: &InteractionDefinition,
        outcome: &HumanQuestionOutcome,
    ) {
        let [control] = definition.controls.as_slice() else {
            return;
        };
        if !matches!(control.kind, ControlKind::Choice { .. }) {
            return;
        }
        let state = match outcome {
            HumanQuestionOutcome::Answer(_) => "response submitted",
            HumanQuestionOutcome::Cancelled => "dismissed",
            HumanQuestionOutcome::ExitRequested => "exit requested",
            HumanQuestionOutcome::InputClosed
            | HumanQuestionOutcome::InputFailed
            | HumanQuestionOutcome::Unavailable => "no response",
        };
        self.record_question(&definition.markdown, state);
    }

    pub(crate) fn clarification(&self, question: &str, outcome: &ReadOutcome) {
        let state = match outcome {
            ReadOutcome::Line(line) if line.is_empty() || line == "/discuss" => "returned to chat",
            ReadOutcome::Line(_) => "response submitted",
            _ => "no response",
        };
        self.record_question(question, state);
    }

    fn record_question(&self, question: &str, state: &'static str) {
        // The first display line is enough to identify a request. Keep the
        // note, raw answer, choice labels and any file evidence out of history.
        let Some(first) = question.lines().find(|s| !s.trim().is_empty()) else {
            return;
        };
        let excerpt = super::summary::safe(first, 240);
        if excerpt.trim().is_empty() {
            return;
        }
        let Some(id) = self
            .archive
            .upgrade()
            .and_then(|a| a.retain_landmark(&excerpt))
        else {
            return;
        };
        self.lock().insert(
            None,
            format!("Decision · {state}"),
            None,
            Detail::Decision(id),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::completed_spill::CompletedSpillArchive;
    use newt_core::interaction_form::confirm;
    use std::sync::Arc;

    #[test]
    fn a_clarification_and_an_invalid_response_do_not_store_typed_text_or_actions() {
        let archive = Arc::new(CompletedSpillArchive::with_limits(2, 4096, 2048));
        let history = archive.enable_history();
        history.clarification("Where next?", &ReadOutcome::Line("/discuss".into()));
        history.decision(
            &confirm("Run now?\nprivate note", "", "start", "stop"),
            &HumanQuestionOutcome::Answer("not an option".into()),
        );
        let rows = history.entries();
        assert_eq!(rows.len(), 2);
        assert!(rows[0].summary.contains("returned to chat"));
        assert_eq!(&*rows[0].lines, &["Where next?"]);
        assert_eq!(&*rows[1].lines, &["Run now?"]);
        assert!(!rows[1].summary.contains("granted"));
        assert!(rows
            .iter()
            .all(|row| row.decision && !row.active && row.command.is_none()));
        assert!(archive.latest().is_none());
        history.clarification("One more?", &ReadOutcome::Line("private reply".into()));
        let rows = history.entries();
        assert!(rows[0].summary.contains("expired"));
        assert!(!rows[0].decision);
        assert_eq!(&*rows[2].lines, &["One more?"]);
    }
}
