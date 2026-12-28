//! #3792. These calls use the same renderer as the Rich TUI. No provider,
//! subprocess or real command participates.
use super::*;
use newt_core::agentic::CompletedSpillRenderer;

fn setup(limit: usize) -> (Arc<CompletedSpillArchive>, Arc<History>) {
    let archive = Arc::new(CompletedSpillArchive::with_limits(limit, 4096, 1024));
    assert!(archive.begin_action(None, "read_file", "a").is_none());
    let history = archive.enable_history();
    (archive, history)
}
fn done(ok: bool) -> ActionOutcome {
    ActionOutcome::Returned {
        ok,
        execution: None,
        exit_code: Some(if ok { 0 } else { 101 }),
    }
}

#[test]
fn identical_calls_share_only_the_body_and_publish_in_issue_order() {
    let (a, h) = setup(3);
    let old = a.begin_action(None, "run_command", "cargo test").unwrap();
    let retry = a.begin_action(None, "run_command", "cargo test").unwrap();
    old.start(4);
    old.write(4, LiveOutputStream::Stdout, b"working\n");
    let initial = h.entries();
    assert_eq!(initial.len(), 2);
    assert_ne!(initial[0].id, initial[1].id);
    assert!(initial[0].active);
    assert!(initial[0].lines.iter().any(|l| l == "working"));
    retry.complete(done(true), "identical", None);
    assert!(h.commit().is_empty());
    old.complete(done(false), "identical", None);
    old.write(4, LiveOutputStream::Stderr, b"too late\n");
    let finished = h.entries();
    for (before, after) in initial.iter().zip(&finished) {
        assert_eq!(before.id, after.id);
        assert!(!after.active);
        assert_eq!(&*after.lines, ["identical"]);
    }
    assert_eq!(a.snapshot().len(), 1);
    let summaries = h.commit();
    assert_eq!(summaries.len(), 2);
    assert!(summaries[0].contains("101") && summaries[0].contains("cargo test"));
    assert!(summaries[1].contains("OK") && summaries[1].contains("cargo test"));
    assert!(h.commit().is_empty());
    assert!(h.entries().iter().all(|e| e.committed));
}

#[test]
fn live_output_is_bounded_and_stale_generations_are_ignored() {
    let (a, h) = setup(1);
    let call = a.begin_action(None, "run_command", "check").unwrap();
    call.start(1);
    call.write(1, LiveOutputStream::Stdout, b"\x1b[31mfirst\x1b[0m\n");
    call.abandon(1);
    call.start(1);
    call.write(1, LiveOutputStream::Stdout, b"forbidden");
    call.start(2);
    call.write(2, LiveOutputStream::Stdout, b"\x1b[32mcurrent\x1b[0m\n");
    call.finish(2);
    call.write(2, LiveOutputStream::Stdout, b"late");
    let live = h.entries();
    assert!(live[0].lines.iter().any(|s| s == "current"));
    assert!(!live[0].lines.join("").contains("forbidden"));
    assert!(!live[0].lines.join("").contains("late"));
    call.complete(done(true), &"content\n".repeat(900), None);
    assert!(h.entries()[0].summary.contains("truncated"));
    let next = a.begin_action(None, "read_file", "file.rs").unwrap();
    next.complete(done(true), "a\nb\n", None);
    let rows = h.entries();
    assert!(rows[0].summary.contains("expired") && rows[0].lines.is_empty());
    assert!(rows[0].command.is_none());
    assert!(rows[1].summary.contains("file.rs") && rows[1].summary.contains("2 lines"));
    assert!(!rows[1].summary.contains("exit"));
}

#[test]
fn timing_edits_and_interruption_never_need_an_executable_or_private_trace() {
    let (a, h) = setup(5);
    assert!(a.record_thought(Duration::from_secs(12)));
    let edit = a.begin_action(None, "edit_file", "config.rs").unwrap();
    edit.complete(done(true), "diff", Some((16, 3)));
    let declined = a.begin_action(None, "run_command", "declined").unwrap();
    declined.complete(ActionOutcome::Cancelled, "", None);
    drop(a.begin_action(None, "run_command", "running").unwrap());
    let rows = h.entries();
    assert!(rows[0].summary.contains("12s") && rows[0].lines.is_empty());
    assert!(rows[1].summary.contains("+16 -3"));
    assert!(rows[2].summary.contains("Cancelled"));
    assert!(rows[3].summary.contains("Interrupted"));
    assert_eq!(h.commit().len(), 4);
}

/// #3792. Search context and skipped files are not matches. Commands keep
/// their original target in the disclosure and outcome first in the label.
#[test]
fn narrow_headers_keep_outcomes_and_no_opaque_arguments() {
    let (a, h) = setup(8);
    for (name,detail,text) in [
        ("grep",r#"{"pattern":"needle","other":"opaque"}"#,"a:3:needle\na-4-context\n--\nb:7:needle\n[1 file(s) not searched: binary or unreadable]"),
        ("grep",r#"{"pattern":"absent"}"#,"no matches for absent under ."),
        ("extension","opaque","public"),
    ] {
        a.begin_action(None,name,detail).unwrap().complete(done(true),text,None);
    }
    for e in [
        newt_core::ExecOutcome::Denied,
        newt_core::ExecOutcome::TimedOut,
        newt_core::ExecOutcome::Unavailable,
    ] {
        let c = a
            .begin_action(None, "run_command", "cargo test --all")
            .unwrap();
        c.complete(
            ActionOutcome::Returned {
                ok: false,
                execution: Some(e),
                exit_code: None,
            },
            "reason",
            None,
        );
        c.complete(done(true), "second", None);
    }
    let rows = h.entries();
    assert!(rows[0].summary.contains("needle 2 matches"), "{rows:?}");
    assert!(rows[1].summary.contains("absent 0 matches"));
    assert!(rows.iter().all(|r| !r.summary.contains("opaque")));
    for (row, status) in rows[3..].iter().zip(["Denied", "Timeout", "Unavailable"]) {
        assert!(row.summary.starts_with(&format!("x {status}")));
        assert_eq!(row.command.as_deref(), Some("cargo test --all"));
        assert_eq!(&*row.lines, ["reason"]);
    }
}

#[test]
fn a_full_log_does_not_discard_unprinted_summaries() {
    let (a, h) = setup(1);
    for _ in 0..MAX_ACTIONS {
        assert!(a.record_thought(Duration::ZERO));
    }
    assert!(a.begin_action(None, "run_command", "overflow").is_none());
    assert_eq!(h.commit().len(), MAX_ACTIONS);
    let first = h.entries()[0].id.clone();
    assert!(a.record_thought(Duration::from_secs(1)));
    let rows = h.entries();
    assert_eq!(rows.len(), MAX_ACTIONS);
    assert_ne!(rows[0].id, first);
    assert_eq!(h.commit().len(), 1);
}

/// #3792. An untrusted command label cannot manufacture a second
/// summary or carry a control into either view.
#[test]
fn labels_cannot_inject_an_extra_line() {
    let (a, h) = setup(1);
    let call = a
        .begin_action(None, "run_command", "echo abc\nsecond\tline\r\u{85}")
        .unwrap();
    assert!(!h.entries()[0].summary.chars().any(char::is_control));
    call.complete(ActionOutcome::Cancelled, "", None);
    assert!(!h.commit()[0].chars().any(char::is_control));
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:03 EST | Date: 2026-12-25
