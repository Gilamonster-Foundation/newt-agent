//! #757. A worktree is the host's responsibility. Its authority never
//! becomes a member permission, even when a leaf cannot edit anything.

use super::*;
use crate::plan::Needs;

both!(read_only_uses_the_hosts_worktree_and_returns_reviewed_findings);
async fn read_only_uses_the_hosts_worktree_and_returns_reviewed_findings() {
    let roster = roster();
    let mut host = FakeHost::new(&roster);
    host.coder = vec![Coder::Nothing];
    host.closing = "The parser trims whitespace.".into();
    let (runner, host) = runner(host, &roster);
    let mut plan = plan_from_steps(None, &steps(1, None));
    plan.subtasks[0].needs = Some(Needs::ReadOnly);
    plan.subtasks[0].instruction = "Summarize parser behavior".into();
    plan.team_ceiling = Some(CaveatPolicy {
        fs_read: ScopeSpec::default(),
        ..Default::default()
    });
    let run = run_plan(&mut plan, &Caveats::top(), &runner).await;
    assert!(run.complete, "{run:?}");
    assert!(plan.subtasks[0]
        .result
        .as_ref()
        .unwrap()
        .contains("trims whitespace"));
    assert_eq!(host.roles_seen(), ["coder", "reviewer"]);
    let state = host.state.lock().unwrap();
    assert!(state.landed.is_empty());
    for (_, grant, _) in &state.seats {
        assert_eq!(grant.fs_write, Scope::none());
        assert_eq!(grant.exec, Scope::none());
        assert_eq!(grant.net, Scope::none());
    }
}

both!(build_only_runs_its_check_without_a_write_grant);
async fn build_only_runs_its_check_without_a_write_grant() {
    let roster = roster();
    let mut host = FakeHost::new(&roster);
    host.coder = vec![Coder::Nothing];
    let (runner, host) = runner(host, &roster);
    let specs = steps(1, Some("cargo check"));
    let runner = runner.with_approved_checks(approved_checks(&specs));
    let mut plan = plan_from_steps(None, &specs);
    plan.subtasks[0].needs = Some(Needs::Build);
    let run = run_plan(&mut plan, &Caveats::top(), &runner).await;
    assert!(run.complete, "{run:?}");
    let state = host.state.lock().unwrap();
    assert!(state.landed.is_empty());
    let grant = &state.seats[0].1;
    assert_eq!(grant.fs_write, Scope::none());
    assert_eq!(grant.net, Scope::none());
    assert_eq!(grant.exec, Scope::only(["cargo check".to_owned()]));
    assert!(state.build_grants[0].is_some());
    assert!(runner.trials().0[0].node.payload.checks[0].passed());
}

both!(worktree_setup_requires_the_host_and_a_usable_leaf);
async fn worktree_setup_requires_the_host_and_a_usable_leaf() {
    for (needs, writable) in [
        (Needs::Deny, true),
        (Needs::ReadOnly, false),
        (Needs::Build, false),
    ] {
        let roster = roster();
        let (runner, host) = runner(FakeHost::new(&roster), &roster);
        let mut plan = plan_from_steps(None, &steps(1, Some("cargo check")));
        plan.subtasks[0].needs = Some(needs);
        let session = Caveats {
            fs_write: if writable { Scope::All } else { Scope::none() },
            ..Caveats::top()
        };
        let run = run_plan(&mut plan, &session, &runner).await;
        assert!(run.failed.is_some(), "{run:?}");
        assert_eq!(host.state.lock().unwrap().opened, 0);
    }
}

