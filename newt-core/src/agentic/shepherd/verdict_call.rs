//! A reviewer's verdict is the argument of one `submit_verdict` tool call.
//! Its reply text is never read for one, so no quoting or fencing of
//! `VERDICT: complete` can approve a step. The tool is offered only to a
//! turn its host scoped with [`scope_turn`]: a reviewer seat. Its first call
//! ends the turn at the end of that round.

use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::Value;

/// The tool's name.
pub const TOOL: &str = "submit_verdict";

/// Every `submit_verdict` call one reviewer turn made, arguments as written.
pub type Calls = Arc<Mutex<Vec<Value>>>;

tokio::task_local! {
    static TURN: Option<Calls>;
}

/// Run one turn, offering `submit_verdict` when `calls` is `Some`.
pub(crate) fn scope_turn<F: Future>(
    calls: Option<Calls>,
    future: F,
) -> impl Future<Output = F::Output> + use<F> {
    TURN.scope(calls, future)
}

/// Run `f` as a reviewer's turn would, for a catalog that shows every gate.
#[cfg(test)]
pub(crate) fn as_reviewer<R>(f: impl FnOnce() -> R) -> R {
    TURN.sync_scope(Some(Calls::default()), f)
}

fn calls() -> Option<Calls> {
    TURN.try_with(Clone::clone).ok().flatten()
}

/// Whether this turn is a reviewer's, which is offered the tool.
pub(crate) fn offered() -> bool {
    calls().is_some()
}

/// Record one call. Any other seat is refused and nothing is recorded.
pub(crate) fn execute(args: &Value) -> String {
    let Some(calls) = calls() else {
        return format!("{TOOL} is offered only to a reviewer; nothing was recorded.");
    };
    calls
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(args.clone());
    "Verdict recorded. Your turn ends now.".to_string()
}

/// The notice a turn ends with once its reviewer has called the tool.
pub(crate) fn ends_turn() -> Option<String> {
    calls()
        .filter(|calls| {
            !calls
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .is_empty()
        })
        .map(|_| "The reviewer submitted its verdict.".to_string())
}

pub(crate) fn definition() -> Value {
    serde_json::json!({
        "type": "function",
        "function": {
            "name": TOOL,
            "description": "Submit your verdict on the step. Call it exactly once, as your last \
                action: it ends your turn. It is the only way to give a verdict; nothing you \
                write in your reply is read as one.",
            "parameters": {
                "type": "object",
                "properties": {
                    "verdict": {
                        "type": "string",
                        "enum": ["complete", "continue", "blocked"],
                        "description": "complete: the step is done. continue: the coder must \
                            change something. blocked: the planner must decide something."
                    },
                    "reason": {
                        "type": "string",
                        "description": "Why, in one line: for continue, what the coder must \
                            change; for blocked, what the planner must decide."
                    }
                },
                "required": ["verdict", "reason"]
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn only_a_scoped_turn_records_a_call() {
        let args = serde_json::json!({ "verdict": "complete", "reason": "done" });
        assert!(!offered());
        assert!(execute(&args).contains("offered only to a reviewer"));
        assert_eq!(ends_turn(), None);
        let calls = Calls::default();
        scope_turn(Some(calls.clone()), async {
            assert!(offered());
            assert_eq!(ends_turn(), None, "no call yet");
            execute(&args);
            assert!(ends_turn().is_some());
        })
        .await;
        assert_eq!(*calls.lock().unwrap(), vec![args]);
    }
}
