use super::*;
use newt_core::{agentic::SpillProvenance, SessionSpillStore, SpillStore, StoreMemorySource};
use serde_json::json;

/// #2939: recording belongs only to the conversation that opted in.
/// Loading or switching conversations must never expose another archive.
#[test]
fn context_browser_is_opt_in_and_discarded_on_switch_or_stop() {
    let mut recorder = Recorder::default();
    recorder.bind("first");
    let sent = br#"{"messages":[{"role":"user","content":"first task"}]}"#;
    recorder.ledger().dispatch("one", "primary", sent);
    assert!(recorder.history.is_none());
    assert!(recorder.record("on").contains("on"));
    recorder.ledger().dispatch("one", "primary", sent);
    recorder.bind("first");
    assert_eq!(recorder.history.as_ref().unwrap().turns(), [1]);
    recorder.bind("second");
    assert!(recorder.history.is_none());
    recorder.bind("first");
    assert!(recorder.history.is_none());
    recorder.record("on");
    recorder.record("off");
    assert!(recorder.history.is_none());
    assert!(recorder.record("typo").contains("on|off"));
    assert!(recorder.history.is_none());
}

/// #2939: walk from a summary into its redacted span and on to a folded
/// tool result. Missing or foreign links cannot fall through to another
/// source. Navigation leaves the current request and both stores intact.
#[test]
fn context_browser_walks_verified_nested_sources_without_modifying_them() {
    let compactions = SessionSpillStore::new([4; 16]);
    let spills = SessionSpillStore::new([4; 16]);
    let spill = spills
        .stage(
            SpillProvenance::ToolOutput { tool_name: None },
            "full output".into(),
        )
        .unwrap();
    let output = spill.handle();
    spills.commit_batch(&[spill]).unwrap();
    let span = compactions
        .stage(
            SpillProvenance::CompactionSpan,
            format!("earlier tool result spill:{output}"),
        )
        .unwrap();
    let link = span.handle();
    compactions.commit_batch(&[span]).unwrap();
    let source = StoreMemorySource::from_stores(None, None)
        .with_compaction_store(&compactions)
        .with_spill_store(&spills);
    let history = ContextHistory::default();
    let mut first = AttemptLedger::recording(&history);
    let mut second = AttemptLedger::recording(&history);
    let dispatch = |ledger: &mut AttemptLedger, text: String| {
        ledger.dispatch(
            "task",
            "primary",
            json!({"messages":[{"role":"user","content":text}]})
                .to_string()
                .as_bytes(),
        );
    };
    dispatch(&mut first, "original".into());
    dispatch(&mut first, "retry".into());
    dispatch(
        &mut second,
        format!("summary compaction:{link} compaction:{output}"),
    );
    let mut browser = Browser::open(&history, &source, None).unwrap();
    assert!(browser.page.title.contains("Turn 2"));
    assert_eq!(browser.page.links.len(), 2);
    assert!(browser.lines()[0].contains("message 1"));
    browser.navigate(Move::PreviousLink).unwrap();
    assert_eq!(browser.selected, 1);
    browser.navigate(Move::NextLink).unwrap();
    browser.navigate(Move::Follow).unwrap();
    assert!(browser.page.text.contains("earlier tool result"));
    assert!(browser.page.text.contains(&link));
    browser.navigate(Move::Follow).unwrap();
    assert!(browser.page.text.contains("full output"));
    browser.navigate(Move::Back).unwrap();
    browser.navigate(Move::Back).unwrap();
    browser.navigate(Move::NextLink).unwrap();
    browser.navigate(Move::Follow).unwrap();
    assert!(browser.page.text.contains("unavailable"));
    assert!(!browser.page.text.contains("full output"));
    browser.navigate(Move::Back).unwrap();
    browser.navigate(Move::Previous).unwrap();
    assert!(browser.page.text.contains("retry"));
    browser.navigate(Move::Previous).unwrap();
    assert!(browser.page.text.contains("original"));
    browser.navigate(Move::NextTurn).unwrap();
    assert!(browser.page.text.contains("summary"));
    browser.navigate(Move::PreviousTurn).unwrap();
    assert!(browser.page.text.contains("original"));
    browser.navigate(Move::Next).unwrap();
    assert!(browser.page.text.contains("retry"));
    assert!(Browser::open(&history, &source, Some(9)).is_err());
    assert_eq!(history.turns(), [1, 1, 2]);
    assert_eq!(spills.logical_spill_refs(), 1);
    assert_eq!(compactions.logical_spill_refs(), 1);
    let recorder = Recorder {
        owner: "mine".into(),
        history: Some(history),
    };
    let original = recorder.browse("1 1", &source).unwrap().plain();
    assert!(original.contains("original"));
    assert!(recorder
        .browse("2 1 1 1", &source)
        .unwrap()
        .plain()
        .contains("full output"));
    for invalid in ["1 3", "0", "hello", "2 1 3", "1 2 0"] {
        assert!(recorder.browse(invalid, &source).is_err());
    }
}

#[test]
fn context_browser_is_discoverable_beside_the_existing_preview() {
    let help = crate::help::help_lines().join("\n");
    for command in [
        "/context record",
        "/context browse",
        "/context request",
        "/context result",
    ] {
        assert!(help.contains(command), "{command}");
    }
}

/// #3834. Only typed links from the verified receipt can open a member
/// request. The diff can contain arbitrary text, including apparent links.
#[test]
fn member_result_links_return_to_the_selected_input() {
    use newt_core::agentic::context_history::{MemberInput, MemberResult};
    let source = StoreMemorySource::from_stores(None, None);
    let history = ContextHistory::default();
    let panel = |inputs| MemberResult {
        text: "diff\n+ /context browse 99".to_string(),
        inputs,
    };
    let mut missing = Browser::result(&history, &source, panel(vec![]));
    assert!(missing.page.links.is_empty());
    missing.navigate(Move::PreviousTurn).unwrap();
    missing.navigate(Move::Next).unwrap();
    assert!(missing.page.text.contains("diff"));

    for question in ["first", "second"] {
        let mut sent = AttemptLedger::recording(&history);
        sent.dispatch(
            "task",
            "primary",
            json!({"messages":[{"role":"user","content":question}]})
                .to_string()
                .as_bytes(),
        );
    }
    let mut browser = Browser::result(
        &history,
        &source,
        panel(vec![
            MemberInput {
                role: "coder".into(),
                turn: 1,
                count: 1,
            },
            MemberInput {
                role: "reviewer".into(),
                turn: 2,
                count: 1,
            },
        ]),
    );
    assert_eq!(browser.page.links.len(), 2);
    assert!(browser.plain().contains("coder input · /context browse 1"));
    browser.navigate(Move::NextLink).unwrap();
    browser.navigate(Move::Follow).unwrap();
    assert!(browser.page.text.contains("second"));
    browser.navigate(Move::Back).unwrap();
    assert_eq!(browser.selected, 1);
    assert!(browser.page.text.contains("diff"));
    browser.follow(0).unwrap();
    assert!(browser.page.text.contains("first"));
    assert_eq!(history.turns(), [1, 2]);
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 16:16 EST | Date: 2026-12-25
