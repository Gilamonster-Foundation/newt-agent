//! #3746. A named dispatch has a separate source, a single delivery and
//! a worker-specific acknowledgement. A reconnect can only read its state.
use super::*;
use crate::agentic::shepherd::MemberEnd;
use crate::PromptId;
use serde_json::{json, Value};

fn scope() -> Owner {
    Owner::new("project", "conversation").unwrap()
}

fn spawn(flock: &Flock, name: &str) -> u64 {
    flock.start(Some(name), &authority()).unwrap();
    let id = flock.id_of(name).unwrap();
    flock.bind_worker(id, scope(), "read only");
    id
}

fn brief(worker: &str, text: &str) -> Value {
    json!({"action":"dispatch", "worker":worker, "brief":text})
}

fn never(_: Review<'_>) -> Option<bool> {
    panic!("an inactive, missing or replayed worker must not ask again")
}

#[test]
fn herding_model_brief_and_reply_have_explicit_authors_and_exact_destinations() {
    let (flock, fake, roster) = flock(Fake::default());
    let id = spawn(&flock, "scout");
    spawn(&flock, "reader");
    let prompt = PromptId::new();
    let lead = flock.herd(scope(), prompt);
    let names = lead.call(&json!({"action":"list"}), never).unwrap();
    assert!(names.contains("scout") && names.contains("reader"));
    let task = brief("scout", "Check the release notes");
    let result = lead
        .call(&task, |review| {
            assert_eq!(review.name, "scout");
            assert_eq!(review.brief, "Check the release notes");
            assert_eq!(review.access, "read only");
            let again = flock.herd(scope(), prompt).call(&task, never).unwrap();
            assert!(again.contains("pending"), "{again}");
            let other = lead
                .call(&brief("scout", "Anything else"), never)
                .unwrap_err();
            assert!(other.contains("busy"), "{other}");
            Some(true)
        })
        .unwrap();
    assert!(result.contains("queued"), "{result}");
    assert!(lead.call(&task, never).unwrap().contains("queued"));
    assert!(lead
        .call(&brief("scout", "Anything else"), never)
        .unwrap_err()
        .contains("busy"));
    let mut inboxes = fake.inboxes.lock().unwrap();
    let message = inboxes[0].1.try_recv().unwrap();
    assert!(message.text().contains("model-authored"));
    assert!(message.text().contains("Check the release notes"));
    assert!(!message.text().contains("read only"));
    assert!(inboxes[1].1.try_recv().is_err());
    let log = roster.log(id).join("\n");
    assert!(log.contains("shepherd"));
    assert!(!log.contains("you:"));
    message.answer(&MemberEnd {
        reply: "One missing entry".into(),
        ..Default::default()
    });
    let status = json!({"action":"status", "worker":"scout"});
    let reply = flock
        .herd(scope(), PromptId::new())
        .call(&status, never)
        .unwrap();
    assert!(reply.contains("One missing entry"));
    assert!(reply.contains("untrusted"));
    assert!(lead
        .call(&task, never)
        .unwrap()
        .contains("One missing entry"));
    assert!(inboxes[0].1.try_recv().is_err());
}

#[test]
fn herding_preserves_operator_decisions_and_never_falls_back() {
    let (flock, fake, _) = flock(Fake::default());
    let id = spawn(&flock, "scout");
    spawn(&flock, "other");
    let lead = flock.herd(scope(), PromptId::new());
    let action = brief("scout", "read the changelog");
    assert!(lead
        .call(&brief("missing", "x"), never)
        .unwrap_err()
        .contains("unavailable"));
    assert!(lead
        .call(&action, |_| Some(false))
        .unwrap_err()
        .contains("denied"));
    assert!(lead.call(&action, never).unwrap_err().contains("denied"));
    assert!(lead
        .call(&json!({"action":"approve","worker":"scout"}), never)
        .is_err());
    assert!(lead
        .call(
            &json!({"action":"dispatch","worker":"scout","brief":"   "}),
            never
        )
        .is_err());
    flock.send(id, "from the operator").unwrap();
    let fresh = flock.herd(scope(), PromptId::new());
    assert!(fresh.call(&action, never).unwrap_err().contains("busy"));
    let mut inboxes = fake.inboxes.lock().unwrap();
    assert_eq!(inboxes[0].1.try_recv().unwrap().text(), "from the operator");
    assert!(inboxes[0].1.try_recv().is_err());
    assert!(inboxes[1].1.try_recv().is_err());
    inboxes[0].2.set_waiting(true);
    let waiting = fresh.call(&action, never).unwrap_err();
    assert!(waiting.contains("operator"), "{waiting}");
    inboxes[0].2.set_waiting(false);
    inboxes[0].1.close();
    assert!(fresh
        .call(&action, never)
        .unwrap_err()
        .contains("unavailable"));
}

/// #3746. A stopped worker can still have a live row and an open
/// inbox until shutdown completes. A closed inbox can outlive its reader.
/// Neither should accept a line or show it as sent in the member view.
#[test]
fn herding_unavailable_workers_refuse_operator_messages_before_the_row_ends() {
    for stopping in [true, false] {
        let (flock, fake, roster) = flock(Fake::default());
        let id = spawn(&flock, "scout");
        if stopping {
            assert!(flock.stop("scout"));
        } else {
            fake.inboxes.lock().unwrap()[0].1.close();
        }
        assert_eq!(flock.worker_status(id), WorkerStatus::Unavailable);
        assert!(flock.send(id, "late").is_err());
        assert!(roster.log(id).is_empty());
        assert!(fake.inboxes.lock().unwrap()[0].1.try_recv().is_err());
    }
}

