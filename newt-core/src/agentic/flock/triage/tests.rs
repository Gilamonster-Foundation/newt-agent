//! Decision hints tested with private, disposable operator stores.

use super::*;
use crate::agentic::flock::{MemberAuthority, Review};
use crate::Scope;
use tempfile::TempDir;

fn fixture() -> (TempDir, Triage) {
    let root = TempDir::new().unwrap();
    let state = root.path().join("state");
    let workspace = root.path().join("project-a");
    std::fs::create_dir(&workspace).unwrap();
    let store = Triage::new(&state, &workspace).unwrap();
    (root, store)
}

fn member() -> MemberAuthority {
    let mut caveats = crate::Caveats::top();
    caveats.fs_write = Scope::none();
    MemberAuthority {
        caveats,
        route: Default::default(),
        destination: "unique-model-destination".into(),
        tools: vec!["read_file".into()],
    }
}

fn review(member: &MemberAuthority) -> Review<'static> {
    Review {
        name: "reader",
        route: "private-route",
        access: "private-file-name",
        brief: "read private-file-name",
        profile: Profile::capture(member).ok(),
    }
}

/// #3746. Windows reports a missing child below a file as NotFound.
/// Only a fresh store can give the operator an empty feedback list.
#[test]
fn herding_feedback_distinguishes_absence_from_a_blocked_directory() {
    let (root, store) = fixture();
    let state = root.path().join("state");
    assert!(store.inspect().unwrap().is_empty());
    assert!(!state.exists());
    std::fs::write(&state, "keep").unwrap();
    assert!(store.inspect().is_err());
    assert_eq!(std::fs::read(&state).unwrap(), b"keep");
    std::fs::remove_file(&state).unwrap();
    std::fs::create_dir(&state).unwrap();
    std::fs::write(state.join("herding"), "keep").unwrap();
    assert!(store.inspect().is_err());
}

/// #3746. A directory that cannot record advice must not present an
/// empty history to the operator. Keep the writer's directory rule.
#[cfg(unix)]
#[test]
fn herding_feedback_requires_the_same_directory_for_reading_and_recording() {
    let (root, store) = fixture();
    let state = root.path().join("state");
    std::fs::create_dir(&state).unwrap();
    std::os::unix::fs::symlink(root.path(), state.join("herding")).unwrap();
    assert!(store.inspect().is_err());
    assert!(store.remember(&review(&member()), true).is_err());
}

/// #3746. Only a verified active observation can make a request familiar.
/// Corrections, retractions and contradictions must be visible on reopen.
#[test]
fn herding_feedback_changes_confidence_and_survives_restart() {
    let (root, store) = fixture();
    let request = review(&member());
    let reopen =
        || Triage::new(&root.path().join("state"), &root.path().join("project-a")).unwrap();
    let before = store.explain(&request).unwrap();
    assert!(before.contains("No feedback"));
    let first = store.remember(&request, true).unwrap();
    assert!(reopen().explain(&request).unwrap().contains("Familiar"));
    store.edit(Edit::Retract(&first)).unwrap();
    assert_eq!(reopen().explain(&request).unwrap(), before);
    assert!(store.edit(Edit::Correct(&first, true)).is_err());
    let second = store.remember(&request, false).unwrap();
    assert!(reopen().explain(&request).unwrap().contains("Denied"));
    store.edit(Edit::Correct(&second, true)).unwrap();
    assert!(reopen().explain(&request).unwrap().contains("Familiar"));
    assert_eq!(store.inspect().unwrap().len(), 1);
    let contrary = store.remember(&request, false).unwrap();
    let mixed = reopen().explain(&request).unwrap();
    assert!(
        mixed.contains("Mixed") && mixed.contains("1 approved") && mixed.contains("1 denied"),
        "{mixed}"
    );
    store.edit(Edit::Forget(&contrary)).unwrap();
    assert!(reopen().inspect().unwrap().is_empty());
    assert_eq!(reopen().explain(&request).unwrap(), before);
    store.remember(&request, false).unwrap();
    assert!(reopen().explain(&request).unwrap().contains("Denied"));
    store.edit(Edit::Reset).unwrap();
    assert_eq!(reopen().explain(&request).unwrap(), before);
    assert!(reopen().inspect().unwrap().is_empty());
    store.remember(&request, true).unwrap();
    assert!(reopen().explain(&request).unwrap().contains("Familiar"));
}

