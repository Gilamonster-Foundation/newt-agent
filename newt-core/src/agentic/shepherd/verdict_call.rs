//! A reviewer's verdict is the argument of one `submit_verdict` tool call.
//! Its reply text is never read for one, so no quoting or fencing of
//! `VERDICT: complete` can approve a step. The tool is offered only to a
//! turn its host scoped with [`scope_turn`]: a reviewer seat.
//!
//! Two counts are kept. An *attempt* is every `submit_verdict` call the model
//! emitted, read off the wire before validation ([`attempted`]). A
//! *submission* is what the tool's executor decoded when the call actually
//! ran ([`execute`]): after the batch was validated, the name canonicalised
//! and the call dispatched. Only a submission can approve, and only when it is
//! the turn's one attempt. The turn ends once a submission ran.

use std::collections::HashSet;
use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::VerdictKind;

/// The tool's name.
pub const TOOL: &str = "submit_verdict";

/// What one reviewer turn did with `submit_verdict`. Only typed fields are
/// kept, never the call's arguments, so nothing else it sent reaches a trace.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    /// Calls the model emitted, whether or not they ran.
    pub attempts: u32,
    /// What each call that ran submitted, in order.
    #[serde(default)]
    pub submitted: Vec<Submitted>,
}

/// One executed call, decoded strictly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Submitted {
    /// Exactly `verdict` (a known word) and `reason` (a string). The reason
    /// is redacted.
    Verdict {
        verdict: VerdictKind,
        reason: String,
    },
    /// Anything else. Nothing of it is kept.
    Malformed,
}

type Shared = Arc<Mutex<Record>>;

tokio::task_local! {
    static TURN: Option<Shared>;
}

/// Run one turn, offering `submit_verdict` when `offered`. Each turn gets a
/// record of its own, returned with the turn's output: no other turn, and no
/// clone of a driver's config, can write to it.
pub(crate) async fn scope_turn<F: Future>(offered: bool, future: F) -> (F::Output, Option<Record>) {
    let record = offered.then(Shared::default);
    let output = TURN.scope(record.clone(), future).await;
    let record = record.map(|r| r.lock().unwrap_or_else(PoisonError::into_inner).clone());
    (output, record)
}

/// Run `f` as a reviewer's turn would, for a catalog that shows every gate.
#[cfg(test)]
pub(crate) fn as_reviewer<R>(f: impl FnOnce() -> R) -> R {
    TURN.sync_scope(Some(Shared::default()), f)
}

fn with_record<R>(f: impl FnOnce(&mut Record) -> R) -> Option<R> {
    let shared = TURN.try_with(Clone::clone).ok().flatten()?;
    let mut record = shared.lock().unwrap_or_else(PoisonError::into_inner);
    Some(f(&mut record))
}

/// Whether this turn is a reviewer's, which is offered the tool.
pub(crate) fn offered() -> bool {
    with_record(|_| ()).is_some()
}

/// A wire call's name, in either shape the loops carry (`function.name`, or
/// a flat `name`).
pub(crate) fn call_name(call: &Value) -> Option<&str> {
    call["function"]["name"]
        .as_str()
        .or_else(|| call["name"].as_str())
}

/// Count the `submit_verdict` calls among the names a model emitted, before
/// anything validates, dispatches or discards them. Names are canonicalised
/// as the dispatcher does, so a padded name counts too.
pub(crate) fn attempted<'a>(names: impl IntoIterator<Item = Option<&'a str>>) {
    let n = names
        .into_iter()
        .filter(|name| super::super::tools::canonical_tool_name(*name) == Some(TOOL))
        .count();
    if n > 0 {
        with_record(|record| record.attempts += n as u32);
    }
}

/// [`attempted`] over a round's extracted `(id, name, arguments)` calls.
pub(crate) fn observe(round: &[(Option<&str>, Option<&str>, &Value)]) {
    attempted(round.iter().map(|(_, name, _)| *name));
}

