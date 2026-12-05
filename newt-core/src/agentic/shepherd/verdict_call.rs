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

/// Run one turn, offering `submit_verdict` when `calls` is `Some`. A
/// reused record starts empty: one submission's verdict never decides the
/// next.
pub(crate) fn scope_turn<F: Future>(
    calls: Option<Calls>,
    future: F,
) -> impl Future<Output = F::Output> + use<F> {
    if let Some(calls) = &calls {
        calls.lock().unwrap_or_else(PoisonError::into_inner).clear();
    }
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

/// Record every `submit_verdict` call a round's model emitted natively, as
/// `(id, name, arguments)`, before the batch is validated: a call in a
/// rejected batch still counts toward the one-call rule. Arguments sent as a
/// JSON string are parsed; ones that do not parse are kept as the string,
/// which no verdict reads. Credential shapes are redacted before the record
/// can reach a trace.
pub(crate) fn observe(round: &[(Option<&str>, Option<&str>, &Value)]) {
    let Some(calls) = calls() else {
        return;
    };
    let mut calls = calls.lock().unwrap_or_else(PoisonError::into_inner);
    for (_, _, args) in round.iter().filter(|(_, name, _)| *name == Some(TOOL)) {
        let args = match args {
            Value::String(text) => {
                serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.clone()))
            }
            other => (*other).clone(),
        };
        calls.push(redacted(args));
    }
}

fn redacted(value: Value) -> Value {
    match value {
        Value::String(text) => Value::String(crate::redact::redact_secrets(&text)),
        Value::Array(items) => Value::Array(items.into_iter().map(redacted).collect()),
        Value::Object(map) => {
            Value::Object(map.into_iter().map(|(k, v)| (k, redacted(v))).collect())
        }
        other => other,
    }
}

/// Answer one call; [`observe`] already recorded it. Any other seat is
/// refused (`Err`), and nothing is recorded.
pub(crate) fn execute() -> Result<String, String> {
    if offered() {
        Ok("Verdict recorded. Your turn ends now.".to_string())
    } else {
        Err(format!(
            "capability denied: {TOOL} is offered only to a reviewer; nothing was recorded."
        ))
    }
}

/// The reply a turn ends with once its reviewer has called the tool: what it
/// wrote that round, so the planner keeps its explanation, and a notice.
pub(crate) fn ends_turn(prose: &str) -> Option<super::super::final_reply::FinalReply> {
    let called = calls().is_some_and(|calls| {
        !calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_empty()
    });
    called.then(|| {
        super::super::final_reply::FinalReply::from(prose.trim().to_string())
            .with_notice("The reviewer submitted its verdict.".to_string())
    })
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
    use serde_json::json;

    fn native(args: &Value) -> [(Option<&str>, Option<&str>, &Value); 1] {
        [(Some("c1"), Some(TOOL), args)]
    }

    #[tokio::test]
    async fn only_a_scoped_turn_records_a_call() {
        let args = json!({ "verdict": "complete", "reason": "done" });
        assert!(!offered());
        observe(&native(&args));
        assert!(execute().unwrap_err().starts_with("capability denied:"));
        assert!(ends_turn("").is_none());
        let calls = Calls::default();
        scope_turn(Some(calls.clone()), async {
            assert!(offered());
            assert!(ends_turn("").is_none(), "no call yet");
            observe(&native(&args));
            assert!(execute().is_ok());
            assert!(ends_turn("").is_some());
        })
        .await;
        assert_eq!(*calls.lock().unwrap(), vec![args]);
    }

    /// A string argument is parsed; one that is not JSON is kept as written,
    /// so a malformed call still counts. Other tools' calls are not recorded.
    #[tokio::test]
    async fn every_emitted_call_is_recorded_malformed_or_not() {
        let calls = Calls::default();
        let (good, bad, other) = (
            Value::String(r#"{"verdict":"blocked","reason":"r"}"#.into()),
            Value::String("{not json".into()),
            json!({ "path": "a.rs" }),
        );
        scope_turn(Some(calls.clone()), async {
            observe(&[
                (Some("a"), Some(TOOL), &good),
                (Some("b"), Some(TOOL), &bad),
                (Some("c"), Some("read_file"), &other),
            ]);
        })
        .await;
        assert_eq!(
            *calls.lock().unwrap(),
            vec![json!({ "verdict": "blocked", "reason": "r" }), bad]
        );
    }

    /// Regression (S8): a driver reuses its record across submissions, and a
    /// previous submission's approval must not end or decide the next turn.
    #[tokio::test]
    async fn a_reused_record_starts_each_turn_empty() {
        let calls = Calls::default();
        calls
            .lock()
            .unwrap()
            .push(json!({ "verdict": "complete", "reason": "last time" }));
        scope_turn(Some(calls.clone()), async {
            assert!(ends_turn("").is_none());
        })
        .await;
        assert!(calls.lock().unwrap().is_empty());
    }

    /// Regression (S9): a credential quoted in a reason is redacted before
    /// the record reaches the member's trace.
    #[tokio::test]
    async fn a_quoted_credential_is_redacted_from_the_record() {
        let calls = Calls::default();
        let args = json!({ "verdict": "continue", "reason": "key AKIAABCDEFGHIJKLMNOP leaked" });
        scope_turn(Some(calls.clone()), async { observe(&native(&args)) }).await;
        let recorded = calls.lock().unwrap()[0]["reason"].to_string();
        assert!(!recorded.contains("AKIAABCDEFGHIJKLMNOP"), "{recorded}");
    }
}