/// #3746. Keep the exact work, route, limits and exposed tools separate.
/// Two identically rendered labels can name different destinations.
#[test]
fn herding_feedback_names_changed_access_and_records_no_brief_or_paths() {
    let (_root, store) = fixture();
    let request = review(&member());
    store.remember(&request, true).unwrap();
    let mut wider = member();
    wider.caveats.fs_write = Scope::only(["private-file-name".into()]);
    wider.destination = "changed-destination".into();
    wider.tools.push("write_file".into());
    let mut changed = review(&wider);
    changed.brief = "edit private-file-name";
    let hint = store.explain(&changed).unwrap();
    for part in ["write access added", "route", "tools", "brief"] {
        assert!(hint.contains(part), "{hint}");
    }
    assert!(!hint.contains("Familiar"));
    let mut same = review(&member());
    same.name = "reviewer";
    assert!(store.explain(&same).unwrap().contains("No feedback"));
    let body = std::fs::read_to_string(&store.path).unwrap();
    for private in [
        "private-route",
        "private-file-name",
        "unique-model-destination",
        "project-a",
        "read_file",
    ] {
        assert!(!body.contains(private), "{private}");
    }
    let seen = store.inspect().unwrap().join(" ");
    assert!(
        seen.contains("reader") && seen.contains("approved") && seen.contains("read only"),
        "{seen}"
    );
}

/// #3746. A comparison with the most recent brief used to show
/// that brief's editable ID beside the assessment of a different one.
/// Only the matching decision should be offered for correction.
#[test]
fn herding_feedback_identifies_the_latest_exact_decision() {
    let (root, store) = fixture();
    let request = review(&member());
    let mut other = review(&member());
    other.brief = "summarize chapters";
    let older = store.remember(&request, true).unwrap();
    let matching = store.remember(&request, false).unwrap();
    let different = store.remember(&other, false).unwrap();
    let advice = store.explain(&request).unwrap();
    assert!(advice.contains("brief changed") && advice.contains("Mixed feedback"));
    assert!(advice.contains(&matching), "{advice}");
    assert!(!advice.contains(&different) && !advice.contains(&older));
    assert!(advice.contains("/flock triage help"));
    store.edit(Edit::Retract(&matching)).unwrap();
    let reopened = Triage::new(&root.path().join("state"), &root.path().join("project-a")).unwrap();
    let after = reopened.explain(&request).unwrap();
    assert!(after.contains(&older) && !after.contains(&matching));
    assert!(reopened.explain(&other).unwrap().contains(&different));
    reopened.edit(Edit::Forget(&older)).unwrap();
    let gone = reopened.explain(&request).unwrap();
    assert!(gone.contains("brief changed") && !gone.contains(&different));
}

/// #3746. A correction is local to one brief. A stale or ambiguous
/// selector never applies to some other entry.
#[test]
fn herding_feedback_edits_never_grant_or_change_other_briefs() {
    let (_root, store) = fixture();
    let request = review(&member());
    let mut other = review(&member());
    other.brief = "summarize chapters";
    let first = store.remember(&request, true).unwrap();
    store.remember(&other, false).unwrap();
    assert!(store.edit(Edit::Retract("b")).is_err());
    assert!(store.edit(Edit::Correct("missing-entry", true)).is_err());
    store.edit(Edit::Forget(&first)).unwrap();
    assert_eq!(store.inspect().unwrap().len(), 1);
    assert!(store.explain(&other).unwrap().contains("Denied"));
    assert!(!store.explain(&request).unwrap().contains("Familiar"));
}

/// #3746. A valid history from another workspace cannot supply advice here.
#[test]
fn herding_feedback_rejects_a_valid_journal_from_another_workspace() {
    let (root, store) = fixture();
    let request = review(&member());
    let b = root.path().join("project-b");
    std::fs::create_dir(&b).unwrap();
    let other = Triage::new(&root.path().join("state"), &b).unwrap();
    store.remember(&request, true).unwrap();
    assert!(other.explain(&request).unwrap().contains("No feedback"));
    for source in [&store.path, &journal::head_path(&store.path)] {
        std::fs::copy(
            source,
            other.path.with_extension(source.extension().unwrap()),
        )
        .unwrap();
    }
    assert!(other.explain(&request).is_err());
    assert!(other.remember(&request, false).is_err());
    assert!(store.explain(&request).unwrap().contains("Familiar"));
}

