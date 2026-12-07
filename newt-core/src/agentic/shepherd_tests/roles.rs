use super::*;
use crate::role_profile::RoleGates;

both!(named_gates_only_control_the_repository_default_check);
/// A role can omit a default check. An explicit check belongs to the approved
/// step, including when the same role omits its acceptance gate (#3409).
async fn named_gates_only_control_the_repository_default_check() {
    for (explicit, include_default, should_run) in [
        (None, false, false),
        (None, true, true),
        (Some("cargo test"), false, true),
    ] {
        let roster = roster();
        let mut host = FakeHost::new(&roster);
        host.default_check = Some("cargo check".into());
        host.exits = vec![1];
        let (mut runner, _) = runner(host, &roster);
        if !include_default {
            runner
                .roles
                .coder
                .gates
                .as_mut()
                .unwrap()
                .post
                .remove(&PostGate::Acceptance);
        }
        let specs = steps(1, explicit);
        let mut plan = plan_from_steps(None, &specs);
        let runner = runner
            .with_attempts(1)
            .with_approved_checks(approved_checks(&specs));
        let result = run_plan(&mut plan, &Caveats::top(), &runner).await;
        let trials = runner.trials().0;
        let trial = &trials[0].node.payload;
        assert_eq!(result.complete, !should_run, "{result:?}");
        assert_eq!(trial.checks.len(), usize::from(should_run));
        assert_eq!(trial.landed.is_some(), !should_run);
    }
}

#[test]
fn bundled_seats_name_the_harness_checks() {
    let roles = Roles::bundled();
    assert_eq!(
        roles.coder.gates,
        Some(RoleGates {
            pre: [PreGate::FreshWorktree, PreGate::SessionGrants].into(),
            post: [
                PostGate::NonemptyChange,
                PostGate::Format,
                PostGate::MovedNotCopied,
                PostGate::NoLostLines,
                PostGate::Acceptance
            ]
            .into(),
        })
    );
    assert_eq!(
        roles.reviewer.gates,
        Some(RoleGates {
            pre: [PreGate::SessionGrants, PreGate::ReadOnly].into(),
            post: [PostGate::Verdict].into(),
        })
    );
}

#[test]
fn legacy_overrides_inherit_seat_defaults_and_empty_tables_keep_the_floor() {
    let seat = |source: &str| {
        let bundled = Roles::bundled();
        let profile = RoleProfile::parse(source).unwrap();
        Roles {
            coder: profile.clone().with_seat_gates(bundled.coder.gates, false),
            reviewer: profile.with_seat_gates(bundled.reviewer.gates, true),
        }
    };
    let legacy = seat("My prompt.");
    assert_eq!(legacy.coder.gates, Roles::bundled().coder.gates);
    assert_eq!(legacy.reviewer.gates, Roles::bundled().reviewer.gates);
    assert_eq!(legacy.coder.prompt, "My prompt.");
    let overrides = seat("+++\n[gates]\n+++\nMy prompt.");
    assert_eq!(
        overrides.coder.gates,
        Some(RoleGates {
            pre: [PreGate::FreshWorktree, PreGate::SessionGrants].into(),
            post: [PostGate::NonemptyChange].into()
        })
    );
    assert_eq!(
        overrides.reviewer.gates,
        Some(RoleGates {
            pre: [PreGate::SessionGrants, PreGate::ReadOnly].into(),
            post: Default::default()
        })
    );
    assert_eq!(
        seat_caveats(&Caveats::top(), &overrides.reviewer, true).fs_write,
        Scope::none()
    );
}

both!(a_reviewer_with_optional_verdict_still_reviews_and_can_block);
async fn a_reviewer_with_optional_verdict_still_reviews_and_can_block() {
    // Regressions (B2, r2 B2): with the gate optional, a reviewer that made
    // no call has still not approved, and is asked exactly once more, as a
    // role that declares the gate is; a legacy `VERDICT: blocked` approves
    // nothing.
    let asked_again = ["coder", "reviewer", "reviewer"];
    for (reviews, complete, seen) in [
        (vec![gave("complete", "done")], true, &asked_again[..2]),
        (vec![wrote("Looks good.")], false, &asked_again[..]),
        (
            vec![wrote("The helper is copied, not moved.\nVERDICT: blocked")],
            false,
            &asked_again[..],
        ),
        (vec![gave("blocked", "")], false, &asked_again[..2]),
        (
            vec![wrote("Looks good."), gave("complete", "done")],
            true,
            &asked_again[..],
        ),
    ] {
        let roster = roster();
        let mut host = FakeHost::new(&roster);
        host.reviewer = reviews;
        let (mut runner, host) = runner(host, &roster);
        runner
            .roles
            .reviewer
            .gates
            .as_mut()
            .unwrap()
            .post
            .remove(&PostGate::Verdict);
        let mut plan = plan_from_steps(None, &steps(1, None));
        let run = run_plan(&mut plan, &Caveats::top(), &runner.with_attempts(1)).await;
        assert_eq!(run.complete, complete, "{run:?}");
        assert_eq!(host.roles_seen(), seen);
    }
}