/// Reject a raw arguments string whose object repeats a key. A JSON map keeps
/// only the last value, so `{"verdict":"blocked","verdict":"complete"}` would
/// otherwise read as `complete`.
pub(crate) fn unique_keys(text: &str) -> Result<(), String> {
    struct Unique;
    impl<'de> Deserialize<'de> for Unique {
        fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            struct Keys;
            impl<'de> serde::de::Visitor<'de> for Keys {
                type Value = Unique;
                fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                    f.write_str("an object")
                }
                fn visit_map<A: serde::de::MapAccess<'de>>(
                    self,
                    mut map: A,
                ) -> Result<Unique, A::Error> {
                    let mut seen = HashSet::new();
                    while let Some(key) = map.next_key::<String>()? {
                        map.next_value::<serde::de::IgnoredAny>()?;
                        if !seen.insert(key.clone()) {
                            return Err(serde::de::Error::custom(format!("duplicate key `{key}`")));
                        }
                    }
                    Ok(Unique)
                }
            }
            d.deserialize_map(Keys)
        }
    }
    serde_json::from_str::<Unique>(text)
        .map(|_| ())
        .map_err(|e| format!("tool '{TOOL}' arguments are ambiguous: {e}"))
}

/// Decode a call's arguments strictly: an object with exactly `verdict`, one
/// of the known words, and `reason`, both strings.
pub fn decode(args: &Value) -> Submitted {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Args {
        // A string, strictly: serde would read `{"complete":null}` as a kind.
        verdict: String,
        reason: String,
    }
    // A struct also deserializes from an array, positionally.
    if !args.is_object() {
        return Submitted::Malformed;
    }
    let kind = |word: &str| {
        [
            VerdictKind::Complete,
            VerdictKind::Continue,
            VerdictKind::Blocked,
        ]
        .into_iter()
        .find(|kind| kind.as_str() == word)
    };
    match Args::deserialize(args) {
        Ok(Args { verdict, reason }) => match kind(&verdict) {
            Some(verdict) => Submitted::Verdict {
                verdict,
                reason: crate::redact::redact_secrets(&reason),
            },
            None => Submitted::Malformed,
        },
        Err(_) => Submitted::Malformed,
    }
}

/// Run one call that passed validation and was dispatched: the only place a
/// submission is recorded. Any other seat is refused (`Err`), and nothing is
/// recorded.
pub(crate) fn execute(args: &Value) -> Result<String, String> {
    let submitted = decode(args);
    let malformed = submitted == Submitted::Malformed;
    match with_record(|record| record.submitted.push(submitted)) {
        Some(()) if malformed => Ok(format!(
            "Malformed {TOOL} call: it is not a verdict, and the step is not approved. \
             Your turn ends now."
        )),
        Some(()) => Ok("Verdict recorded. Your turn ends now.".to_string()),
        None => Err(format!(
            "capability denied: {TOOL} is offered only to a reviewer; nothing was recorded."
        )),
    }
}

