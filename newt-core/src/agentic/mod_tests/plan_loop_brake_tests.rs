use super::*;

/// The measured plan-turn loop (55 calls in 55 rounds, ended by the round cap
/// with the no-progress brake silent), copied verbatim: `⚙` is a call, a
/// following `▒ error` line is that call failing.
const PLAN_LOOP_CALLS: &str = include_str!("plan_loop_calls.txt");

/// One call of the fixture as `(name, args, errored)`.
fn plan_loop_calls() -> Vec<(String, serde_json::Value, bool)> {
    let lines: Vec<&str> = PLAN_LOOP_CALLS.lines().collect();
    lines
        .iter()
        .enumerate()
        .filter_map(|(i, line)| {
            let call = line.strip_prefix("⚙  ")?;
            let (name, rest) = call.split_once(": ")?;
            let args = serde_json::from_str(rest).unwrap_or_else(|_| {
                let key = if name == "use_skill" { "name" } else { "path" };
                serde_json::json!({ key: rest })
            });
            let errored = lines.get(i + 1).is_some_and(|l| l.starts_with("▒ error"));
            Some((name.to_string(), args, errored))
        })
        .collect()
}

/// Drive the REAL guard + brake state with the fixture, the way a loop arm
/// does: a call the guard serves from memory never reaches
/// `record_observation`; every other call is observed and its round outcome
/// recorded; the gate runs at the start of the next round. Results are
/// synthetic but faithful in the one property that matters: a function of the
/// call alone (same call, same bytes). Returns the rounds completed, the
/// verdict that ended the turn, and the notice text.
fn run_plan_loop(
    calls: &[(String, serde_json::Value, bool)],
    disposition: PromptDisposition,
) -> (usize, Option<String>) {
    let mut state = WorkflowRuntimeState::default();
    let mut guard = RepeatCallGuard::default();
    let caveats = crate::Caveats::top();
    for (round, (name, args, errored)) in calls.iter().enumerate() {
        if round > 0 {
            if let NoProgress::Stop = state.no_progress_verdict(disposition, false, None) {
                return (round, Some(state.no_progress_notice(disposition)));
            }
        }
        let scope = ReadScope {
            workspace: ".",
            caveats: &caveats,
        };
        if guard.cached_read(name, args, scope).is_some() {
            state.record_round_outcome(false, false);
            continue;
        }
        let (ok, result) = if *errored {
            (false, format!("error: reading {args}: No such file"))
        } else {
            (true, format!("result of {name} {args}"))
        };
        let progress = state.record_observation(name, args, &result, ok, None, None);
        guard.record(name, args, ok, &result, None, scope);
        state.record_round_outcome(false, progress);
    }
    (calls.len(), None)
}

/// #3384: the measured plan-turn loop must end as `NoProgress` before the
/// round cap. Before the fix every fresh file read forgave all the idle
/// rounds before it, so the longest idle run (11) never reached the limit (12).
#[test]
fn the_measured_plan_loop_is_stopped_by_the_brake_before_the_round_cap() {
    let calls = plan_loop_calls();
    assert_eq!(calls.len(), 55, "the fixture is the 55-call run");
    let (rounds, notice) = run_plan_loop(&calls, PromptDisposition::Plan);
    let notice = notice.unwrap_or_else(|| panic!("ran all {rounds} rounds to the round cap"));
    assert_eq!(rounds, 22, "stopped at round {rounds}");
    assert!(notice.contains("update_plan"), "{notice}");
}

/// A reading turn over many DIFFERENT files is progress every round and must
/// keep its rounds (the Plan disposition has no evidence-only ceiling).
#[test]
fn thirty_distinct_reads_are_not_stopped_by_the_brake() {
    let calls: Vec<_> = (0..30)
        .map(|i| {
            (
                "read_file".to_string(),
                serde_json::json!({ "path": format!("src/file_{i}.rs") }),
                false,
            )
        })
        .collect();
    let (rounds, notice) = run_plan_loop(&calls, PromptDisposition::Plan);
    assert_eq!((rounds, notice), (30, None));
}

/// Interleaving a repeat with each new read is a stall, not exploration: it
/// pays the idle debt down by one per fresh read instead of erasing it.
#[test]
fn a_repeat_after_every_new_read_is_not_enough_to_stay_ahead() {
    let mut calls = Vec::new();
    for i in 0..40 {
        let args = serde_json::json!({ "path": format!("src/file_{i}.rs") });
        calls.push(("read_file".to_string(), args, false));
        let same = serde_json::json!({ "pattern": "fn " });
        calls.push(("grep".to_string(), same.clone(), false));
        calls.push(("grep".to_string(), same, false));
    }
    let (rounds, notice) = run_plan_loop(&calls, PromptDisposition::Plan);
    assert!(notice.is_some(), "ran {rounds} rounds");
}

/// The steer a Plan turn receives names the exit that exists there; other
/// dispositions keep the text they had.
#[test]
fn the_plan_turn_steer_names_update_plan_and_other_dispositions_do_not() {
    let steer = |disposition| {
        let mut state = WorkflowRuntimeState::default();
        for _ in 0..8 {
            state.record_round_outcome(false, false);
            if let NoProgress::Steer(text) = state.no_progress_verdict(disposition, true, None) {
                return text;
            }
        }
        panic!("no steer");
    };
    assert!(steer(PromptDisposition::Plan).contains("`update_plan`"));
    assert!(!steer(PromptDisposition::Act).contains("update_plan"));
}