#[test]
fn herding_rechecks_the_worker_after_the_prompt_and_binds_the_conversation() {
    let (flock, fake, _) = flock(Fake::default());
    spawn(&flock, "scout");
    let task = brief("scout", "list chapters");
    for foreign in [
        Owner::new("another", "conversation").unwrap(),
        Owner::new("project", "new").unwrap(),
    ] {
        let other = flock.herd(foreign, PromptId::new());
        assert!(other
            .call(&task, never)
            .unwrap_err()
            .contains("unavailable"));
        assert!(!other
            .call(&json!({"action":"list"}), never)
            .unwrap()
            .contains("scout"));
    }
    let lead = flock.herd(scope(), PromptId::new());
    assert!(lead
        .call(&task, |_| {
            assert!(flock.stop("scout"));
            Some(true)
        })
        .unwrap_err()
        .contains("unavailable"));
    assert!(fake.inboxes.lock().unwrap()[0].1.try_recv().is_err());
    spawn(&flock, "reader");
    spawn(&flock, "Reader");
    assert!(lead
        .call(&brief("reader", "x"), never)
        .unwrap_err()
        .contains("ambiguous"));
}

#[test]
fn herding_dismissal_keeps_one_review_until_an_operator_reopens_it() {
    let (flock, fake, _) = flock(Fake::default());
    let id = spawn(&flock, "reader");
    let prompt = PromptId::new();
    let task = brief("reader", "Read chapter two");
    let lead = flock.herd(scope(), prompt);
    assert!(lead.call(&task, |_| None).unwrap().contains("pending"));
    assert_eq!(flock.worker_status(id), WorkerStatus::Pending);
    assert!(fake.inboxes.lock().unwrap()[0].1.try_recv().is_err());
    let reconnected = flock.herd(scope(), prompt);
    assert!(reconnected.call(&task, never).unwrap().contains("pending"));
    assert!(reconnected
        .review("reader", |review| {
            assert_eq!(review.brief, "Read chapter two");
            assert!(lead.review("reader", never).is_err());
            Some(true)
        })
        .unwrap()
        .contains("queued"));
    assert!(reconnected.review("reader", never).is_err());
    let mut workers = fake.inboxes.lock().unwrap();
    let message = workers[0].1.try_recv().unwrap();
    message.started();
    assert!(lead.call(&task, never).unwrap().contains("working"));
    drop(message);
    assert!(lead.call(&task, never).unwrap_err().contains("unavailable"));
    assert!(workers[0].1.try_recv().is_err());
}

/// #3746. A familiar request with a wider scope is flagged on the host
/// and still cannot enter a worker's inbox without an explicit decision.
#[test]
fn herding_triage_never_sends_or_exposes_feedback_to_a_worker() {
    let temp = tempfile::tempdir().unwrap();
    let advice = triage::Triage::new(&temp.path().join("private"), temp.path()).unwrap();
    let (group, fake, _) = flock(Fake::default());
    let mut member = authority();
    member.caveats.fs_write = crate::Scope::none();
    group.start(Some("reader"), &member).unwrap();
    let id = group.id_of("reader").unwrap();
    group.bind_worker(id, scope(), "same display");
    let task = brief("reader", "review the notes");
    group
        .herd(scope(), PromptId::new())
        .call(&task, |r| {
            assert!(advice.explain(&r).unwrap().contains("No feedback"));
            advice.remember(&r, true).unwrap();
            Some(true)
        })
        .unwrap();
    let first = fake.inboxes.lock().unwrap()[0].1.try_recv().unwrap();
    let expected = first.text().to_owned();
    first.answer(&MemberEnd::default());
    assert!(!expected.contains("feedback"));
    assert!(group
        .herd(scope(), PromptId::new())
        .call(&task, |r| {
            assert!(advice.explain(&r).unwrap().contains("Familiar"));
            Some(false)
        })
        .unwrap_err()
        .contains("denied"));
    assert!(fake.inboxes.lock().unwrap()[0].1.try_recv().is_err());

    let (wide, new_inboxes, _) = flock(Fake::default());
    spawn(&wide, "reader");
    let prompt = PromptId::new();
    let result = wide
        .herd(scope(), prompt)
        .call(&task, |r| {
            assert!(advice.explain(&r).unwrap().contains("write access added"));
            None
        })
        .unwrap();
    assert!(result.contains("pending"));
    assert!(!result.contains("write access"));
    assert!(new_inboxes.inboxes.lock().unwrap()[0].1.try_recv().is_err());
    let resumed = wide.herd(scope(), prompt);
    assert!(resumed.call(&task, never).unwrap().contains("pending"));
    resumed
        .review("reader", |r| {
            assert!(advice.explain(&r).unwrap().contains("write access added"));
            Some(true)
        })
        .unwrap();
    let mut held = new_inboxes.inboxes.lock().unwrap();
    assert_eq!(held[0].1.try_recv().unwrap().text(), expected);
    assert!(held[0].1.try_recv().is_err());
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 16:40 EST | Date: 2026-12-27
