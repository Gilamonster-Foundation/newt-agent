//! The host's side of the workflow-script protocol (#3409), driven request
//! by request with no interpreter: what the host does when the bundled
//! script crashes after a request, or asks out of turn.
use super::*;
use crate::agentic::shepherd::script::{Round, Served};
use serde_json::json;

/// A runner over a fake host, and a step that runs `cargo check`.
fn host(investigate: bool, reviewer: Vec<Review>) -> (ShepherdRunner, Arc<FakeHost>) {
    let roster = roster();
    let mut host = FakeHost::new(&roster);
    host.default_check = Some("cargo check".into());
    host.reviewer = reviewer;
    if investigate {
        host.coder = vec![Coder::Nothing];
        host.closing = "Found the cause.".into();
    }
    runner(host, &roster)
}

fn step(investigate: bool) -> Step<'static> {
    Step {
        id: "step-1",
        task: if investigate {
            "Investigate the build failure"
        } else {
            "Extract module 1"
        },
        base: "HEAD",
        verify: None,
        member_check: None,
        team_calls: crate::CountBound::Unlimited,
        step_calls: crate::CountBound::Unlimited,
        scope: vec![],
    }
}

async fn ask(runner: &ShepherdRunner, round: &mut Round<'_>, request: Value) -> Served {
    runner.serve(round, &request).await
}

fn reply(served: Served) -> Value {
    match served {
        Served::Reply(reply) => reply,
        Served::Ended(ended) => panic!("the step ended: {ended:?}"),
    }
}

fn ended(served: Served) -> Result<String, String> {
    match served {
        Served::Ended(ended) => ended,
        Served::Reply(reply) => panic!("the host answered: {reply}"),
    }
}

/// Open, run the coder, read the change and pass every gate and check: the
/// requests the bundled script makes before its reviewer.
async fn judged(runner: &ShepherdRunner, round: &mut Round<'_>) -> Value {
    let opened = reply(ask(runner, round, json!({"op": "open", "base": "HEAD"})).await);
    let ws = opened["ws"].clone();
    let coder = json!({"op": "run", "role": "coder", "ws": ws, "attempt": 1, "carry": null});
    reply(ask(runner, round, coder).await);
    let change = reply(ask(runner, round, json!({"op": "change", "ws": ws})).await);
    assert_eq!(
        reply(ask(runner, round, json!({"op": "gates", "ws": ws})).await)["problem"],
        Value::Null
    );
    for command in opened["commands"].as_array().unwrap() {
        let check = json!({"op": "check", "ws": ws, "command": command});
        reply(ask(runner, round, check).await);
    }
    let after = json!({"op": "gates", "ws": ws, "after": true});
    assert_eq!(
        reply(ask(runner, round, after).await)["problem"],
        Value::Null
    );
    json!({"ws": ws, "tree": change["tree"]})
}

/// Codex 1b r1, blocker 1: `land` committed, and the trial waited for a
/// later `close`. A script that died in between left a branch with no
/// landed trial and no LANDED marker. Landing now ends the step.
#[tokio::test]
async fn a_landing_is_journaled_with_the_commit_and_ends_the_step() {
    let (runner, host) = host(false, vec![gave("complete", "Looks right.")]);
    let step = step(false);
    let session = Caveats::top();
    let mut round = Round::new(&step, &session, false);
    let at = judged(&runner, &mut round).await;
    let review = json!({"op": "run", "role": "reviewer", "ws": at["ws"], "again": false});
    reply(ask(&runner, &mut round, review).await);
    let land = json!({"op": "land", "ws": at["ws"], "tree": at["tree"]});
    let landed = ended(ask(&runner, &mut round, land).await).unwrap();
    assert!(landed.starts_with("✓ LANDED"), "{landed}");
    let trials = runner.trials().0;
    assert_eq!(trials.len(), 1);
    assert!(trials[0].node.payload.landed.is_some());
    assert_eq!(host.state.lock().unwrap().landed.len(), 1);
}

/// Blocker 2: a change read after a check could replace the tree the check
/// ran on, and the gates after would accept the old tree's results.
#[tokio::test]
async fn the_change_is_not_read_again_after_its_checks_ran() {
    let (runner, _host) = host(false, vec![gave("complete", "Looks right.")]);
    let step = step(false);
    let session = Caveats::top();
    let mut round = Round::new(&step, &session, false);
    let at = judged(&runner, &mut round).await;
    let again = ask(&runner, &mut round, json!({"op": "change", "ws": at["ws"]})).await;
    assert!(ended(again).unwrap_err().contains("after its checks ran"));
}

