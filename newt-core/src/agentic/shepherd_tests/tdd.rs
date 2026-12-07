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

both!(red_lands_on_a_failing_check_and_green_on_a_passing_one);
/// #3486: a red step lands only when it changed test files alone and its
/// check FAILS; the green step after it lands when its check passes.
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

both!(red_is_sent_back_when_its_check_passes_or_it_changes_code);
/// #3486: a red step whose check passes asserts nothing new, and one that
/// changes the code under test is not a red step: both go back.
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

both!(green_is_sent_back_when_it_changes_the_red_test);
/// #3486: green makes the red step's test pass without touching it.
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
    assert!(consult.contains("without changing any test"), "{consult}");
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
            verify: Some("cargo test".into()),
            role: Some("tdd-red".into()),
        }],
        None,
        &Roles::bundled().coder,
    )
    .unwrap();
    assert!(roles["step-1"].profile.names_gate(PostGate::CheckFails));
    assert!(roles["step-1"].profile.names_gate(PostGate::TestFilesOnly));
}

both!(a_red_step_with_no_check_is_blocked);
/// Codex review of #3487: a red step with no check cannot land on the
/// reviewer's word alone.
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
    assert!(
        trial.verdict.reasons.contains("runs its own check"),
        "{}",
        trial.verdict.reasons
    );
}

/// Codex review of #3487: at approval, a red step needs a check, and the
/// green step after it runs that same check; a rename touches both paths.
#[test]
fn red_and_green_checks_are_fixed_at_approval() {
    let spec = |description: &str, verify: Option<&str>, role: &str| StepSpec {
        description: description.into(),
        verify: verify.map(Into::into),
        role: Some(role.into()),
    };
    let coder = Roles::bundled().coder;
    let resolve = |steps: &[StepSpec]| resolve_step_roles(steps, None, &coder);
    let red = spec(
        "Write a failing test",
        Some("cargo test feature"),
        "tdd-red",
    );
    assert!(resolve(&[
        red.clone(),
        spec("Make it pass", Some("cargo test feature"), "tdd-green")
    ])
    .is_ok());
    let error = resolve(&[
        red.clone(),
        spec("Make it pass", Some("cargo check"), "tdd-green"),
    ])
    .unwrap_err();
    assert!(error.contains("runs the check of each red step"), "{error}");
    let error = resolve(&[spec("Write a failing test", None, "tdd-red")]).unwrap_err();
    assert!(error.contains("needs a verify command"), "{error}");

    // Every red step since the last green: `red(A), red(B), green(B)` leaves
    // A's test unchecked.
    let error = resolve(&[
        spec("Test A", Some("cargo test a"), "tdd-red"),
        spec("Test B", Some("cargo test b"), "tdd-red"),
        spec("Make B pass", Some("cargo test b"), "tdd-green"),
    ])
    .unwrap_err();
    assert!(error.contains("`cargo test a`"), "{error}");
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
        &[
            StepSpec {
                description: "Write the test".into(),
                verify: Some("cargo test".into()),
                role: Some("tdd-red".into()),
            },
            StepSpec {
                description: "Make it pass".into(),
                verify: Some("cargo test".into()),
                role: Some("tdd-green".into()),
            },
        ],
        None,
        &coder,
    )
    .unwrap();
    let green = &roles["step-2"].profile;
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
    // An operator role that names no tools gets the coder seat's, not all.
    assert_eq!(
        roles["step-1"].profile.tools.as_deref(),
        Some(&["read_file".to_string(), "edit_file".to_string()][..])
    );
}

both!(a_resumed_green_step_may_change_no_test_file);
/// Codex review of #3487: a green step in a run that did not see its red
/// step land (a resumed run) may change no test file at all.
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

both!(a_step_role_is_narrowed_by_the_coder_seat);
/// Codex review of #3487: a step's role never adds authority. A coder seat
/// that may not build, or may not write, holds for a red or green step too.
async fn a_step_role_is_narrowed_by_the_coder_seat() {
    let roster = roster();
    let mut host = FakeHost::new(&roster);
    host.step_coders = vec![Coder::WritesFile("tests/feature_test.rs")];
    host.exits = vec![101];
    let host = Arc::new(host);
    let mut roles = Roles::bundled();
    roles.coder.caveats = None;
    let mut gates = roles.coder.gates.clone().unwrap_or_default();
    gates.pre.insert(PreGate::ReadOnly);
    roles.coder.gates = Some(gates);
    let runner = ShepherdRunner::new(
        Arc::clone(&host) as Arc<dyn MemberHost>,
        roles,
        Arc::clone(&roster),
        Presence::Prompt,
        SeatRoutes::default(),
    )
    .with_script(script_mode())
    .with_step_roles(std::collections::BTreeMap::from([(
        "step-1".to_string(),
        role("tdd-red"),
    )]));
    let specs = [StepSpec {
        description: "Write a failing test".into(),
        verify: Some("cargo test feature".into()),
        role: Some("tdd-red".into()),
    }];
    let runner = runner.with_approved_checks(approved_checks(&specs));
    let mut plan = plan_from_steps(None, &specs);
    run_plan(&mut plan, &Caveats::top(), &runner).await;
    let state = host.state.lock().unwrap();
    assert!(
        state.build_grants[0].is_none(),
        "the coder seat may not build"
    );
    assert_eq!(
        state.seats[0].1.fs_write,
        Scope::none(),
        "the coder seat is read-only"
    );
}