both!(team_exec_limit_keeps_the_exact_check_with_the_host);
async fn team_exec_limit_keeps_the_exact_check_with_the_host() {
    let roster = roster();
    let (runner, host) = runner(FakeHost::new(&roster), &roster);
    let specs = steps(1, Some("cargo check"));
    let runner = runner.with_approved_checks(approved_checks(&specs));
    let mut plan = plan_from_steps(None, &specs);
    plan.team_ceiling = Some(CaveatPolicy {
        fs_read: ScopeSpec::default(),
        fs_write: ScopeSpec::default(),
        ..Default::default()
    });
    let run = run_plan(&mut plan, &Caveats::top(), &runner).await;
    assert!(run.complete, "{run:?}");
    let state = host.state.lock().unwrap();
    assert!(state
        .seats
        .iter()
        .all(|(_, grant, _)| grant.exec == Scope::none()));
    assert!(state.build_grants.iter().all(Option::is_none));
    assert!(runner.trials().0[0].node.payload.checks[0].passed());
}

both!(a_build_cannot_land_an_edit_or_run_a_formatter);
/// #757. A passing host check only certifies an unchanged build step.
async fn a_build_cannot_land_an_edit_or_run_a_formatter() {
    let roster = roster();
    let mut host = FakeHost::new(&roster);
    host.coder = vec![Coder::Writes("+unexpected\n")];
    host.formatter = Some(("cargo fmt", ("unexpected", "formatted")));
    let (runner, host) = runner(host, &roster);
    let specs = steps(1, Some("cargo check"));
    let runner = runner.with_approved_checks(approved_checks(&specs));
    let mut plan = plan_from_steps(None, &specs);
    plan.subtasks[0].needs = Some(Needs::Build);
    let run = run_plan(&mut plan, &Caveats::top(), &runner).await;
    assert!(!run.complete);
    let state = host.state.lock().unwrap();
    assert_eq!(state.opened, 1, "the host may set up its worktree");
    assert!(state.landed.is_empty());
    assert!(!state.calls.iter().any(|call| call.starts_with("check ")));
}

both!(a_narrow_edit_keeps_its_scope_when_the_host_opens_a_worktree);
async fn a_narrow_edit_keeps_its_scope_when_the_host_opens_a_worktree() {
    let roster = roster();
    let mut host = FakeHost::new(&roster);
    host.coder = vec![Coder::WritesFile("src/parser.rs")];
    host.formatter = Some(("cargo fmt", ("unchanged", "formatted")));
    let (runner, host) = runner(host, &roster);
    let mut plan = plan_from_steps(None, &steps(1, None));
    plan.team_ceiling = Some(CaveatPolicy {
        fs_read: ScopeSpec::default(),
        fs_write: ScopeSpec::Items(vec!["src/parser.rs".into()]),
        ..Default::default()
    });
    let run = run_plan(&mut plan, &Caveats::top(), &runner).await;
    assert!(run.complete, "{run:?}");
    let state = host.state.lock().unwrap();
    let path = std::path::Path::new("wt1@HEAD").join("src/parser.rs");
    let assigned = Scope::only([path.to_string_lossy().into_owned()]);
    assert_eq!(state.seats[0].1.fs_write, assigned);
    assert_eq!(state.seats[1].1.fs_write, Scope::none());
    assert!(!state.calls.iter().any(|call| call == "check cargo fmt"));
}

both!(a_finite_team_ceiling_remains_in_force_at_review);
/// #3834. Review and landing only cover the approved parser file.
async fn a_finite_team_ceiling_remains_in_force_at_review() {
    let roster = roster();
    let mut host = FakeHost::new(&roster);
    host.coder = vec![Coder::WritesFile("tests/parser.rs")];
    let (runner, host) = runner(host, &roster);
    let mut plan = plan_from_steps(None, &steps(1, Some("cargo check")));
    plan.team_ceiling = Some(CaveatPolicy {
        fs_read: ScopeSpec::default(),
        fs_write: ScopeSpec::Items(vec!["src/parser.rs".into()]),
        ..Default::default()
    });
    let run = run_plan(&mut plan, &Caveats::top(), &runner).await;
    assert!(!run.complete);
    assert_eq!(host.roles_seen(), ["coder"]);
    let state = host.state.lock().unwrap();
    assert!(state.landed.is_empty());
    assert!(!state.calls.iter().any(|call| call.starts_with("check ")));
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 15:26 EST | Date: 2026-12-25
