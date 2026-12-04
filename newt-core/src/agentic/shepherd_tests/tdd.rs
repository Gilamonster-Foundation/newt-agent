//! Red and green steps (#3486): the harness checks what kind of step it is.
use super::*;

fn role(name: &str) -> StepRole {
    let text = BUNDLED_STEP_ROLES
        .iter()
        .find(|(bundled, _)| *bundled == name)
        .unwrap()
        .1;
    StepRole {
        name: name.to_string(),
        profile: RoleProfile::parse(text).unwrap(),
        id: RawContentId::from_content(text.as_bytes()),
    }
}

fn red_green(host: FakeHost, roster: &Arc<Roster>) -> (ShepherdRunner, Arc<FakeHost>, Plan) {
    let (runner, host) = runner(host, roster);
    let runner = runner.with_step_roles(std::collections::BTreeMap::from([
        ("step-1".to_string(), role("tdd-red")),
        ("step-2".to_string(), role("tdd-green")),
    ]));
    let steps = [
        StepSpec {
            description: "Write a failing test for the feature".into(),
            verify: Some("cargo test feature".into()),
            role: Some("tdd-red".into()),
        },
        StepSpec {
            description: "Make the test pass".into(),
            verify: Some("cargo test feature".into()),
            role: Some("tdd-green".into()),
        },
    ];
    (runner, host, plan_from_steps(None, &steps))
}

/// #3486: a red step lands only when it changed test files alone and its
/// check FAILS; the green step after it lands when its check passes.
#[tokio::test]
async fn red_lands_on_a_failing_check_and_green_on_a_passing_one() {
    let roster = roster();
    let mut host = FakeHost::new(&roster);
    host.step_coders = vec![
        Coder::WritesFile("tests/feature_test.rs"),
        Coder::WritesFile("src/feature.rs"),
    ];
    host.exits = vec![101, 0];
    let (runner, host, mut plan) = red_green(host, &roster);

    let run = run_plan(&mut plan, &Caveats::top(), &runner).await;

    assert!(run.complete, "{run:?}");
    assert_eq!(host.state.lock().unwrap().landed.len(), 2);
    // The red step's reviewer is told its check is meant to fail.
    let briefs: Vec<String> = host
        .state
        .lock()
        .unwrap()
        .seats
        .iter()
        .filter(|(role, ..)| role == "reviewer")
        .map(|(_, _, brief)| brief.clone())
        .collect();
    assert!(briefs[0].contains("exited 101"), "{}", briefs[0]);
    assert!(briefs[0].contains("This is a red step"), "{}", briefs[0]);
    assert!(!briefs[1].contains("This is a red step"), "{}", briefs[1]);
}

/// #3486: a red step whose check passes asserts nothing new, and one that
/// changes the code under test is not a red step: both go back.
#[tokio::test]
async fn red_is_sent_back_when_its_check_passes_or_it_changes_code() {
    for (coder, exit, why) in [
        (
            Coder::WritesFile("tests/feature_test.rs"),
            0,
            "a red step's check must fail",
        ),
        (
            Coder::WritesFile("src/feature.rs"),
            101,
            "changes only test files",
        ),
    ] {
        let roster = roster();
        let mut host = FakeHost::new(&roster);
        host.coder = vec![coder];
        host.exits = vec![exit];
        let (runner, host, mut plan) = red_green(host, &roster);
        let run = run_plan(&mut plan, &Caveats::top(), &runner).await;
        assert!(!run.complete);
        let consult = run.failed.expect("the planner is told");
        assert!(consult.contains(why), "{why}: {consult}");
        assert!(host.state.lock().unwrap().landed.is_empty());
    }
}

/// #3486: green makes the red step's test pass without touching it.
#[tokio::test]
async fn green_is_sent_back_when_it_changes_the_red_test() {
    let roster = roster();
    let mut host = FakeHost::new(&roster);
    host.step_coders = vec![
        Coder::WritesFile("tests/feature_test.rs"),
        Coder::WritesFile("tests/feature_test.rs"),
    ];
    host.exits = vec![101, 0];
    let (runner, host, mut plan) = red_green(host, &roster);

    let run = run_plan(&mut plan, &Caveats::top(), &runner).await;

    assert!(!run.complete);
    let consult = run.failed.expect("the planner is told");
    assert!(consult.contains("without changing it"), "{consult}");
    assert!(consult.contains("tests/feature_test.rs"), "{consult}");
    assert_eq!(host.state.lock().unwrap().landed.len(), 1);
}