both!(a_green_step_never_runs_the_repository_default);
/// Codex review of #3487: a green step whose own check did not reach the
/// run (withheld in full-auto) does not fall back to the repository default,
/// which proves nothing about the red test.
async fn a_green_step_never_runs_the_repository_default() {
    let roster = roster();
    let mut host = FakeHost::new(&roster);
    host.default_check = Some("cargo check".into());
    host.step_coders = vec![Coder::WritesFile("src/feature.rs")];
    host.exits = vec![0];
    let (runner, host) = runner(host, &roster);
    let runner = runner.with_step_roles(std::collections::BTreeMap::from([(
        "step-1".to_string(),
        role("tdd-green"),
    )]));
    let mut plan = plan_from_steps(
        None,
        &[StepSpec {
            description: "Make it pass".into(),
            verify: None,
            role: Some("tdd-green".into()),
        }],
    );
    run_plan(&mut plan, &Caveats::top(), &runner).await;
    assert!(host.state.lock().unwrap().landed.is_empty());
    let trial = &runner.trials().0[0].node.payload;
    assert!(trial.checks.is_empty(), "the default did not run");
    assert!(
        trial.verdict.reasons.contains("runs its own check"),
        "{}",
        trial.verdict.reasons
    );
}

both!(a_red_step_that_changes_only_a_lockfile_is_sent_back);
/// Codex review of #3487: a red step that changes only a lockfile adds no
/// test, whatever its check says.
async fn a_red_step_that_changes_only_a_lockfile_is_sent_back() {
    let roster = roster();
    let mut host = FakeHost::new(&roster);
    host.step_coders = vec![Coder::WritesFile("Cargo.lock")];
    host.exits = vec![101, 101, 101];
    let (runner, host) = runner(host, &roster);
    let runner = runner.with_step_roles(std::collections::BTreeMap::from([(
        "step-1".to_string(),
        role("tdd-red"),
    )]));
    let mut plan = plan_from_steps(
        None,
        &[StepSpec {
            description: "Write a failing test".into(),
            verify: Some("cargo test feature".into()),
            role: Some("tdd-red".into()),
        }],
    );
    run_plan(&mut plan, &Caveats::top(), &runner).await;
    assert!(host.state.lock().unwrap().landed.is_empty());
    let trial = &runner.trials().0[0].node.payload;
    assert!(
        trial.verdict.reasons.contains("changed none"),
        "{}",
        trial.verdict.reasons
    );
}

/// Codex review of #3487: a resumed run checks the whole plan, and a done
/// step whose role file is gone does not stop the steps still to run.
#[test]
fn a_resumed_plan_is_checked_whole_and_a_gone_role_does_not_stop_it() {
    let spec = |description: &str, verify: &str, role: &str| StepSpec {
        description: description.into(),
        verify: Some(verify.into()),
        role: Some(role.into()),
    };
    let coder = Roles::bundled().coder;
    let dir = tempfile::tempdir().unwrap();
    let plan = [
        spec("Audit", "true", "auditor-gone"),
        spec("Write the test", "cargo test a", "tdd-red"),
        spec("Make it pass", "cargo test a", "tdd-green"),
    ];
    assert!(check_step_kinds(&plan, Some(dir.path()), &coder).is_ok());
    let mut replanned = plan.clone();
    replanned[2].verify = Some("cargo test b".into());
    assert!(check_step_kinds(&replanned, Some(dir.path()), &coder).is_err());
}

/// Codex review of #3487: a green step needs a red step before it, so a
/// replan that drops or moves the landed red step cannot pair green with an
/// unrelated check; a lockfile under `tests/` is not a test.
#[test]
fn a_green_step_needs_a_red_step_before_it() {
    let spec = |description: &str, role: &str| StepSpec {
        description: description.into(),
        verify: Some("cargo test a".into()),
        role: Some(role.into()),
    };
    let coder = Roles::bundled().coder;
    let error = check_step_kinds(
        &[
            spec("Make it pass", "tdd-green"),
            spec("Write the test", "tdd-red"),
        ],
        None,
        &coder,
    )
    .unwrap_err();
    assert!(error.contains("no red step comes before it"), "{error}");
    assert!(crate::role_profile::is_test_path(
        "tests/consumer/Cargo.lock"
    ));
    assert!(crate::role_profile::is_lockfile(
        "tests/consumer/Cargo.lock"
    ));
}

/// A resumed run whose red step already landed: the whole plan passes the
/// rules, and the open green step's role reads on its own.
#[test]
fn a_resumed_green_step_reads_its_role_alone() {
    let spec = |description: &str, role: &str| StepSpec {
        description: description.into(),
        verify: Some("cargo test a".into()),
        role: Some(role.into()),
    };
    let coder = Roles::bundled().coder;
    let plan = [
        spec("Write the test", "tdd-red"),
        spec("Make it pass", "tdd-green"),
    ];
    assert!(check_step_kinds(&plan, None, &coder).is_ok());
    assert!(
        resolve_step_roles(&plan[1..], None, &coder).is_err(),
        "alone, green has no red"
    );
    let open = read_step_roles(&plan[1..], None, &coder).unwrap();
    assert_eq!(open["step-1"].name, "tdd-green");
}