/// The reply a turn ends with once a `submit_verdict` call ran: what the
/// reviewer wrote that round, so the planner keeps its explanation, and a
/// notice.
pub(crate) fn ends_turn(prose: &str) -> Option<super::super::final_reply::FinalReply> {
    let ran = with_record(|record| !record.submitted.is_empty()).unwrap_or(false);
    ran.then(|| {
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

    fn verdict(word: VerdictKind, reason: &str) -> Submitted {
        Submitted::Verdict {
            verdict: word,
            reason: reason.to_string(),
        }
    }

    #[tokio::test]
    async fn only_a_scoped_turn_records_a_submission() {
        let args = json!({ "verdict": "complete", "reason": "done" });
        assert!(!offered());
        attempted([Some(TOOL)]);
        assert!(execute(&args)
            .unwrap_err()
            .starts_with("capability denied:"));
        assert!(ends_turn("").is_none());
        let ((), record) = scope_turn(true, async {
            assert!(offered());
            attempted([Some(TOOL), Some("read_file")]);
            assert!(ends_turn("").is_none(), "an attempt is not a submission");
            assert!(execute(&args).is_ok());
            assert!(ends_turn("").is_some());
        })
        .await;
        let expected = Record {
            attempts: 1,
            submitted: vec![verdict(VerdictKind::Complete, "done")],
        };
        assert_eq!(record, Some(expected));
        let ((), record) = scope_turn(false, async {}).await;
        assert_eq!(record, None);
    }

    /// Regression (B3): a padded name dispatches as the tool, so it is an
    /// attempt too.
    #[tokio::test]
    async fn a_padded_name_is_an_attempt() {
        let ((), record) = scope_turn(true, async {
            attempted([Some("submit_verdict "), Some(" submit_verdict"), Some(TOOL)]);
        })
        .await;
        assert_eq!(record.unwrap().attempts, 3);
    }

    /// Regressions (B2, S7): only an object with exactly a known `verdict`
    /// and a string `reason` is a verdict; an array is not read positionally,
    /// and an extra field (a credential, say) makes the call malformed, of
    /// which nothing is kept.
    #[test]
    fn arguments_decode_strictly() {
        assert_eq!(
            decode(&json!({ "verdict": "blocked", "reason": "r" })),
            verdict(VerdictKind::Blocked, "r")
        );
        for args in [
            json!(["complete", "done"]),
            json!({ "verdict": "complete", "reason": "done", "password": "hunter2" }),
            json!({ "verdict": { "complete": null }, "reason": "r" }),
            json!({ "verdict": "perhaps", "reason": "r" }),
            json!({ "verdict": "complete" }),
            json!("complete"),
        ] {
            assert_eq!(decode(&args), Submitted::Malformed, "{args}");
        }
        let line = serde_json::to_string(&Record {
            attempts: 1,
            submitted: vec![Submitted::Malformed],
        })
        .unwrap();
        assert!(!line.contains("hunter2"), "{line}");
    }

    /// Regression (B5): a repeated key is rejected, not resolved to its last
    /// value.
    #[test]
    fn a_repeated_key_is_rejected() {
        assert!(unique_keys(r#"{"verdict":"blocked","verdict":"complete","reason":"r"}"#).is_err());
        assert!(unique_keys(r#"{"verdict":"blocked","reason":"r"}"#).is_ok());
    }

    /// Regression: a credential quoted in a reason is redacted before the
    /// record reaches the member's trace.
    #[test]
    fn a_quoted_credential_is_redacted_from_the_record() {
        let args = json!({ "verdict": "continue", "reason": "key AKIAABCDEFGHIJKLMNOP leaked" });
        let Submitted::Verdict { reason, .. } = decode(&args) else {
            panic!("malformed");
        };
        assert!(!reason.contains("AKIAABCDEFGHIJKLMNOP"), "{reason}");
    }

    /// Regression (S6): two reviewer turns running at once keep separate
    /// records, so one's submission never ends or decides the other.
    #[tokio::test]
    async fn concurrent_turns_never_share_a_submission() {
        let (notify_a, notify_b) = (tokio::sync::Notify::new(), tokio::sync::Notify::new());
        let a = scope_turn(true, async {
            attempted([Some(TOOL)]);
            execute(&json!({ "verdict": "complete", "reason": "a" })).unwrap();
            notify_b.notify_one();
            notify_a.notified().await;
        });
        let b = scope_turn(true, async {
            notify_b.notified().await;
            let ended = ends_turn("").is_some();
            notify_a.notify_one();
            ended
        });
        let ((_, a), (b_ended, b)) = tokio::join!(a, b);
        assert!(!b_ended);
        assert_eq!(a.unwrap().submitted.len(), 1);
        assert_eq!(b, Some(Record::default()));
    }
}