/// #3486: a legacy role names no step-kind gate, so a failing check still
/// fails and any file may change.
#[test]
fn a_legacy_role_runs_no_step_kind_gate() {
    let coder = Roles::bundled().coder;
    for gate in [
        PostGate::CheckFails,
        PostGate::TestFilesOnly,
        PostGate::TestsUnchanged,
    ] {
        assert!(!coder.names_gate(gate), "{gate:?}");
    }
    let legacy = RoleProfile::parse("Just a prompt.").unwrap();
    assert!(!legacy.names_gate(PostGate::CheckFails));
}

#[test]
fn test_paths_are_recognized_by_data() {
    for path in [
        "tests/feature.rs",
        "newt-core/tests/routing.rs",
        "newt-core/src/agentic/shepherd_tests.rs",
        "newt-core/src/agentic/shepherd_tests/tdd.rs",
        "newt-core/src/shell_inspect/tests.rs",
        "web/app.test.ts",
        "pkg/test_cli.py",
    ] {
        assert!(crate::role_profile::is_test_path(path), "{path}");
    }
    for path in [
        "src/feature.rs",
        "newt-core/src/agentic/shepherd.rs",
        "docs/testing.md",
    ] {
        assert!(!crate::role_profile::is_test_path(path), "{path}");
    }
    // Live: `cargo test` wrote Cargo.lock in the red step's worktree.
    for path in ["Cargo.lock", "web/package-lock.json", "go.sum"] {
        assert!(crate::role_profile::red_may_change(path), "{path}");
    }
    assert!(!crate::role_profile::red_may_change("src/Cargo.lock.rs"));
    // Codex review of #3487: whole components, never substrings.
    for path in [
        "src/contests/scoring.rs",
        "src/latest_value.rs",
        "src/attest.rs",
    ] {
        assert!(!crate::role_profile::is_test_path(path), "{path}");
    }
}

/// #3486: the shipped red and green roles resolve with no operator file.
#[test]
fn bundled_step_roles_resolve_without_an_operator_file() {
    let roles = resolve_step_roles(
        &[StepSpec {
            description: "Write a failing test".into(),
            verify: None,
            role: Some("tdd-red".into()),
        }],
        None,
        &Roles::bundled().coder,
    )
    .unwrap();
    assert!(roles["step-1"].profile.names_gate(PostGate::CheckFails));
    assert!(roles["step-1"].profile.names_gate(PostGate::TestFilesOnly));
}

/// Codex review of #3487: a red step with no check cannot land on the
/// reviewer's word alone.
#[tokio::test]
async fn a_red_step_with_no_check_is_blocked() {
    let roster = roster();
    let mut host = FakeHost::new(&roster);
    host.step_coders = vec![Coder::WritesFile("tests/feature_test.rs")];
    let (runner, host) = runner(host, &roster);
    let runner = runner.with_step_roles(std::collections::BTreeMap::from([(
        "step-1".to_string(),
        role("tdd-red"),
    )]));
    let mut plan = plan_from_steps(
        None,
        &[StepSpec {
            description: "Write a failing test".into(),
            verify: None,
            role: Some("tdd-red".into()),
        }],
    );
    let run = run_plan(&mut plan, &Caveats::top(), &runner).await;
    assert!(!run.complete);
    assert!(host.state.lock().unwrap().landed.is_empty());
    let trial = &runner.trials().0[0].node.payload;
    assert!(trial.verdict.reasons.contains("needs a check that fails"));
}

