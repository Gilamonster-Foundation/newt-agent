//! #2315: the opt-in result-aware verification policy (`NEWT_VERIFY_OUTCOMES`),
//! driven through real loops and the real shell.
//!
//! The task names its own check in backticks, so the gate detects it without
//! fixture files, and the model's `run_command` runs that exact command. These
//! ground the pure decision tests in `self_verify`: the class the decision
//! reads is the one PR1 records at the per-tool-result funnel.
use super::*;
use crate::agentic::smart_harness::{AdjudicationSettings, SmartHarness};
use crate::agentic::tools::disable_ocap_tests::{env_lock, EnvVar};

const FAILING_CHECK: &str = "sh -c 'exit 1'";
const PASSING_CHECK: &str = "sh -c 'exit 0'";

fn instruction(check: &str) -> String {
    format!("Fix the bug. You can run `{check}` to verify.")
}

/// One scripted step: a `run_command` call, a batch the loop rejects before
/// executing any of it, or the final text `done`.
#[derive(Clone, Copy)]
enum Step {
    Run(&'static str),
    /// A `run_command` of this command beside a call whose arguments are not a
    /// JSON object, so validation rejects the whole batch.
    RejectedBatch(&'static str),
    Done,
}

fn rejected_batch(wire: &str, command: &str) -> ResponseTemplate {
    let run = serde_json::json!({ "command": command });
    let value = match wire {
        "anthropic" => serde_json::json!({"id":"msg_1","type":"message","role":"assistant",
            "model":"test-model","stop_reason":"tool_use","content":[
            {"type":"tool_use","id":"call_1","name":"run_command","input":run},
            {"type":"tool_use","id":"call_2","name":"run_command","input":"not an object"}]}),
        _ => serde_json::json!({"choices":[{"message":{"role":"assistant","content":"",
            "tool_calls":[
            {"id":"call_1","type":"function","function":{"name":"run_command",
                "arguments":run.to_string()}},
            {"id":"call_2","type":"function","function":{"name":"run_command",
                "arguments":"{\"command\":"}}]},"finish_reason":"tool_calls"}]}),
    };
    ResponseTemplate::new(200).set_body_json(value)
}

fn reply(wire: &str, step: Step) -> ResponseTemplate {
    let call = match step {
        Step::Run(command) => Some(("run_command", serde_json::json!({"command": command}))),
        Step::RejectedBatch(command) => return rejected_batch(wire, command),
        Step::Done => None,
    };
    let value = match (wire, call) {
        ("ollama", Some((name, args))) => {
            serde_json::json!({"message":{"role":"assistant","content":"",
            "tool_calls":[{"function":{"name":name,"arguments":args}}]},"done":true})
        }
        ("ollama", None) => {
            serde_json::json!({"message":{"role":"assistant","content":"done"},"done":true})
        }
        ("anthropic", Some((name, args))) => serde_json::json!({"id":"msg_1","type":"message",
            "role":"assistant","model":"test-model","stop_reason":"tool_use",
            "content":[{"type":"tool_use","id":"call_1","name":name,"input":args}]}),
        ("anthropic", None) => serde_json::json!({"id":"msg_1","type":"message",
            "role":"assistant","model":"test-model","stop_reason":"end_turn",
            "content":[{"type":"text","text":"done"}],"usage":{"input_tokens":10,"output_tokens":5}}),
        ("responses", Some((name, args))) => serde_json::json!({"id":"resp_1","status":"completed",
            "output":[{"type":"function_call","id":"fc_1","call_id":"call_1","name":name,
            "arguments":args.to_string()}]}),
        ("responses", None) => serde_json::json!({"id":"resp_1","status":"completed",
            "model":"test-model","output":[{"type":"message","id":"msg_1","role":"assistant",
            "status":"completed","content":[{"type":"output_text","text":"done","annotations":[]}]}]}),
        (_, Some((name, args))) => {
            serde_json::json!({"choices":[{"message":{"role":"assistant","content":"",
            "tool_calls":[{"id":"call_1","type":"function","function":{"name":name,
            "arguments":args.to_string()}}]},"finish_reason":"tool_calls"}]})
        }
        (_, None) => {
            serde_json::json!({"choices":[{"message":{"role":"assistant","content":"done"},
            "finish_reason":"stop"}]})
        }
    };
    ResponseTemplate::new(200).set_body_json(value)
}

struct Run {
    /// The turn's end reason, as it serializes on the trace line.
    reason: serde_json::Value,
    bodies: Vec<String>,
    /// The behavior signals the turn recorded for the solve trace.
    signals: Vec<observability::BehaviorSignal>,
    events: Vec<crate::ToolEvent>,
    /// The loop reported that the turn ended at its round cap.
    at_cap: bool,
}

/// The model runs `check` once, then answers `done` every time it is asked.
async fn run(wire: &str, smart: bool, outcomes: bool, check: &'static str) -> Run {
    run_script(wire, smart, outcomes, check, &[Step::Run(check)], None, 8).await
}

/// The model follows `script`, then answers `done` every time it is asked.
async fn run_script(
    wire: &str,
    smart: bool,
    outcomes: bool,
    check: &str,
    script: &[Step],
    cancel: Option<&std::sync::atomic::AtomicBool>,
    max_tool_rounds: usize,
) -> Run {
    run_turn(Turn {
        command_budget: Default::default(),
        wire,
        smart,
        outcomes,
        check,
        script,
        cancel,
        max_tool_rounds,
        caveats: Caveats::top(),
        env: &[],
        workspace_task: None,
    })
    .await
}

/// One scripted turn, for a case that also narrows the session's authority or
/// pins env the shell reads.
struct Turn<'a> {
    command_budget: crate::RunCommandBudget,
    wire: &'a str,
    smart: bool,
    outcomes: bool,
    check: &'a str,
    script: &'a [Step],
    cancel: Option<&'a std::sync::atomic::AtomicBool>,
    max_tool_rounds: usize,
    caveats: Caveats,
    /// Set under the env lock for the turn, after the defaults below.
    env: &'a [(&'static str, &'static str)],
    workspace_task: Option<(&'a std::path::Path, &'a str)>,
}

async fn run_turn(turn: Turn<'_>) -> Run {
    let Turn {
        command_budget,
        wire,
        smart,
        outcomes,
        check,
        script,
        cancel,
        max_tool_rounds,
        caveats,
        env,
        workspace_task,
    } = turn;
    // Verification scenarios use the default progress budget, independently
    // of sibling tests that intentionally install a much shorter brake.
    // Match other loop fixtures: settings ownership precedes async setup.
    let _settings = default_loop_settings();
    let _lock = env_lock().await;
    let _self_verify = EnvVar::set("NEWT_SELF_VERIFY", "1");
    let _confined = EnvVar::unset("NEWT_DISABLE_OCAP");
    let _no_anthropic_stream = EnvVar::set("NEWT_ANTHROPIC_STREAM", "off");
    let _pinned: Vec<EnvVar> = env
        .iter()
        .map(|(key, value)| EnvVar::set(key, value))
        .collect();

    let server = MockServer::start().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let (wire_owned, script) = (wire.to_string(), script.to_vec());
    Mock::given(method("POST"))
        .respond_with(move |_: &Request| {
            let i = calls.fetch_add(1, Ordering::SeqCst);
            reply(&wire_owned, script.get(i).copied().unwrap_or(Step::Done))
        })
        .mount(&server)
        .await;
    let harness = SmartHarness::new(
        agent_harness::Session::new(crate::test_guard::unbudgeted_session_config()).unwrap(),
        Arc::new(|_| Box::pin(async { Ok(("\"answer\"".to_string(), None)) })),
        AdjudicationSettings::default(),
    )
    .unwrap();

    let ws = tempfile::TempDir::new().unwrap();
    let workspace = workspace_task
        .map_or(ws.path(), |(path, _)| path)
        .to_string_lossy()
        .into_owned();
    let task = workspace_task.map_or_else(|| instruction(check), |(_, task)| task.to_string());
    let (uri, messages) = (server.uri(), msgs());
    let mut context = ctx(&uri, &messages, &caveats);
    context.command_budget = command_budget;
    context.workspace = &workspace;
    context.task = &task;
    context.max_tool_rounds = max_tool_rounds;
    context.verify_outcomes = outcomes;
    let mut obs = observability::SolveObservation::default();
    context.solve_obs = Some(&mut obs);
    let mut events = Vec::new();
    context.tool_events = Some(&mut events);
    context.smart_harness = smart.then_some(&harness);
    context.kind = match wire {
        "ollama" => BackendKind::Ollama,
        "anthropic" => BackendKind::Anthropic,
        _ => BackendKind::Openai,
    };
    context.cancel = cancel;
    let mut reason = None;
    context.end_reason = Some(&mut reason);
    let mut at_cap = false;
    context.round_cap_hit = Some(&mut at_cap);
    if wire == "responses" {
        openai_responses_complete(context, &mut NoMcp).await
    } else {
        chat_complete(context, &mut NoMcp).await
    }
    .expect("the turn ends without an error");
    let bodies = server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .map(|request| String::from_utf8_lossy(&request.body).into_owned())
        .collect();
    Run {
        reason: serde_json::to_value(reason).unwrap(),
        bodies,
        signals: obs.behavior_signals,
        events,
        at_cap,
    }
}

/// The distinct repair ordinals the model was shown, e.g. `["1/3", "2/3"]`.
fn repair_ordinals(run: &Run) -> std::collections::BTreeSet<String> {
    run.bodies
        .iter()
        .flat_map(|body| {
            body.match_indices("verification repair ")
                .map(move |(at, m)| &body[at + m.len()..])
        })
        .filter_map(|rest| rest.split(')').next())
        .map(str::to_string)
        .collect()
}

/// Grounds verification scope in real files and the existing shell: neither an
/// external report nor a local source edit makes every discovered runner a
/// requested check. Both ordinary gates and all smart wires must complete
/// without unrelated check rounds in attempted and result-aware modes.
#[cfg(unix)]
#[tokio::test]
#[serial_test::serial(anthropic_loop_env, newt_self_verify_env)]
#[cfg(feature = "confine")]
async fn workspace_discovery_does_not_make_unrequested_checks_mandatory() {
    for (wire, smart) in [
        ("openai", false),
        ("anthropic", false),
        ("openai", true),
        ("anthropic", true),
        ("ollama", true),
        ("responses", true),
    ] {
        for outcomes in [false, true] {
            for source_change in [false, true] {
                let root = tempfile::tempdir().unwrap();
                let workspace = root.path().join("code");
                std::fs::create_dir(&workspace).unwrap();
                std::fs::write(workspace.join("Cargo.toml"), "[workspace]\n").unwrap();
                std::fs::write(workspace.join("package.json"), "{}\n").unwrap();
                std::fs::create_dir(workspace.join("tests")).unwrap();
                let command = if source_change {
                    "sh -c 'printf changed > source.rs'"
                } else {
                    "sh -c 'printf report > ../dashboard.md'"
                };
                let run = run_turn(Turn {
                    command_budget: Default::default(),
                    wire,
                    smart,
                    outcomes,
                    check: "",
                    script: &[Step::Run(command)],
                    cancel: None,
                    max_tool_rounds: 8,
                    caveats: Caveats::top(),
                    env: &[],
                    workspace_task: Some((&workspace, "Complete the requested file update.")),
                })
                .await;
                let label =
                    format!("{wire} smart={smart} outcomes={outcomes} source={source_change}");
                let output = if source_change {
                    workspace.join("source.rs")
                } else {
                    root.path().join("dashboard.md")
                };
                assert_eq!(
                    std::fs::read_to_string(output).unwrap(),
                    if source_change { "changed" } else { "report" },
                    "{label}"
                );
                let nudged = run
                    .bodies
                    .iter()
                    .any(|body| body.contains("Before you finish"));
                assert!(!nudged, "{label}: discovery alone cannot mandate checks");
                assert_eq!(run.reason, "completed", "{label}");
                assert_eq!(run.bodies.len(), 2, "{label}: no unrelated test rounds");
            }
        }
    }
}

/// A4/A10/A11: a failing check is repaired up to the declared allowance, then
/// the turn ends `repair_exhausted`. The ordinary gates and SmartHarness reach
/// the same decision (A12). Trap: a repair test whose check never ran; the
/// model's second request must carry the real failing result.
#[cfg(unix)]
#[tokio::test]
#[serial_test::serial(anthropic_loop_env, newt_self_verify_env)]
#[cfg(feature = "confine")]
async fn a_failing_check_is_repaired_to_the_allowance_then_exhausts() {
    for (wire, smart) in [
        ("openai", false),
        ("anthropic", false),
        ("openai", true),
        ("anthropic", true),
        ("ollama", true),
        ("responses", true),
    ] {
        let run = run(wire, smart, true, FAILING_CHECK).await;
        assert!(
            run.bodies[1].contains("error: command exited 1"),
            "{wire} smart={smart}: the check really ran and failed"
        );
        assert_eq!(run.reason, "repair_exhausted", "{wire} smart={smart}");
        assert_eq!(
            repair_ordinals(&run),
            ["1/3", "2/3", "3/3"].map(String::from).into(),
            "{wire} smart={smart}: exactly the declared allowance"
        );
        // Finding 10: the trace signal bench analysis reads. One decision per
        // concluding answer: three repair nudges, then the stop.
        let decisions: Vec<_> = run
            .signals
            .iter()
            .filter_map(|signal| match signal {
                observability::BehaviorSignal::Verification {
                    decision,
                    repairs_used,
                    allowance,
                    report,
                    ..
                } => Some((decision.as_str(), *repairs_used, *allowance, report.basis)),
                _ => None,
            })
            .collect();
        assert_eq!(
            decisions,
            [
                (
                    "nudge",
                    0,
                    3,
                    crate::agentic::self_verify::StateBasis::MutationChain
                ),
                (
                    "nudge",
                    1,
                    3,
                    crate::agentic::self_verify::StateBasis::MutationChain
                ),
                (
                    "nudge",
                    2,
                    3,
                    crate::agentic::self_verify::StateBasis::MutationChain
                ),
                (
                    "repair_exhausted",
                    3,
                    3,
                    crate::agentic::self_verify::StateBasis::MutationChain
                ),
            ],
            "{wire} smart={smart}"
        );
    }
}

/// A1: the same run with the policy off keeps #1961's attempted-check contract
/// (the failing attempt satisfies the gate) and never mentions repair.
#[cfg(unix)]
#[tokio::test]
#[serial_test::serial(anthropic_loop_env, newt_self_verify_env)]
async fn with_the_policy_off_a_failing_attempt_still_satisfies_the_gate() {
    for (wire, smart) in [("openai", false), ("anthropic", false), ("responses", true)] {
        let run = run(wire, smart, false, FAILING_CHECK).await;
        assert_eq!(run.reason, "completed", "{wire} smart={smart}");
        assert!(repair_ordinals(&run).is_empty(), "{wire} smart={smart}");
    }
}

/// A7: a passing check that is still fresh ends the turn as completed, with no
/// verification nudge at all.
#[cfg(unix)]
#[tokio::test]
#[serial_test::serial(anthropic_loop_env, newt_self_verify_env)]
#[cfg(feature = "confine")]
async fn a_fresh_passing_check_completes_without_a_nudge() {
    for (wire, smart) in [("openai", false), ("anthropic", false), ("responses", true)] {
        let run = run(wire, smart, true, PASSING_CHECK).await;
        assert_eq!(run.reason, "completed", "{wire} smart={smart}");
        assert!(!run.at_cap, "{wire} smart={smart}");
        assert!(
            !run.bodies
                .iter()
                .any(|body| body.contains("[loop-guidance] Before you finish")),
            "{wire} smart={smart}"
        );
        // Review F: the pass recorded a tree state and the conclusion decided on
        // it (basis `tree`), not on the mutation-chain fallback.
        let bases: Vec<_> = run
            .signals
            .iter()
            .filter_map(|signal| match signal {
                observability::BehaviorSignal::Verification {
                    decision, report, ..
                } => Some((decision.as_str(), report.basis)),
                _ => None,
            })
            .collect();
        assert_eq!(
            bases,
            [("accept", crate::agentic::self_verify::StateBasis::Tree)],
            "{wire} smart={smart}"
        );
    }
}

/// A8, and the measurement bias the tree basis exists to avoid: a read-only
/// command after a pass changes no bytes, so the pass stays current and the
/// turn completes. Twin: a shell write after the pass (the `sed -i` shape a
/// write-tool ledger would miss) makes it stale, the model
/// is told to re-run it, and a model that never does ends
/// `verification_incomplete`. Grounds `tree_state` in the real filesystem.
#[cfg(unix)]
#[tokio::test]
#[serial_test::serial(anthropic_loop_env, newt_self_verify_env)]
#[cfg(feature = "confine")]
async fn a_pass_goes_stale_on_a_write_but_not_on_a_read_only_command() {
    let read_only = run_script(
        "openai",
        false,
        true,
        PASSING_CHECK,
        &[Step::Run(PASSING_CHECK), Step::Run("ls")],
        None,
        8,
    )
    .await;
    assert_eq!(read_only.reason, "completed");
    assert!(!read_only
        .bodies
        .iter()
        .any(|b| b.contains("workspace changed after it ran")));

    let written = run_script(
        "openai",
        false,
        true,
        PASSING_CHECK,
        &[
            Step::Run(PASSING_CHECK),
            Step::Run("sh -c 'echo changed > notes.txt'"),
        ],
        None,
        8,
    )
    .await;
    assert!(
        written
            .bodies
            .iter()
            .any(|b| b.contains("workspace changed after it ran")),
        "the write made the pass stale"
    );
    assert_eq!(written.reason, "verification_incomplete");
}

/// A6: an interrupt while the check runs ends the turn `cancelled`, never a
/// pass: the funnel records nothing for a call that did not return. SmartHarness
/// is the path that stamps `cancelled` headless (the ordinary loop leaves it to
/// the TUI).
#[cfg(unix)]
#[tokio::test]
#[serial_test::serial(anthropic_loop_env, newt_self_verify_env)]
#[cfg(feature = "confine")]
async fn cancelling_a_running_check_ends_cancelled_without_a_pass() {
    // The check reports that it is running: `sh` opens the FIFO for writing,
    // which blocks until this test opens it for reading, so the read returning
    // is a happens-before for "the interrupt lands while the check runs". The
    // former 300 ms sleep bet that round 1 and the spawn were done by then,
    // and lost under load. The FIFO lives in the workspace so the shell's
    // fence lets the check open it.
    let ws = tempfile::TempDir::new().unwrap();
    let fifo = ws.path().join("running");
    let fifo_c = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: the path is NUL-terminated; mkfifo does not retain it.
    assert_eq!(unsafe { libc::mkfifo(fifo_c.as_ptr(), 0o600) }, 0);
    let slow: &'static str =
        Box::leak(format!("sh -c 'echo > {}; sleep 5'", fifo.display()).into_boxed_str());
    let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let setter = flag.clone();
    let interrupt = tokio::task::spawn_blocking(move || {
        let _ = std::fs::read(&fifo);
        setter.store(true, Ordering::SeqCst);
    });
    let task = instruction(slow);
    let run = crate::test_guard::hang_guarded(
        "the interrupted turn",
        run_turn(Turn {
            command_budget: Default::default(),
            wire: "openai",
            smart: true,
            outcomes: true,
            check: slow,
            script: &[Step::Run(slow)],
            cancel: Some(&flag),
            max_tool_rounds: 8,
            caveats: Caveats::top(),
            env: &[],
            workspace_task: Some((ws.path(), &task)),
        }),
    )
    .await;
    crate::test_guard::hang_guarded("the check reporting that it ran", interrupt)
        .await
        .unwrap();
    assert_eq!(run.reason, "cancelled");
    assert_eq!(
        run.bodies.len(),
        1,
        "no request after the interrupted check"
    );
}

/// Finding 3: the model fixes the code and re-runs the identical failing check.
/// The repeat-call guard's failure memo described the tree before the fix, so
/// it must not short-circuit the re-run: the turn completes on the new pass.
#[tokio::test]
#[serial_test::serial(anthropic_loop_env, newt_self_verify_env)]
#[cfg(feature = "confine")]
async fn an_identical_rerun_after_a_fix_is_not_blocked_by_the_repeat_guard() {
    const CHECK: &str = "sh -c 'test -f fixed'";
    for (wire, smart) in [
        ("openai", false),
        ("anthropic", false),
        ("ollama", true),
        ("responses", true),
    ] {
        let run = run_script(
            wire,
            smart,
            true,
            CHECK,
            &[Step::Run(CHECK), Step::Run("touch fixed"), Step::Run(CHECK)],
            None,
            8,
        )
        .await;
        assert_eq!(run.reason, "completed", "{wire} smart={smart}");
        assert!(
            !run.bodies.iter().any(|b| b.contains("You already called")),
            "{wire} smart={smart}: the guard short-circuited the re-run"
        );
    }
}

/// Finding 4 and review B: when the rounds run out with a failed check, a turn
/// that HAS a verification gate ends `repair_exhausted` (a scored attempt) and
/// records the reclassification in the trace. A loop with no gate (Ollama or
/// Responses without SmartHarness, receipt mode `off`) keeps `round_cap`.
#[tokio::test]
#[serial_test::serial(anthropic_loop_env, newt_self_verify_env)]
#[cfg(feature = "confine")]
async fn a_failure_at_the_round_limit_ends_repair_exhausted_not_round_cap() {
    let repair = [
        Step::Run(FAILING_CHECK),
        Step::Done,
        Step::Run(FAILING_CHECK),
    ];
    let tools_only = [Step::Run(FAILING_CHECK); 3];
    for (wire, smart, script, expected) in [
        ("openai", false, &repair[..], "repair_exhausted"),
        ("anthropic", false, &repair[..], "repair_exhausted"),
        ("openai", true, &repair[..], "repair_exhausted"),
        ("ollama", true, &repair[..], "repair_exhausted"),
        ("responses", true, &repair[..], "repair_exhausted"),
        ("ollama", false, &tools_only[..], "round_cap"),
        ("responses", false, &tools_only[..], "round_cap"),
    ] {
        let run = run_script(wire, smart, true, FAILING_CHECK, script, None, 3).await;
        assert_eq!(run.reason, expected, "{wire} smart={smart}");
        // Round three, item 7: every cap exit says so, whatever it reports, so
        // the TUI keeps the pause affordance for a repair_exhausted at the cap.
        assert!(run.at_cap, "{wire} smart={smart}");
        let stops = run
            .signals
            .iter()
            .filter(|signal| {
                matches!(signal, observability::BehaviorSignal::Verification { decision, .. }
                    if decision == "repair_exhausted")
            })
            .count();
        assert_eq!(
            stops,
            usize::from(expected == "repair_exhausted"),
            "{wire} smart={smart}: the cap-exit reclassification is traced"
        );
    }
}

/// Round three, item 2: a check created after the turn's first scan is still
/// seen. The model runs a command (the first scan finds nothing to verify),
/// writes a `Cargo.toml`, and runs `cargo test`, which fails on the broken
/// manifest at the round limit. The cap exit must see that check and end
/// `repair_exhausted`, not `round_cap`. The task names no check, so only the
/// workspace scan can find it.
/// Without confinement Cargo is unavailable, so the cap must not score a failure
/// for a check that never ran; its tool event records Unavailable.
#[cfg(unix)]
#[tokio::test]
#[serial_test::serial(anthropic_loop_env, newt_self_verify_env)]
async fn a_check_created_after_the_first_scan_decides_the_cap_exit() {
    let script = [
        Step::Run(PASSING_CHECK),
        Step::Run("sh -c 'echo broken > Cargo.toml'"),
        Step::Run("cargo test"),
    ];
    for (wire, smart) in [("openai", false), ("anthropic", true)] {
        let run = run_script(wire, smart, true, "", &script, None, 3).await;
        assert_eq!(
            run.events
                .last()
                .expect("the Cargo call was observed")
                .execution,
            Some(if cfg!(feature = "confine") {
                crate::ExecOutcome::Failed
            } else {
                crate::ExecOutcome::Unavailable
            }),
            "{wire} smart={smart}"
        );
        assert_eq!(
            run.reason,
            if cfg!(feature = "confine") {
                "repair_exhausted"
            } else {
                "round_cap"
            },
            "{wire} smart={smart}"
        );
        // The cap exit's trace names the check the scan found after the write,
        // and the failed run it decided on.
        let checks: Vec<_> = run
            .signals
            .iter()
            .filter_map(|signal| match signal {
                observability::BehaviorSignal::Verification { report, .. } => Some(
                    report
                        .checks
                        .iter()
                        .map(|check| (check.label.clone(), check.status))
                        .collect::<Vec<_>>(),
                ),
                _ => None,
            })
            .collect();
        let expected = if cfg!(feature = "confine") {
            vec![vec![(
                "`cargo test`".to_string(),
                crate::agentic::self_verify::CheckStatus::Failed,
            )]]
        } else {
            Vec::new()
        };
        assert_eq!(checks, expected, "{wire} smart={smart}");
    }
}

/// #2315 acceptance: each case the issue names ends the turn within the
/// declared allowance, and the trace names what decided it. The ordinary gate
/// and SmartHarness reach the same ending in every case.
/// - requested but unexecuted: the batch holding the check is rejected before
///   anything runs, so the check has no execution and cannot pass;
/// - denied: no exec authority, so the confined shell refuses the check;
/// - unavailable: the check's program does not exist;
/// - timed out: the host lane's wall-clock ceiling kills the check;
/// - failed with substantial output: the result the model reads is collapsed,
///   and the check still classifies failed;
/// - no checks: nothing to verify, and the trace says so.
///
/// Traps: a bound that holds only because a case never ran (each case asserts
/// the class its check recorded), and a round count that cannot fail (rounds
/// are counted exactly, excluding only a request that replays the previous
/// history).
#[cfg(unix)]
#[test]
#[serial_test::serial(anthropic_loop_env, newt_self_verify_env)]
fn every_verification_case_ends_within_its_allowance() {
    check_verification_case_allowances();
}

#[cfg(unix)]
#[tokio::main(flavor = "current_thread")]
pub(super) async fn check_verification_case_allowances() {
    use crate::agentic::self_verify::{CheckStatus, VERIFY_REPAIR_ALLOWANCE};
    const ABSENT: &str = "newt-absent-binary-2315-check --verify";
    const SLOW: &str = "sleep 5";
    const LOUD_FAILURE: &str = "sh -c 'seq 1 20000; exit 1'";
    const EXHAUSTED: &[&str] = &["nudge", "nudge", "nudge", "repair_exhausted"];
    struct Case {
        name: &'static str,
        check: &'static str,
        step: Step,
        caveats: Caveats,
        env: &'static [(&'static str, &'static str)],
        reason: &'static str,
        /// Primary model rounds: the scripted step, one answer per nudge, and
        /// the final answer.
        rounds: usize,
        /// Every verification decision the trace records, in order.
        decisions: &'static [&'static str],
        /// The class the check recorded at the last decision.
        status: Option<CheckStatus>,
    }
    #[cfg(feature = "confine")]
    let no_exec = Caveats {
        exec: newt_policy::caveats::Scope::none(),
        ..Caveats::top()
    };
    let cases = [
        Case {
            name: "requested but unexecuted",
            check: PASSING_CHECK,
            step: Step::RejectedBatch(PASSING_CHECK),
            caveats: Caveats::top(),
            env: &[],
            reason: "verification_incomplete",
            rounds: 2,
            decisions: &["verification_incomplete"],
            status: Some(CheckStatus::Unexecuted),
        },
        #[cfg(feature = "confine")]
        Case {
            name: "denied",
            check: PASSING_CHECK,
            step: Step::Run(PASSING_CHECK),
            caveats: no_exec,
            env: &[("NEWT_SHELL_ENGINE", "safe-subset")],
            reason: "verification_incomplete",
            rounds: 2,
            decisions: &["verification_incomplete"],
            status: Some(CheckStatus::Denied),
        },
        Case {
            name: "unavailable",
            check: ABSENT,
            step: Step::Run(ABSENT),
            caveats: Caveats::top(),
            env: &[],
            reason: "verification_incomplete",
            rounds: 2,
            decisions: &["verification_incomplete"],
            status: Some(CheckStatus::Unavailable),
        },
        Case {
            name: "timed out",
            check: SLOW,
            step: Step::Run(SLOW),
            caveats: Caveats::top(),
            env: &[("NEWT_DISABLE_OCAP", "1")],
            reason: "repair_exhausted",
            rounds: 5,
            decisions: EXHAUSTED,
            status: Some(CheckStatus::TimedOut),
        },
        #[cfg(feature = "confine")]
        Case {
            name: "failed with substantial output",
            check: LOUD_FAILURE,
            step: Step::Run(LOUD_FAILURE),
            caveats: Caveats::top(),
            env: &[],
            reason: "repair_exhausted",
            rounds: 5,
            decisions: EXHAUSTED,
            status: Some(CheckStatus::Failed),
        },
        Case {
            name: "no checks",
            check: "",
            step: Step::Done,
            caveats: Caveats::top(),
            env: &[],
            reason: "completed",
            rounds: 1,
            decisions: &["no_checks"],
            status: None,
        },
    ];
    for case in &cases {
        for (wire, smart) in [("openai", false), ("anthropic", true)] {
            let label = format!("{} on {wire} smart={smart}", case.name);
            let run = run_turn(Turn {
                command_budget: if case.status == Some(CheckStatus::TimedOut) {
                    crate::RunCommandBudget::from_configured(Some("1"))
                } else {
                    Default::default()
                },
                wire,
                smart,
                outcomes: true,
                check: case.check,
                script: &[case.step],
                cancel: None,
                max_tool_rounds: 8,
                caveats: case.caveats.clone(),
                env: case.env,
                workspace_task: None,
            })
            .await;
            for body in &run.bodies {
                let body: serde_json::Value = serde_json::from_str(body).unwrap();
                let tools = body["tools"].as_array().expect("tools");
                let tool = tools
                    .iter()
                    .map(|tool| tool.get("function").unwrap_or(tool))
                    .find(|tool| tool["name"] == "run_command")
                    .expect("run_command");
                let expected = if case.status == Some(CheckStatus::TimedOut) {
                    1
                } else {
                    60
                };
                assert!(
                    tool["description"]
                        .as_str()
                        .unwrap()
                        .contains(&format!("killed after {expected} seconds")),
                    "{label}"
                );
            }
            assert_eq!(run.reason, case.reason, "{label}");
            // Primary rounds only: a request whose messages equal the previous
            // request's replays that round rather than starting a new one.
            let histories: Vec<serde_json::Value> = run
                .bodies
                .iter()
                .map(|body| {
                    serde_json::from_str::<serde_json::Value>(body).unwrap()["messages"].clone()
                })
                .collect();
            let rounds = histories
                .iter()
                .enumerate()
                .filter(|(i, history)| *i == 0 || histories[i - 1] != **history)
                .count();
            assert_eq!(rounds, case.rounds, "{label}: primary model rounds");
            assert!(rounds <= VERIFY_REPAIR_ALLOWANCE + 2, "{label}");
            let signals: Vec<_> = run
                .signals
                .iter()
                .filter_map(|signal| match signal {
                    observability::BehaviorSignal::Verification {
                        decision, report, ..
                    } => Some((decision.as_str(), report)),
                    _ => None,
                })
                .collect();
            assert_eq!(
                signals
                    .iter()
                    .map(|(decision, _)| *decision)
                    .collect::<Vec<_>>(),
                case.decisions,
                "{label}: the decision sequence"
            );
            assert_eq!(
                signals.last().map(|(_, report)| report
                    .checks
                    .iter()
                    .map(|check| check.status)
                    .collect::<Vec<_>>()),
                Some(case.status.into_iter().collect()),
                "{label}: the class the check recorded"
            );
            if case.check == LOUD_FAILURE {
                assert!(
                    run.bodies[1].contains("error: command exited 1")
                        && !run.bodies[1].contains("\\n10000\\n"),
                    "{label}: the model reads a collapsed failure"
                );
            }
            if case.check == SLOW {
                assert!(
                    run.bodies[1..]
                        .iter()
                        .any(|body| body.contains("timed out")),
                    "{label}: the repair names the timeout"
                );
            }
        }
    }
}