/// Blocker 3: an investigation closed as complete without a reviewer was
/// journaled as reviewed findings; and a second reviewer could replace the
/// first one's rejection.
#[tokio::test]
async fn complete_needs_the_hosts_reviewer_and_a_reviewer_is_not_asked_twice() {
    let (runner, _host) = host(true, vec![gave("complete", "Looks right.")]);
    let step = step(true);
    let session = Caveats::top();
    let mut round = Round::new(&step, &session, true);
    let at = judged(&runner, &mut round).await;
    let close =
        json!({"op": "close", "ws": at["ws"], "verdict": {"kind": "complete", "reasons": "ok"}});
    assert!(ended(ask(&runner, &mut round, close).await)
        .unwrap_err()
        .contains("reviewer approved"));
    // The refused close is journaled as blocked, never as reviewed findings.
    let trials = runner.trials().0;
    assert_eq!(trials.len(), 1);
    assert_eq!(trials[0].node.payload.verdict.kind, VerdictKind::Blocked);
    assert!(trials[0].node.payload.findings.is_none());

    let (runner, _host) = host(false, vec![gave("continue", "No."), gave("complete", "")]);
    let step = self::step(false);
    let mut round = Round::new(&step, &session, false);
    let at = judged(&runner, &mut round).await;
    let review = json!({"op": "run", "role": "reviewer", "ws": at["ws"], "again": false});
    reply(ask(&runner, &mut round, review.clone()).await);
    assert!(ended(ask(&runner, &mut round, review).await)
        .unwrap_err()
        .contains("or again"));

    // A review that made its call is never asked again.
    let (runner, _host) = host(false, vec![gave("continue", "No."), gave("complete", "")]);
    let mut round = Round::new(&step, &session, false);
    let at = judged(&runner, &mut round).await;
    let review = json!({"op": "run", "role": "reviewer", "ws": at["ws"], "again": false});
    reply(ask(&runner, &mut round, review).await);
    let again = json!({"op": "run", "role": "reviewer", "ws": at["ws"], "again": true});
    assert!(ended(ask(&runner, &mut round, again).await)
        .unwrap_err()
        .contains("or again"));
}

/// Blocker 4: a coder request with no attempt read as attempt 0, and a
/// check with no command matched the absent next command.
#[tokio::test]
async fn a_request_missing_its_attempt_or_its_command_is_refused() {
    let (runner, host) = host(false, vec![gave("complete", "Looks right.")]);
    let step = step(false);
    let session = Caveats::top();
    let mut round = Round::new(&step, &session, false);
    let ws =
        reply(ask(&runner, &mut round, json!({"op": "open", "base": "HEAD"})).await)["ws"].clone();
    let coder = json!({"op": "run", "role": "coder", "ws": ws});
    assert!(ended(ask(&runner, &mut round, coder).await)
        .unwrap_err()
        .contains("without an attempt"));
    assert!(host.roles_seen().is_empty(), "no coder started");

    let (runner, host) = self::host(false, vec![gave("complete", "Looks right.")]);
    let mut round = Round::new(&step, &session, false);
    let at = judged(&runner, &mut round).await;
    let check = json!({"op": "check", "ws": at["ws"]});
    assert!(ended(ask(&runner, &mut round, check).await)
        .unwrap_err()
        .contains("not the step's next check"));
    assert_eq!(
        host.state
            .lock()
            .unwrap()
            .calls
            .iter()
            .filter(|c| c.starts_with("check"))
            .count(),
        1
    );
}

/// Codex 1b r2: the reviewer blocked the change, then the script died
/// before `close`. The crash wrote no trial, so the journal lost the step
/// and the planner heard only of the pipe. The host now journals the
/// attempt from what it holds, the reviewer's reason included.
#[tokio::test]
async fn a_script_that_dies_after_its_reviewer_still_journals_the_reviewers_reason() {
    let (runner, host) = host(false, vec![gave("blocked", "Breaks the API.")]);
    let step = step(false);
    let session = Caveats::top();
    let mut round = Round::new(&step, &session, false);
    let at = judged(&runner, &mut round).await;
    let review = json!({"op": "run", "role": "reviewer", "ws": at["ws"], "again": false});
    reply(ask(&runner, &mut round, review).await);
    // The pipe is gone: what `scripted` does when the next line never comes.
    let told = runner.script_failed(&round, "the workflow script ended before the step did");
    assert!(told.contains("Breaks the API."), "{told}");
    let trials = runner.trials().0;
    assert_eq!(trials.len(), 1, "the attempt is journaled");
    let verdict = &trials[0].node.payload.verdict;
    assert_eq!(verdict.kind, VerdictKind::Blocked);
    assert!(
        verdict.reasons.contains("Breaks the API."),
        "{}",
        verdict.reasons
    );
    assert_eq!(trials[0].node.payload.checks.len(), 1);
    assert!(host
        .state
        .lock()
        .unwrap()
        .kept
        .iter()
        .any(|(_, kept)| *kept));
}

/// Round 7: once the host holds the reviewer's verdict it is the attempt's
/// verdict. A `close` whose kind disagrees with it is a script fault: the
/// step stops and its workspace is kept.
#[tokio::test]
async fn a_close_that_disagrees_with_the_reviewer_stops_the_step() {
    let (runner, host) = host(false, vec![gave("continue", "Copied, not moved.")]);
    let step = step(false);
    let session = Caveats::top();
    let mut round = Round::new(&step, &session, false);
    let at = judged(&runner, &mut round).await;
    let review = json!({"op": "run", "role": "reviewer", "ws": at["ws"], "again": false});
    reply(ask(&runner, &mut round, review).await);
    let close =
        json!({"op": "close", "ws": at["ws"], "verdict": {"kind": "blocked", "reasons": "mine"}});
    let told = ended(ask(&runner, &mut round, close).await).unwrap_err();
    assert!(told.contains("disagrees with its reviewer"), "{told}");
    assert!(host
        .state
        .lock()
        .unwrap()
        .kept
        .iter()
        .any(|(_, kept)| *kept));
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 19:04 EST | Date: 2026-12-25