/// Codex review of #3487: the green step runs the red step's check too,
/// and renaming the red test away is a change to it.
#[tokio::test]
async fn green_runs_the_red_check_and_may_not_rename_the_red_test() {
    let roster = roster();
    let mut host = FakeHost::new(&roster);
    host.step_coders = vec![
        Coder::WritesFile("tests/feature_test.rs"),
        Coder::WritesFile("src/feature.rs"),
    ];
    host.exits = vec![101, 0, 0];
    let (runner, _host) = runner(host, &roster);
    let runner = runner.with_step_roles(std::collections::BTreeMap::from([
        ("step-1".to_string(), role("tdd-red")),
        ("step-2".to_string(), role("tdd-green")),
    ]));
    let mut plan = plan_from_steps(
        None,
        &[
            StepSpec {
                description: "Write a failing test".into(),
                verify: Some("cargo test feature".into()),
                role: Some("tdd-red".into()),
            },
            StepSpec {
                description: "Make it pass".into(),
                verify: Some("cargo check".into()),
                role: Some("tdd-green".into()),
            },
        ],
    );
    let run = run_plan(&mut plan, &Caveats::top(), &runner).await;
    assert!(run.complete, "{run:?}");
    let trials = runner.trials().0;
    let green: Vec<&str> = trials
        .iter()
        .find(|t| t.node.payload.step == "step-2")
        .unwrap()
        .node
        .payload
        .checks
        .iter()
        .map(|c| c.command.as_str())
        .collect();
    assert_eq!(green, ["cargo check", "cargo test feature"]);

    let renamed = "diff --git a/tests/feature_test.rs b/fixtures/feature.rs\n\
                   similarity index 100%\n\
                   rename from tests/feature_test.rs\n\
                   rename to fixtures/feature.rs\n";
    let paths = touched_paths(renamed);
    assert!(paths.contains("tests/feature_test.rs"), "{paths:?}");
    assert!(paths.contains("fixtures/feature.rs"), "{paths:?}");
}

/// Codex review of #3487: a role newt ships runs within the coder seat's
/// authority and tools, and a role that inherits gates gets no step kind.
#[test]
fn bundled_roles_narrow_to_the_coder_seat() {
    let mut coder = Roles::bundled().coder;
    coder.tools = Some(vec!["read_file".into(), "edit_file".into()]);
    coder.caveats = RoleProfile::parse(
        "+++\nrole = \"x\"\n[caveats]\nfs_read = \"all\"\nfs_write = \"all\"\nexec = \"none\"\nnet = \"none\"\n+++\nx",
    )
    .unwrap()
    .caveats;
    let mut gates = coder.gates.clone().unwrap_or_default();
    gates.post.insert(PostGate::CheckFails);
    coder.gates = Some(gates);
    let roles = resolve_step_roles(
        &[StepSpec {
            description: "Make it pass".into(),
            verify: None,
            role: Some("tdd-green".into()),
        }],
        None,
        &coder,
    )
    .unwrap();
    let green = &roles["step-1"].profile;
    assert!(green
        .tools
        .as_ref()
        .unwrap()
        .iter()
        .all(|t| t == "read_file" || t == "edit_file"));
    assert!(!crate::agentic::shepherd::build_grant::role_allows_build(
        green
    ));
    assert!(!green.names_gate(PostGate::CheckFails));

    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("plain.md"), "Just a prompt.").unwrap();
    let roles = resolve_step_roles(
        &[StepSpec {
            description: "Do it".into(),
            verify: None,
            role: Some("plain".into()),
        }],
        Some(dir.path()),
        &coder,
    )
    .unwrap();
    assert!(!roles["step-1"].profile.names_gate(PostGate::CheckFails));
}

/// Codex review of #3487: a green step in a run that did not see its red
/// step land (a resumed run) may change no test file at all.
#[tokio::test]
async fn a_resumed_green_step_may_change_no_test_file() {
    let roster = roster();
    let mut host = FakeHost::new(&roster);
    host.step_coders = vec![Coder::WritesFile("tests/feature_test.rs")];
    host.exits = vec![0, 0, 0];
    let (runner, host) = runner(host, &roster);
    let runner = runner.with_step_roles(std::collections::BTreeMap::from([(
        "step-1".to_string(),
        role("tdd-green"),
    )]));
    let mut plan = plan_from_steps(
        None,
        &[StepSpec {
            description: "Make it pass".into(),
            verify: Some("cargo test feature".into()),
            role: Some("tdd-green".into()),
        }],
    );
    run_plan(&mut plan, &Caveats::top(), &runner).await;
    assert!(host.state.lock().unwrap().landed.is_empty());
    let trial = &runner.trials().0[0].node.payload;
    assert!(
        trial.verdict.reasons.contains("tests/feature_test.rs"),
        "{}",
        trial.verdict.reasons
    );
}