/// #3746. Missing or edited records cannot resurrect retracted advice.
/// Even a silent failure to publish a new head makes history unavailable.
#[test]
fn herding_feedback_reads_the_verified_chain_before_advising_or_extending() {
    let (_root, store) = fixture();
    let request = review(&member());
    let first = store.remember(&request, true).unwrap();
    let prior = std::fs::read_to_string(&store.path).unwrap();
    store.edit(Edit::Retract(&first)).unwrap();
    let latest = std::fs::read_to_string(&store.path).unwrap();
    for broken in [
        prior,
        latest.replace("reader", "writer"),
        format!("{latest}bad line\n"),
    ] {
        std::fs::write(&store.path, &broken).unwrap();
        assert!(store.explain(&request).is_err());
        assert!(store.remember(&request, false).is_err());
        assert_eq!(std::fs::read_to_string(&store.path).unwrap(), broken);
    }
    std::fs::write(&store.path, latest).unwrap();
    std::fs::write(journal::head_path(&store.path), "").unwrap();
    assert!(store.inspect().is_err());
}

/// #3746. An append must not cause the next read to reject a previously
/// readable workspace. Use JSON spacing to reach the boundary with one
/// genuine decision, without replaying thousands of unrelated decisions.
#[test]
fn herding_feedback_keeps_prior_decisions_readable_at_capacity() {
    let (root, store) = fixture();
    let request = review(&member());
    store.remember(&request, true).unwrap();
    let mut body = std::fs::read_to_string(&store.path).unwrap();
    assert_eq!(body.pop(), Some('\n'));
    let room = usize::try_from(MAX_BYTES).unwrap() - 1 - body.len();
    body.extend(std::iter::repeat_n(' ', room));
    body.push('\n');
    std::fs::write(&store.path, &body).unwrap();
    let prior = store.inspect().unwrap();
    assert_eq!(prior.len(), 1);

    let saved = store.remember(&request, false);
    let reopened = Triage::new(&root.path().join("state"), &root.path().join("project-a")).unwrap();
    let active = reopened.inspect().expect("a save left history unreadable");
    assert!(saved.is_err());
    assert_eq!(active, prior);
    assert_eq!(std::fs::read_to_string(&store.path).unwrap(), body);
    let id = RawContentId::from_content(body.as_bytes());
    let archive = store.path.with_extension(format!("{id}.archive"));
    // A failed archive must leave the live decisions and head alone.
    std::fs::write(&archive, "unrelated data").unwrap();
    assert!(reopened.edit(Edit::Reset).is_err());
    assert_eq!(reopened.inspect().unwrap(), prior);
    assert_eq!(std::fs::read_to_string(&archive).unwrap(), "unrelated data");
    std::fs::remove_file(&archive).unwrap();
    reopened.edit(Edit::Reset).unwrap();
    assert_eq!(std::fs::read_to_string(&archive).unwrap(), body);
    let (_, fresh) = reopened.verified().unwrap();
    assert_eq!(fresh.len(), 1);
    assert!(matches!(fresh[0].node.payload().change, Change::Archived(key) if key == id));
    assert!(store.inspect().unwrap().is_empty());
    store.remember(&request, false).unwrap();
    assert!(reopened
        .explain(&request)
        .unwrap()
        .contains("Denied before"));
}

#[test]
fn herding_feedback_expires_and_does_not_trust_future_records() {
    let (_root, store) = fixture();
    let request = review(&member());
    store.remember(&request, true).unwrap();
    // #3746. Directory creation and locking can take longer than the
    // old two-second allowance. Exercise both exact journal boundaries.
    let (_, lines) = store.verified().unwrap();
    let recorded = lines[0].node.payload().at;
    assert!(store.active_at(recorded - 1).unwrap().is_empty());
    assert_eq!(store.active_at(recorded).unwrap().len(), 1);
    assert_eq!(store.active_at(recorded + LIFETIME - 1).unwrap().len(), 1);
    assert!(store.active_at(recorded + LIFETIME).unwrap().is_empty());
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 16:40 EST | Date: 2026-12-27
