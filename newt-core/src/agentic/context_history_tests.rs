//! #2939. The last system-prompt preview alone loses previous turns,
//! retries, full tool results and compaction links.
use super::context_history::{references, ContextHistory};
use crate::attempts::{AttemptRecord, AttemptState};
use crate::{attempts::AttemptLedger, MemAddr, SessionSpillStore, SpillStore};
use serde_json::json;

#[test]
fn context_history_keeps_provider_order_attempts_and_turns_separate() {
    let history = ContextHistory::default();
    let sent = json!({"messages":[
        {"role":"system","content":"governing instructions"},
        {"role":"user","content":"question"},
        {"role":"assistant","tool_calls":[{"id":"ask","arguments":{"value":0.25}}]},
        {"role":"tool","tool_call_id":"ask","content":"exact result"}
    ]})
    .to_string();
    let mut regular = AttemptLedger::default();
    regular.dispatch("task", "primary", sent.as_bytes());
    assert!(history.turns().is_empty(), "capture must be explicit");

    let mut first = AttemptLedger::recording(&history);
    let original = first.dispatch("task", "primary", sent.as_bytes());
    let retry = first.dispatch("task", "primary", sent.as_bytes());
    for (key, state) in [
        (&original, AttemptState::Failed),
        (&retry, AttemptState::Failed),
        (&retry, AttemptState::Ok),
    ] {
        first
            .observe(AttemptRecord::new(key, "fixture", "mock", None, state).unwrap())
            .unwrap();
    }
    let mut next = AttemptLedger::recording(&history);
    next.dispatch(
        "task",
        "summary",
        br#"{"system":"new instructions","messages":[{"role":"user","content":"recap"}]}"#,
    );
    assert_eq!(history.turns(), [1, 1, 2]);
    let a = history.read(0).unwrap();
    let b = history.read(1).unwrap();
    let c = history.read(2).unwrap();
    assert_eq!(a.attempt, original);
    assert_eq!(b.attempt, retry);
    assert_eq!(a.state, Some(AttemptState::Failed));
    assert_eq!(b.state, Some(AttemptState::Ok));
    assert_eq!(c.state, None);
    assert_eq!(a.attempt.request, b.attempt.request);
    assert_ne!(a.id, b.id);
    assert_eq!(a.previous, None);
    assert_eq!(b.previous, Some(a.id));
    assert_eq!(c.previous, Some(b.id));
    assert_eq!(a.entries[0].text, "governing instructions");
    assert_eq!(a.entry_ids[0], b.entry_ids[0]);
    assert_eq!(a.entries[1].text, "question");
    assert!(a.entries[2].text.contains("0.25"));
    assert!(a.entries[3].text.contains("exact result"));
    assert!(a.entries[3].text.contains("tool_call_id"));
    assert_eq!(c.entries[0].text, "new instructions");
    assert_eq!(c.entries[1].text, "recap");
    assert!(history.read(3).is_err());
}

#[test]
fn context_history_does_not_display_unrecognized_requests_as_empty_context() {
    let history = ContextHistory::default();
    let mut turn = AttemptLedger::recording(&history);
    for body in [b"not json".as_slice(), br#"{"error":true}"#] {
        turn.dispatch("test", "primary", body);
    }
    assert!(history.turns().is_empty());
    assert_eq!(history.missed(), 2);
    turn.dispatch(
        "test",
        "primary",
        br#"{"messages":[{"role":"user","content":"recover"}]}"#,
    );
    assert_eq!(history.read(0).unwrap().entries[0].text, "recover");
}

