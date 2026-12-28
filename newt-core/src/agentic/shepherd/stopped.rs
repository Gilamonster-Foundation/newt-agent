//! The bounded message returned to the planner after a stopped step.
//! This is task state. It carries no permission to run or edit anything.

use super::{clip, Plan, SubtaskStatus};
use crate::agentic::{
    prompt_read::PromptReadContext, PlanRun, PLAN_APPROVAL_PREFIX, SUMMARY_PREFIX,
};
use serde_json::{json, Value};

/// Upper bound, in characters, of the turn `main` is handed after a run.
pub const RETURN_TURN_CAP: usize = 4_000;

const STOPPED: &str =
    " Your plan was approved, and separate coder and reviewer agents carried it out \
    until one step stopped. Do not change files. Read what you need, then do one of two \
    things: revise the remaining steps with update_plan, or tell the operator what has \
    to be decided.\n";

/// What `main` is handed when a run stops at a step: one line per landed
/// step, the full bounded summary of the step that stopped, and what to do
/// next. `None` for a run that finished: the planner is consulted when a
/// step is blocked or out of attempts, and not otherwise. It opens with the
/// plan-approval prefix because it is that approval's outcome, so compaction
/// treats it as the harness-owned message it is.
#[must_use]
pub fn return_turn(plan: &Plan, run: &PlanRun) -> Option<String> {
    if run.complete {
        return None;
    }
    let mut text = format!("{PLAN_APPROVAL_PREFIX}{STOPPED}");
    for subtask in plan
        .subtasks
        .iter()
        .filter(|s| s.status == SubtaskStatus::Done)
    {
        let landed = subtask
            .result
            .as_deref()
            .and_then(|r| r.lines().next())
            .unwrap_or_default();
        text.push_str(&format!(
            "\n{}: {} {}",
            subtask.id,
            clip(subtask.instruction.lines().next().unwrap_or_default(), 100),
            clip(landed, 120)
        ));
    }
    if let Some(all) = &run.consolidated {
        text.push_str(&format!("\n\nall steps: {}", clip(all, 200)));
    }
    if let Some(stopped) = &run.failed {
        text.push_str(&format!("\n\nstopped:\n{stopped}"));
    }
    if !run.remaining.is_empty() {
        text.push_str(&format!("\n\nnot started: {}", run.remaining.join(", ")));
    }
    Some(clip(&text, RETURN_TURN_CAP))
}

/// A summary can replace the stop itself while the protected prompt still
/// asks for the original edit. Recover only this turn's submitted receipt.
/// A quotation in a summary or an older approval cannot stand in for it.
pub(in crate::agentic) fn restore_stopped_return(
    messages: &mut Vec<Value>,
    context: PromptReadContext<'_>,
) -> bool {
    let Some(text) = context
        .submitted_receipt()
        .filter(|receipt| receipt.origin() == crate::PromptOrigin::HarnessRetry)
        .and_then(|receipt| receipt.model_text_utf8().ok())
        .filter(|text| {
            text.strip_prefix(PLAN_APPROVAL_PREFIX)
                .is_some_and(|rest| rest.starts_with(STOPPED))
        })
    else {
        return false;
    };
    if !messages
        .iter()
        .any(|m| m["role"] == "user" && m["content"] == text)
    {
        // Keep the report before any retained tool calls and results. Final
        // request sizing includes this required message just like the task.
        let at = messages
            .iter()
            .position(|m| {
                m["role"] == "user"
                    && m["content"]
                        .as_str()
                        .is_some_and(|s| s.starts_with(SUMMARY_PREFIX))
            })
            .map_or(messages.len(), |i| i + 1);
        messages.insert(at, json!({"role":"user","content":text}));
    }
    true
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 15:49 EST | Date: 2026-12-28