/// A sibling brake fixture publishes stop_after=2 while holding the shared
/// settings guard. The verification fixture must establish its own default
/// policy rather than inherit that unrelated budget, and restore its caller.
#[cfg(unix)]
#[tokio::test]
#[serial_test::serial(anthropic_loop_env, newt_self_verify_env)]
async fn verification_fixture_isolates_and_restores_a_foreign_no_progress_budget() {
    use crate::agentic::self_verify::{CheckStatus, VERIFY_REPAIR_ALLOWANCE};
    let _settings = crate::test_guard::GlobalSettingsGuard::acquire();
    crate::initiative::set_initiative_config(crate::initiative::InitiativeConfig {
        no_progress: crate::initiative::NoProgressRounds {
            steer_after: 0,
            stop_after: 2,
            ..Default::default()
        },
        ..Default::default()
    });
    // A deadlock in the nested settings scope is a hang, which the shared
    // guard names; five wiremock rounds plus four shell spawns under load are
    // not a deadlock, and a 30 s budget called them one.
    let run = crate::test_guard::hang_guarded(
        "the nested settings scope (a deadlock would hang here)",
        run("openai", false, true, FAILING_CHECK),
    )
    .await;
    assert_eq!(crate::initiative::installed_no_progress().stop_after, 2);
    assert!(
        !run.at_cap,
        "the isolated fixture must finish before its round cap"
    );
    let confined = crate::confined_exec::BACKEND_COMPILED;
    assert_eq!(
        run.reason,
        if confined {
            "repair_exhausted"
        } else {
            "verification_incomplete"
        }
    );
    let signals = run
        .signals
        .iter()
        .filter_map(|signal| match signal {
            observability::BehaviorSignal::Verification {
                decision, report, ..
            } => Some((decision.as_str(), report)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        signals
            .iter()
            .map(|(decision, _)| *decision)
            .collect::<Vec<_>>(),
        if confined {
            vec!["nudge", "nudge", "nudge", "repair_exhausted"]
        } else {
            vec!["verification_incomplete"]
        }
    );
    assert_eq!(
        signals
            .last()
            .unwrap()
            .1
            .checks
            .iter()
            .map(|check| check.status)
            .collect::<Vec<_>>(),
        [if confined {
            CheckStatus::Failed
        } else {
            CheckStatus::Unavailable
        }]
    );
    let histories = run
        .bodies
        .iter()
        .map(|body| serde_json::from_str::<serde_json::Value>(body).unwrap()["messages"].clone())
        .collect::<Vec<_>>();
    let rounds = histories
        .iter()
        .enumerate()
        .filter(|(i, history)| *i == 0 || histories[i - 1] != **history)
        .count();
    assert_eq!(rounds, if confined { 5 } else { 2 });
    assert!(rounds <= VERIFY_REPAIR_ALLOWANCE + 2);
}