#[test]
fn context_history_separates_sessions_and_redacts_before_retention() {
    let history = ContextHistory::default();
    let private = ContextHistory::default();
    let mut ledger = AttemptLedger::recording(&history);
    ledger.dispatch("task", "primary", br#"{"instructions":"header","input":[{"type":"function_call_output","output":"password=abcdefgh"}]}"#);
    assert!(private.turns().is_empty());
    let request = history.read(0).unwrap();
    assert_eq!(request.entries[0].text, "header");
    assert!(request.entries[1].redacted);
    assert!(!request.entries[1].text.contains("abcdefgh"));
    assert!(!format!("{ledger:?}").contains("header"));
    assert_eq!(ledger.totals().attempts, 0);
}

#[test]
fn context_history_recognizes_canonical_links_and_ignores_prose() {
    let store = SessionSpillStore::new([3; 16]);
    let span = store
        .stage(
            super::SpillProvenance::CompactionSpan,
            "prior evidence".into(),
        )
        .unwrap();
    let id = span.handle();
    let text = format!("compaction:short memory_fetch(\"compaction:{id}\") compaction:{id}");
    assert_eq!(references(&text), [MemAddr::Compaction { id }]);
    assert!(references("spill:plain-text note:1 prompt:example").is_empty());
}

/// #3834. Retain the actual offered schemas and the model's input, even
/// when a provider streams the tool result as a structured block.
#[test]
fn context_history_includes_provider_tool_schemas_and_structured_summary_labels() {
    let history = ContextHistory::default();
    let mut ledger = AttemptLedger::recording(&history);
    let sent = json!({
        "input":[{"role":"user","content":[{"type":"input_text","text":format!("{}\nprevious",super::SUMMARY_PREFIX)}]}],
        "tools":[{"type":"function","name":"lookup","parameters":{"enum":["a","b"]}}]
    });
    ledger.dispatch("test", "primary", sent.to_string().as_bytes());
    let request = history.read(0).unwrap();
    assert_eq!(request.entries[0].label, "compaction summary");
    assert_eq!(request.entries[1].label, "tool schema · lookup");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&request.entries[1].text).unwrap(),
        sent["tools"][0]
    );
}

/// #3834. A member's redacted projection must be bound to the approved
/// session and its own dispatch. Interrupted or changed transfers are missing.
#[test]
fn member_projection_is_addressed_before_crossing_the_process_boundary() {
    let session = ContextHistory::default();
    let worker = ContextHistory::default();
    let mut turn = AttemptLedger::recording(&worker);
    let input = br#"{"messages":[{"role":"user","content":"password=abcdefgh"}]}"#;
    let key = turn.dispatch("member", "primary", input);
    turn.observe(AttemptRecord::new(&key, "fixture", "test", None, AttemptState::Ok).unwrap())
        .unwrap();
    let (head, packet) = worker.member_packet().unwrap();
    assert!(!String::from_utf8_lossy(&packet).contains("abcdefgh"));
    let mut damaged = packet.clone();
    damaged.push(b'x');
    assert!(session
        .receive_member("a", "coder", &head, &damaged)
        .is_err());
    assert!(session.turns().is_empty());
    session
        .receive_member("b", "reviewer", &head, &packet)
        .unwrap();
    let sent = session.read(0).unwrap();
    assert_eq!(sent.attempt, key);
    assert_eq!(sent.state, Some(AttemptState::Ok));
    assert!(sent.entries[0].redacted);
    assert!(session
        .receive_member("c", "coder", "wrong", &packet)
        .is_err());
    assert_eq!(session.turns(), [1]);
}

/// #3834. A valid outer packet cannot bless a changed entry in its second
/// request. Do not leave the first request visible after rejecting the pair.
#[test]
fn member_projection_rejects_partial_readdressing() {
    use super::context_history::Request;
    use content_addressable::{ContentAddressable, MerkleNode};
    let worker = ContextHistory::default();
    let mut turn = AttemptLedger::recording(&worker);
    let input = br#"{"messages":[{"role":"user","content":"fixture"}]}"#;
    turn.dispatch("member", "primary", input);
    turn.dispatch("member", "primary", input);
    let (head, bytes) = worker.member_packet().unwrap();
    let mut packet: MerkleNode<Vec<Request>> = serde_json::from_slice(&bytes).unwrap();
    packet.payload[1].entries[0].text.push('!');
    let altered = packet.content_id().unwrap().to_string();
    let session = ContextHistory::default();
    let mut first = AttemptLedger::recording(&session);
    first.dispatch("chat", "primary", input);
    assert!(session
        .receive_member(
            "work",
            "coder",
            &altered,
            &serde_json::to_vec(&packet).unwrap()
        )
        .is_err());
    assert_eq!(session.turns(), [1]);
    assert_eq!(session.missed(), 1);
    session
        .receive_member("work", "coder", &head, &bytes)
        .unwrap();
    assert_eq!(session.turns(), [1, 2, 2]);
    assert_eq!(
        session.read(1).unwrap().previous,
        Some(session.read(0).unwrap().id)
    );
    assert_eq!(
        session.read(2).unwrap().previous,
        Some(session.read(1).unwrap().id)
    );
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 16:16 EST | Date: 2026-12-25
