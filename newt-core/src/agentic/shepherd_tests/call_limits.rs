//! #749 / #753. Each scripted host call reports one model dispatch.
//! Every seat, retry and subsequent step sees just the remaining budget.

use super::*;
use crate::CountBound;

fn bounded(limit: u64) -> Caveats {
    Caveats {
        max_calls: CountBound::AtMost(limit),
        ..Caveats::top()
    }
}

both!(zero_calls_launches_no_members);
async fn zero_calls_launches_no_members() {
    let roster = roster();
    let (runner, host) = runner(FakeHost::new(&roster), &roster);
    let mut plan = plan_from_steps(None, &steps(1, None));
    let run = run_plan(&mut plan, &bounded(0), &runner).await;
    assert!(!run.complete);
    assert!(run.failed.unwrap().contains("max_calls"));
    assert!(host.roles_seen().is_empty());
    assert!(host.state.lock().unwrap().landed.is_empty());
}

both!(the_coder_and_reviewer_draw_from_the_same_step);
async fn the_coder_and_reviewer_draw_from_the_same_step() {
    let roster = roster();
    let (runner, host) = runner(FakeHost::new(&roster), &roster);
    let mut plan = plan_from_steps(None, &steps(1, None));
    plan.subtasks[0].caveat_policy.max_calls = Some(1);
    let run = run_plan(&mut plan, &bounded(10), &runner).await;
    assert!(!run.complete, "{run:?}");
    assert_eq!(host.roles_seen(), ["coder"]);
    assert!(host.state.lock().unwrap().landed.is_empty());
}

both!(the_plan_spends_each_call_once_across_seats_and_steps);
async fn the_plan_spends_each_call_once_across_seats_and_steps() {
    let roster = roster();
    let (runner, host) = runner(FakeHost::new(&roster), &roster);
    let mut plan = plan_from_steps(None, &steps(2, None));
    let run = run_plan(&mut plan, &bounded(3), &runner).await;
    assert!(!run.complete, "{run:?}");
    let state = host.state.lock().unwrap();
    let grants = state
        .seats
        .iter()
        .map(|(_, grant, _)| grant.max_calls)
        .collect::<Vec<_>>();
    assert_eq!(grants, [3, 2, 1].map(CountBound::AtMost));
    assert_eq!(state.landed.len(), 1);
}

both!(two_verified_dispatches_can_land_one_step);
async fn two_verified_dispatches_can_land_one_step() {
    let roster = roster();
    let (runner, host) = runner(FakeHost::new(&roster), &roster);
    let mut plan = plan_from_steps(None, &steps(1, None));
    let run = run_plan(&mut plan, &bounded(2), &runner).await;
    assert!(run.complete, "{run:?}");
    let state = host.state.lock().unwrap();
    assert_eq!(state.seats.len(), 2);
    assert_eq!(state.seats[0].1.max_calls, CountBound::AtMost(2));
    assert_eq!(state.seats[1].1.max_calls, CountBound::AtMost(1));
    assert_eq!(state.landed.len(), 1);
}

both!(no_receipt_releases_no_calls);
async fn no_receipt_releases_no_calls() {
    let roster = roster();
    let mut host = FakeHost::new(&roster);
    host.coder = vec![
        Coder::Refused("no member receipt"),
        Coder::Writes("+change\n"),
    ];
    let (runner, host) = runner(host, &roster);
    let mut plan = plan_from_steps(None, &steps(1, None));
    let run = run_plan(&mut plan, &bounded(3), &runner).await;
    assert!(!run.complete, "{run:?}");
    assert!(run.failed.unwrap().contains("max_calls"));
    assert_eq!(host.roles_seen(), ["coder"]);
    assert!(host.state.lock().unwrap().landed.is_empty());
}

both!(missing_or_excess_calls_do_not_erase_observed_work);
async fn missing_or_excess_calls_do_not_erase_observed_work() {
    for calls in [None, Some(4)] {
        let roster = roster();
        let mut host = FakeHost::new(&roster);
        host.model_calls = calls;
        let (runner, host) = runner(host, &roster);
        let mut plan = plan_from_steps(None, &steps(1, None));
        let run = run_plan(&mut plan, &bounded(3), &runner).await;
        assert!(!run.complete, "{run:?}");
        assert_eq!(host.roles_seen(), ["coder"]);
        assert!(host.state.lock().unwrap().landed.is_empty());
        let (trials, _) = runner.trials();
        let observed = &trials[0].node.payload.members[0];
        assert_eq!(observed.tool_calls, 3);
        assert_eq!(observed.write_calls, 1);
        assert_eq!(observed.model_calls, calls);
    }
}

both!(a_new_attempt_does_not_refresh_the_calls);
async fn a_new_attempt_does_not_refresh_the_calls() {
    let roster = roster();
    let mut host = FakeHost::new(&roster);
    host.exits = vec![1, 0];
    let (runner, host) = runner(host, &roster);
    let mut plan = plan_from_steps(None, &steps(1, Some("cargo check")));
    let run = run_plan(&mut plan, &bounded(1), &runner).await;
    assert!(!run.complete, "{run:?}");
    assert_eq!(host.roles_seen(), ["coder"]);
    assert!(host.state.lock().unwrap().landed.is_empty());
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 19:04 EST | Date: 2026-12-25
