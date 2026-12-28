use super::*;

fn lifecycle_run_routes_to_build_lane(cmd: &str) -> bool {
    lifecycle_build_route(cmd).is_ok_and(|route| route.is_some())
}

/// The build lane's early backend check uses the executor's existing refusal renderer.
#[test]
fn build_lane_refusal_renders_as_unavailable_error() {
    let refusal = crate::confined_exec::ExecRefused::ConfinementUnenforceable(
        crate::confined_exec::CONFINE_OFF_REASON.into(),
    );
    let expected = format!("error: {refusal}");
    let mut display = crate::agentic::display::ToolDisplay::new(Vec::new(), false, 80, 20, false);
    let (text, outcome) = render_confined_build_result(
        Err(refusal),
        None,
        None,
        20,
        false,
        false,
        None,
        &mut display,
    );
    assert_eq!(text, expected);
    assert_eq!(outcome, crate::ExecOutcome::Unavailable);
}

#[test]
fn lifecycle_unavailable_run_suggests_explicit_build_with_same_phase_and_dir() {
    for dir in [None, Some("nested project")] {
        let mut args = serde_json::json!({"phase": "check", "action": "run"});
        let mut expected = serde_json::json!({"phase": "check", "action": "build"});
        if let Some(dir) = dir {
            args["dir"] = dir.into();
            expected["dir"] = dir.into();
        }
        let original = "error: cargo not in this profile's carried userland";
        let (text, outcome) =
            lifecycle_run_result(&args, (original.into(), crate::ExecOutcome::Unavailable));
        assert_eq!(outcome, crate::ExecOutcome::Unavailable);
        assert!(text.starts_with(original), "{text}");
        let suggestion = text
            .lines()
            .find_map(|line| line.strip_prefix("Suggested lifecycle call: "))
            .expect("unavailable run should expose the explicit build request");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(suggestion).unwrap(),
            expected
        );
        assert!(text.contains("explicit approval"), "{text}");
        assert!(text.contains("network denied"), "{text}");
        assert!(text.contains("denials remain binding"), "{text}");
        assert!(
            !text.contains("no command ran"),
            "a prior compound-command stage may have run"
        );
    }
}

#[test]
fn lifecycle_run_coaching_preserves_denials_and_executed_outcomes() {
    for outcome in [
        crate::ExecOutcome::Denied,
        crate::ExecOutcome::Failed,
        crate::ExecOutcome::Passed,
    ] {
        let original = ("original tool result".to_string(), outcome);
        assert_eq!(
            lifecycle_run_result(&serde_json::json!({"phase":"check"}), original.clone()),
            original,
        );
    }
}

/// F11: `lifecycle action=run` (the default) times out on the same 60s wall
/// as `run_command`. The confined shell already appends the build-lane
/// suggestion at the END of a (possibly truncated) envelope — measured
/// (newt main a996fb9e) not to steer the model. Put the exact next call
/// FIRST, ahead of the partial output, not just at the end.
#[test]
fn lifecycle_timed_out_run_puts_build_call_first() {
    let args = serde_json::json!({"phase": "test"});
    let original = (
        "partial output\n(the command hit the 60s wall and was killed...)".to_string(),
        crate::ExecOutcome::TimedOut,
    );
    let (text, outcome) = lifecycle_run_result(&args, original.clone());
    assert_eq!(outcome, crate::ExecOutcome::TimedOut);
    let first_line = text.lines().next().expect("non-empty result");
    let suggestion = first_line
        .strip_prefix("Suggested lifecycle call: ")
        .expect("build call must be the first line of a timed-out run result");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(suggestion).unwrap(),
        serde_json::json!({"phase": "test", "action": "build"})
    );
    assert!(
        text.ends_with(&original.0),
        "original (partial) output must be preserved: {text}"
    );
}

/// F12 (verify-lane-steering round 2): a model that learned "use lifecycle
/// action=build" sends `phase="build"` instead — `build` is an action, not
/// a phase, so `Phase::from_key` rejects it and it fell into the generic
/// "unknown lifecycle phase" refusal with no pointer to the real call. The
/// refusal must carry the same `{"phase":...,"action":"build"}` suggestion
/// as the timed-out-run coaching (`lifecycle_run_result`) — one JSON source,
/// not a second copy of the shape.
#[tokio::test]
async fn lifecycle_phase_build_points_at_action_build() {
    let caveats = newt_policy::caveats::Caveats::top();
    let args = serde_json::json!({ "phase": "build" });
    let out = execute_tool(
        "lifecycle",
        &args,
        ".",
        false,
        20,
        &caveats,
        &mut NoMcp,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
    )
    .await;
    assert!(
        out.starts_with("error: unknown lifecycle phase 'build'"),
        "{out}"
    );
    let suggestion = out
        .lines()
        .find_map(|line| line.strip_prefix("Suggested lifecycle call: "))
        .expect("must point at the real action=build call: {out}");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(suggestion).unwrap(),
        serde_json::json!({"phase": "test", "action": "build"})
    );
}

/// F19 (red first): measured in replay 2483-r7 — nine `lifecycle action=run`
/// calls died at the 60s wall before one `action=build` call passed. The
/// timeout note already named the exact next call (F11); the model kept
/// retrying `run` anyway. `escalated_after_timeout` is what labels the
/// ONE re-run this fix routes into the build lane instead — it must say
/// plainly that the call escalated and why, and must preserve whatever the
/// build-lane re-run actually returned (pass, fail, or a fresh refusal),
/// never silently fall back to the original timeout text.
#[test]
fn escalated_after_timeout_labels_the_reroute_and_preserves_the_build_result() {
    let wall = shell::dispatch_wall("pytest -k slow", Default::default()); // a non-build-tool program → the default wall
    for (build_result, outcome) in [
        ("  ✓ build check passed".to_string(), crate::ExecOutcome::Passed),
        (
            "capability denied: lifecycle action=build requires explicit confined build authority; no command ran".to_string(),
            crate::ExecOutcome::Denied,
        ),
    ] {
        let (text, out) = escalated_after_timeout((build_result.clone(), outcome), wall);
        assert_eq!(out, outcome, "the build lane's own outcome is preserved");
        assert!(
            text.contains("action=run") && text.contains(&format!("{}s wall", wall.as_secs())),
            "must say plainly it escalated and why, with the wall that applied: {text}"
        );
        assert!(
            text.ends_with(&build_result),
            "the build lane's real result must survive verbatim: {text}"
        );
    }
}

/// #2541 round 2 item 3, round 3 item 2: the escalation's decision, isolated
/// from formatting and table-tested — only a genuine `TimedOut` under the
/// DEFAULT `run_command` wall justifies spending the build lane's authority
/// on a second run. #2732 preserves the longer budget for classified builds;
/// those must not rerun after spending that budget.
#[test]
fn escalates_only_on_a_default_wall_timeout() {
    let _env = crate::process_env::lock();
    let default_wall = shell::dispatch_wall("pytest -k slow", Default::default());
    let build_wall = shell::LIFECYCLE_BUILD_TIMEOUT;
    assert_eq!(
        shell::dispatch_wall("cargo test", Default::default(),),
        build_wall,
        "#2732: a classified build retains its build budget"
    );
    assert_ne!(
        default_wall, build_wall,
        "fixture sanity: the two walls must differ for this table to mean anything"
    );
    for (outcome, wall, expected) in [
        (crate::ExecOutcome::TimedOut, default_wall, true),
        (crate::ExecOutcome::TimedOut, build_wall, false),
        (crate::ExecOutcome::Passed, default_wall, false),
        (crate::ExecOutcome::Failed, default_wall, false),
        (crate::ExecOutcome::Denied, default_wall, false),
        (crate::ExecOutcome::Unavailable, default_wall, false),
    ] {
        assert_eq!(
            escalates(outcome, wall),
            expected,
            "escalates({outcome:?}, {wall:?}) should be {expected}"
        );
    }
}

/// #2541 round 2 item 1 (red first), round 3 item 4: when the escalation
/// itself does not execute — `Denied` (including a frame-isolation refusal,
/// which `run_confined_build_lane` also classes `Denied`) or `Unavailable`
/// — the FIRST run's RAW result is the only record of which test hung, and
/// it was being silently dropped in favor of the escalation's bare refusal
/// text. It must survive, with the refusal appended — never lost — and
/// WITHOUT the "Suggested lifecycle call: action=build" prefix
/// `lifecycle_run_result`'s `TimedOut` arm would otherwise prepend: that is
/// the exact call this refusal just declined, so opening a refused
/// escalation by recommending it is wrong (round 3 item 4).
#[test]
fn a_refused_escalation_keeps_the_first_runs_evidence() {
    let wall = shell::dispatch_wall("pytest -k slow", Default::default());
    // #2541 follow-up (red first): the confined shell already appends its
    // OWN `shell::timed_out_note(wall)` suffix to a timed-out result — which
    // itself recommends `lifecycle action=build` — before this call ever
    // knew the escalation would be declined. A hand-written fixture that
    // never included that real suffix (the prior shape of this test) could
    // not catch a result that carries TWO recommendations: the shell's own
    // "use action=build" immediately followed by "declined, do not retry
    // it". Use the REAL suffix here so the test can.
    let first = (
        format!(
            "partial: test_foo hung{}",
            shell::timed_out_note(wall, Default::default(),)
        ),
        crate::ExecOutcome::TimedOut,
    );
    for (refusal, outcome) in [
        (
            "capability denied: lifecycle action=build requires explicit confined build authority; no command ran".to_string(),
            crate::ExecOutcome::Denied,
        ),
        (
            "Error: frame isolation: tool authority exceeds the frame's ceiling".to_string(),
            crate::ExecOutcome::Denied,
        ),
        (
            "error: build workspace: No such file or directory".to_string(),
            crate::ExecOutcome::Unavailable,
        ),
    ] {
        let (text, out) = escalation_result(first.clone(), (refusal.clone(), outcome), wall, Default::default(),);
        assert_eq!(out, outcome, "the refusal's own class is the final outcome");
        assert!(
            text.contains("partial: test_foo hung"),
            "the first run's evidence (which test hung) must survive: {text}"
        );
        assert!(
            text.contains(&refusal),
            "the escalation's refusal must still be visible: {text}"
        );
        assert!(
            !text.contains("Suggested lifecycle call:"),
            "a refused escalation must not recommend the exact call that was just \
             declined: {text}"
        );
        assert!(
            !text.contains("call the tool with"),
            "a result must carry ONE recommendation — the shell's own timed-out \
             suggestion to use action=build (which literally says 'call the tool \
             with') must not survive alongside the 'declined, do not retry' line: \
             {text}"
        );
        assert!(
            text.contains("declined") && text.contains("narrow the command"),
            "must say plainly that build authority was declined and to narrow the \
             command instead of retrying it: {text}"
        );
    }
}

/// #2541 round 2 item 1, executing arm: when the escalation DOES run (any
/// outcome but `Denied`/`Unavailable`), its own result already speaks for the
/// whole call — `first`'s partial timeout output is superseded, not
/// duplicated, exactly as before this round's fix.
#[test]
fn an_executed_escalation_supersedes_the_first_runs_partial_output() {
    let wall = shell::dispatch_wall("pytest -k slow", Default::default());
    let first = (
        "partial: test_foo hung\n(the command hit the 60s wall and was killed...)".to_string(),
        crate::ExecOutcome::TimedOut,
    );
    let build_result = "  ✓ build check passed".to_string();
    let (text, out) = escalation_result(
        first,
        (build_result.clone(), crate::ExecOutcome::Passed),
        wall,
        Default::default(),
    );
    assert_eq!(out, crate::ExecOutcome::Passed);
    assert!(
        !text.contains("test_foo hung"),
        "an executed escalation's own result supersedes the first run's partial output: {text}"
    );
    assert!(text.ends_with(&build_result), "{text}");
}

/// #2541 round 2 item 5, round 3 item 3 (red first): a build-authority prompt
/// that fires because `action=run` escalated must say so — otherwise the
/// operator sees a `lifecycle action=build` permission request out of a call
/// they read as `action=run` and has no idea why. The wall named in the
/// reason must be DERIVED, never a literal "60s".
#[test]
fn the_escalation_names_itself_in_the_permission_prompt() {
    let base = crate::confined_exec::workspace_confined_caveats(std::path::Path::new("/ws"));
    let direct = lifecycle_build_request("/ws", "cargo test --offline", &base, None);
    assert!(
        !direct.reason.to_lowercase().contains("escalat"),
        "a direct action=build call names no escalation: {}",
        direct.reason
    );
    let wall = shell::dispatch_wall("pytest -k slow", Default::default());
    let reason = format!(
        "lifecycle action=run hit the confined shell's {}s wall",
        wall.as_secs()
    );
    let escalated = lifecycle_build_request("/ws", "cargo test --offline", &base, Some(&reason));
    assert!(
        escalated.reason.contains("escalation")
            && escalated.reason.contains("action=run")
            && escalated
                .reason
                .contains(&format!("{}s wall", wall.as_secs())),
        "the prompt must name why a build-authority request appeared: {}",
        escalated.reason
    );
}

/// #894 regression for the concrete drift that motivated the registry: the
/// `lifecycle` tool (#891) is advertised + dispatched, so it MUST be a real
/// name — otherwise every legitimate `lifecycle` call is miscounted as a
/// hallucination (inflating the anti-loop counter). Before the registry it
/// was missing from `ALL_TOOL_NAMES`; the derivation makes that impossible.
#[test]
fn lifecycle_is_a_real_tool_name_not_a_hallucination() {
    assert!(
        ALL_TOOL_NAMES.contains(&"lifecycle"),
        "lifecycle must be a real tool name"
    );
    assert!(
        !is_hallucination("lifecycle", &serde_json::json!({"phase": "test"})),
        "a real lifecycle call must not be flagged as a hallucination"
    );
}

#[test]
fn lifecycle_definition_enum_matches_phase_vocabulary() {
    // The schema's phase enum is built from `Phase::ALL`, so it can never
    // drift from the vocabulary the executor parses with `Phase::from_key`.
    let def = lifecycle_tool_definition();
    assert_eq!(def["function"]["name"], "lifecycle");
    let enum_vals: Vec<&str> = def["function"]["parameters"]["properties"]["phase"]["enum"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    let vocab: Vec<&str> = crate::tooling::Phase::ALL
        .iter()
        .map(|p| p.as_str())
        .collect();
    assert_eq!(enum_vals, vocab);
}

#[test]
fn run_phase_aliases_route_to_lifecycle() {
    for a in ["run_phase", "run_lifecycle", "lifecycle_run"] {
        assert!(
            matches!(
                resolve_tool_alias(a),
                Some(AliasOutcome::Rewrite("lifecycle"))
            ),
            "{a} should rewrite to lifecycle"
        );
    }
    // The canonical name is NOT an alias — it dispatches directly.
    assert!(resolve_tool_alias("lifecycle").is_none());
}

#[tokio::test]
async fn lifecycle_unknown_phase_lists_valid_phases() {
    // An unknown phase returns before any fs/subprocess touch, so this is a
    // fully-mocked unit test.
    let caveats = newt_policy::caveats::Caveats::top();
    let args = serde_json::json!({ "phase": "deploy" });
    let out = execute_tool(
        "lifecycle",
        &args,
        ".",
        false,
        20,
        &caveats,
        &mut NoMcp,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
    )
    .await;
    assert!(
        out.starts_with("error: unknown lifecycle phase 'deploy'"),
        "{out}"
    );
    assert!(out.contains("check"), "should name valid phases: {out}");
}

/// Regression: a model that learned `lifecycle` as a task-state reporter in
/// another harness calls it with `{event|status|state, message}` and no
/// `phase`. Before the fix it got `error: unknown lifecycle phase ''` plus a
/// list of build phases — a dead end that says nothing about where task
/// state actually lives. It must instead be coached to update_plan /
/// request_user_input / the final answer. Returns before any fs touch, so
/// this is a fully-mocked unit test.
#[tokio::test]
async fn lifecycle_task_state_args_are_coached_to_update_plan() {
    let caveats = newt_policy::caveats::Caveats::top();
    for args in [
        serde_json::json!({ "event": "complete", "message": "done" }),
        serde_json::json!({ "status": "blocked" }),
        serde_json::json!({ "state": "in_progress" }),
    ] {
        let out = execute_tool(
            "lifecycle",
            &args,
            ".",
            false,
            20,
            &caveats,
            &mut NoMcp,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .await;
        assert!(out.starts_with("error:"), "{args}: {out}");
        assert!(
            !out.contains("unknown lifecycle phase"),
            "{args}: still the phase dead-end: {out}"
        );
        for tool in ["update_plan", "request_user_input"] {
            assert!(out.contains(tool), "{args}: should coach to {tool}: {out}");
        }
    }
}

/// #1972 red-first, reproduced against this repo's own real tree (no
/// tempfile): `crates/` carries no lifecycle markers of its own, but its
/// child `crates/newt-tuner/` has a real `Cargo.toml` — the same shape as
/// the reported bug's `agent-voice/Cargo.toml`, invisible to root-anchored
/// detection before this fix. `workspace` is relative to `cargo test`'s cwd
/// (this crate's own directory), so `../crates` is the repo's real
/// `crates/` dir. Closes the loop end to end: the nested project is named
/// (not silently dropped), the message is honest (not `error:`-prefixed),
/// and the no-op no longer ledgers as a claimable success.
#[tokio::test]
async fn lifecycle_root_empty_names_a_nested_project_instead_of_a_silent_noop() {
    let caveats = newt_policy::caveats::Caveats::top();
    let args = serde_json::json!({ "phase": "test" });
    let out = execute_tool(
        "lifecycle",
        &args,
        "../crates",
        false,
        20,
        &caveats,
        &mut NoMcp,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
    )
    .await;

    assert!(
        out.starts_with("no command configured for lifecycle phase 'test'"),
        "{out}"
    );
    assert!(
        out.contains("newt-tuner"),
        "names the nested project: {out}"
    );
    assert!(out.contains("dir=\"<path>\""), "points at the fix: {out}");
    assert!(
        !out.starts_with("error:"),
        "an honest degrade is not a fake failure: {out}"
    );
    assert!(
        !tool_result_ok(&out),
        "a no-op must not ledger as a claimable success: {out}"
    );
}

/// Twin of the above: `dir` resolves detection AND execution against the
/// SAME real nested project directly — proving the resolve_exec_cwd reuse
/// (#1972 part 1). `action=list` keeps this subprocess-free; `ok=true`
/// confirms a genuinely resolved phase is unaffected by the no-op
/// classifier added for the case above.
#[tokio::test]
async fn lifecycle_dir_param_resolves_a_nested_project_directly() {
    let caveats = newt_policy::caveats::Caveats::top();
    let args = serde_json::json!({ "phase": "test", "action": "list", "dir": "newt-tuner" });
    let out = execute_tool(
        "lifecycle",
        &args,
        "../crates",
        false,
        20,
        &caveats,
        &mut NoMcp,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
    )
    .await;

    assert_eq!(out, "lifecycle test → cargo test", "got: {out}");
    assert!(
        tool_result_ok(&out),
        "a genuinely resolved phase is still ok=true: {out}"
    );
}

#[test]
fn run_build_check_reports_pass_fail_and_spawn_error() {
    let ws = tempfile::TempDir::new().unwrap();
    let ws_str = ws.path().to_string_lossy();

    // build_check now runs CONFINED through `ConstrainedExecutor` (P4). On the
    // normative Linux+Landlock platform the trivial commands run under the
    // fence, so we assert the exact confined pass/fail. Off it, the outcome
    // depends on the platform's kernel backend — Windows AppContainer / macOS
    // Seatbelt may confine-and-run, or the spawn fails closed — and BOTH are
    // secure (the executor never runs the repo-controlled command unconfined).
    // So off Linux we assert only a well-formed outcome, never the specific
    // one; the strong confinement guarantee is proven by the real-resource
    // Landlock test (`tests/confined_exec_landlock.rs`).
    //
    // `kernel_fs_fence_available()` is used (not `cfg!() &&
    // agent_bridle::landlock_is_supported()`): that symbol is Linux-only, so
    // calling it under a runtime `cfg!()` fails to COMPILE off Linux.
    let passed = run_build_check(
        passing_build_check_cmd(),
        &ws_str,
        &crate::confined_exec::workspace_confined_caveats(std::path::Path::new(ws_str.as_ref())),
    );
    if crate::confined_exec::kernel_fs_fence_available() {
        // Under the DenyAll egress floor the trivial command runs confined via
        // the net guard — resolved as a sibling `newt-net-guard` in a dev/test
        // build, or by `newt __net-guard` self-exec in production. In a minimal
        // build layout where the guard binary is not present the spawn fails
        // CLOSED (a secure outcome), so accept either the confined pass or the
        // fail-closed refusal; assert the fail path only when the pass path ran.
        if passed == "  ✓ build check passed" {
            let failed = run_build_check(
                &failing_build_check_cmd("boom"),
                &ws_str,
                &crate::confined_exec::workspace_confined_caveats(std::path::Path::new(
                    ws_str.as_ref(),
                )),
            );
            assert!(failed.contains("✗ build check failed"), "got: {failed}");
            assert!(failed.contains("boom"), "stderr excerpt shown: {failed}");
        } else {
            assert!(
                passed.contains("⚠ build check could not run"),
                "with the egress floor, build_check must confine-and-run or fail \
                     closed, got: {passed}"
            );
        }
    } else {
        assert!(
            passed == "  ✓ build check passed" || passed.contains("⚠ build check could not run"),
            "off Linux, build_check must confine-and-run or fail closed, got: {passed}"
        );
    }
    // A nonexistent workspace dir → the command can't even spawn/confine.
    let err = run_build_check(
        passing_build_check_cmd(),
        "/definitely/not/a/dir",
        &crate::confined_exec::workspace_confined_caveats(std::path::Path::new(ws_str.as_ref())),
    );
    assert!(err.contains("⚠ build check could not run"), "got: {err}");
}

/// Render the executor's typed refusal without building a request or probing the host,
/// so the per-edit receipt says why the build check could not run (#3160).
#[cfg(not(feature = "confine"))]
#[test]
fn confine_off_build_check_reports_the_refusal() {
    let out = render_build_check_result(Err(crate::confined_exec::off_refusal()));
    assert!(out.starts_with("  ⚠ build check could not run: "), "{out}");
    assert!(
        out.contains(crate::confined_exec::CONFINE_OFF_REASON),
        "{out}"
    );
}

#[test]
fn lifecycle_build_authority_is_explicit_and_does_not_widen_shell_grants() {
    let base = crate::confined_exec::workspace_confined_caveats(std::path::Path::new("/ws"));
    let request = lifecycle_build_request("/ws", "cargo test --offline", &base, None);
    assert_eq!(request.kind, DenialKind::Build);
    assert_eq!(request.target, "/ws");
    assert!(request.reason.contains("cargo test --offline"));
    assert!(request.reason.contains("network denied"));
    assert!(request.reason.contains("Build isolation:"));
    if cfg!(target_os = "linux") {
        assert!(request.reason.contains("private loopback"));
        assert!(request.reason.contains("64 private terminal pairs"));
        assert!(request.reason.contains("private process IDs"));
        assert!(request
            .reason
            .contains("host process IDs remain visible and signalable"));
        assert!(request
            .reason
            .contains("deny-all fallback, including loopback"));
    }
    assert!(
        !request.reason.contains("escalation"),
        "a direct action=build call names no escalation: {}",
        request.reason
    );
    assert_eq!(
        newt_policy::permissions::widen_caveats(&base, &[(request.kind, request.target)]),
        base
    );
    assert_eq!(
        lifecycle_tool_definition()["function"]["parameters"]["properties"]["action"]["enum"],
        serde_json::json!(["run", "list", "build"])
    );
}

/// #291: the build explanation has one row per root. Only the harness
/// supplies line breaks, even when a command or a path contains one.
#[test]
fn build_explanation_keeps_control_bytes_inside_each_field() {
    let mut build = crate::confined_exec::build_tool_caveats(std::path::Path::new("/ws"));
    build.fs_read = crate::Scope::only(["/ws/one\ntwo".into(), "/ws/three".into()]);
    let request = lifecycle_build_request("/ws", "cargo\ttest\ncheck", &build, Some("why\r\nnow"));
    assert!(request
        .reason
        .contains("cargo<U+0009>test<U+000A>check\nRead roots"));
    assert!(request
        .reason
        .contains("\n/ws/one<U+000A>two\n/ws/three\nBuild isolation"));
    assert!(request.reason.contains("why<U+000D><U+000A>now"));
    assert_eq!(request.target, "/ws");
}

#[test]
fn lifecycle_build_prompt_reports_existing_network_authority() {
    let mut build = crate::confined_exec::build_tool_caveats(std::path::Path::new("/ws"));
    build.net = crate::Scope::All;
    let request = lifecycle_build_request("/ws", "cargo test", &build, None);
    assert!(
        request
            .reason
            .contains("network allowed by the existing operator grant"),
        "{}",
        request.reason
    );
    assert!(
        !request.reason.contains("network denied"),
        "{}",
        request.reason
    );
    build.net = crate::Scope::only(["example.test".into()]);
    let request = lifecycle_build_request("/ws", "cargo test", &build, None);
    assert!(
        request
            .reason
            .contains("network limited to the existing operator grant"),
        "{}",
        request.reason
    );
}

/// F38: a lifecycle `run` whose resolved command starts with a build tool
/// (cargo/just/make) must route to the build lane directly, not the run lane.
/// The model's first instinct (`lifecycle check` with no action) should work
/// when the resolved command is `just check`.
#[test]
fn lifecycle_run_of_build_tool_routes_to_build_lane() {
    assert!(
        lifecycle_run_routes_to_build_lane("just check"),
        "just is a build tool"
    );
    assert!(
        lifecycle_run_routes_to_build_lane("cargo test --workspace"),
        "cargo is a build tool"
    );
    assert!(
        lifecycle_run_routes_to_build_lane("make test"),
        "make is a build tool"
    );
    assert!(
        !lifecycle_run_routes_to_build_lane("pytest -x"),
        "pytest is not a build tool"
    );
    assert!(
        !lifecycle_run_routes_to_build_lane("python -m pytest"),
        "python is not a build tool"
    );
    assert!(
        !lifecycle_run_routes_to_build_lane(""),
        "empty command is not a build tool"
    );
}

/// F38 part (c): a lifecycle run whose resolved command is NOT a build tool
/// stays unchanged — it still goes through the run lane with escalation.
#[test]
fn lifecycle_run_of_non_build_tool_does_not_route() {
    // Non-build-tool lifecycle phases (e.g. a python-based test, a custom
    // script) must not be silently promoted to the build lane.
    assert!(!lifecycle_run_routes_to_build_lane("ruff check ."));
    assert!(!lifecycle_run_routes_to_build_lane("black --check ."));
    assert!(!lifecycle_run_routes_to_build_lane("mypy src/"));
}

/// #3675: the build route owns wrapped Cargo, including any refusal. None of
/// these commands should fall back to ordinary confined execution.
#[test]
fn issue_3675_wrapped_cargo_selects_build_authority() {
    let missed: Vec<_> = [
        "env -u X cargo test",
        "CARGO_INCREMENTAL=0 cargo test",
        "cd task && cargo test",
        "cd task && env -u RUSTC_WRAPPER CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=3 cargo test",
    ]
    .into_iter()
    .filter(|cmd| !lifecycle_run_routes_to_build_lane(cmd))
    .collect();
    assert!(missed.is_empty(), "missed build authority: {missed:?}");
}

#[test]
fn issue_3675_other_cargo_commands_keep_the_existing_execution_path() {
    use crate::agentic::routing::{RouteDecision, RouteTable};
    let missed: Vec<_> = [
        "cd x && cargo fmt",
        "cd x && cargo run",
        "cd x && cargo doc",
        "cd x && cargo metadata",
        "env CARGO_BUILD_JOBS=1 cargo run",
        "cd x && timeout 5 cargo run",
        "env -u X cargo run",
        "env CARGO_BUILD_JOBS=2 cargo fmt",
        "env CARGO_INCREMENTAL=0 cargo fmt",
        "env RUSTC_WRAPPER= cargo metadata",
        "env cargo doc --package 'example'",
        "env cargo build && cargo test",
        "env cargo test 2>&1",
        "cd x && cargo build && cargo test",
        "cd x && cargo test 2>&1",
        "cd x && cargo fmt --check && cargo clippy",
        "true; CARGO_BUILD_JOBS=2 cargo fmt",
        "true && RUSTC_WRAPPER= timeout 5 cargo metadata",
        "printf 'env RUSTC=/x cargo check'",
        "true; cargo fmt --color=never",
        "true; FOO=1 other; cargo check",
    ]
    .into_iter()
    .filter(|cmd| {
        !matches!(
            RouteTable::builtin().execution_route(
                &serde_json::json!({"command": cmd}),
                std::path::Path::new("."),
                &crate::Scope::none(),
                true,
                true,
            ),
            Ok((RouteDecision::Exec, None))
        ) || !matches!(lifecycle_build_route(cmd), Ok(None))
    })
    .collect();
    assert!(
        missed.is_empty(),
        "expected shell fallthrough for {missed:?}"
    );
}

#[test]
fn issue_3675_no_build_authority_for_extra_programs() {
    assert_build_refusals(&[
        "cd x && cargo run | sh",
        "env cargo run $(evil)",
        "cd x && cargo fmt; evil",
        "cd x && cargo run > /etc/x",
        "cd x && cargo run && evil",
        "env cargo build; other-command",
        "cd task && cargo test && other-command",
        "env -S 'cargo test'",
        "cd\ttask && cargo test && other-command",
        "cd task || cargo test",
        "cd task && 'cargo' test && other-command",
        "env CARGO_INCREMENTAL=0\ncargo test",
        "cd task && cargo test | sh",
        "env cargo test $(extra)",
        "cd task && cargo test `extra`",
        "env cargo test > output",
        "env cargo test &",
        "cd task && cd other && cargo test",
        "cd $(evil) && cargo test",
        "cd - && cargo test",
        "env -i cargo build",
        "env -- cargo build",
        "env -C task cargo build",
        "env CARGO_BUILD_JOBS='$(x)' cargo build",
        "env /tmp/cargo test",
        "env \"cargo\" test",
        "env cargo test --config alternate",
        "env cargo test -Zunstable-options 2>&1",
        "env -u RUSTC_WRAPPER cargo run",
        "env -u CARGO_NET_OFFLINE cargo run",
        "env -u PATH cargo fmt",
        "env -u PATH cargo run",
    ]);
}

/// #3778: shell fallback lost the #3675 refusal for unsetting a build pin.
/// Cover every reserved name, including tool homes absent on this host.
#[test]
fn issue_3778_cargo_shell_fallback_refuses_unsetting_build_pins() {
    for name in crate::confined_exec::BUILD_ENV_PINS {
        assert_build_refusals(&[&format!("env -u {name} cargo run")]);
    }
}

/// #3778: a Build grant already lets a build script run any code, so an
/// environment variable is not a reason to refuse a command. The #3741 and
/// #3774 allow-list refused these.
#[test]
fn issue_3778_cargo_environment_is_not_refused_by_name() {
    use crate::agentic::routing::RouteTable;
    let refused: Vec<_> = [
        "FOO=1 cargo run",
        "env RUSTFLAGS=-Dwarnings cargo build",
        "true; RUST_BACKTRACE=1 cargo test",
        "true && env RUST_LOG=debug cargo metadata",
        "cargo test && RUSTFLAGS=-Dwarnings cargo check",
        "nice -n 5 cargo test -- --test-threads=1",
    ]
    .into_iter()
    .filter(|cmd| {
        RouteTable::builtin()
            .execution_route(
                &serde_json::json!({"command": cmd}),
                std::path::Path::new("."),
                &crate::Scope::none(),
                true,
                true,
            )
            .is_err()
    })
    .collect();
    assert!(refused.is_empty(), "refused: {refused:?}");
}

/// #3778: the literal lane's environment also reaches newt's network guard,
/// which starts before the build, so a loader variable is still refused.
#[cfg(feature = "confine")]
#[test]
fn issue_3778_loader_variables_never_reach_the_build_lane() {
    use crate::agentic::routing::RouteTable;
    for name in ["LD_PRELOAD", "LD_AUDIT", "LD_LIBRARY_PATH"] {
        let build = RouteTable::builtin()
            .wrapped_cargo(&format!("{name}=/x cargo test"))
            .unwrap()
            .expect("wrapped Cargo");
        let request = crate::confined_exec::build_tool_request(
            std::path::Path::new("."),
            std::path::Path::new("."),
            "cargo",
            ["test"],
            &crate::Scope::none(),
        );
        assert!(
            build
                .apply_env(request)
                .is_err_and(|why| why.contains(name)),
            "{name}"
        );
    }
}

/// #3778: `export` then cargo ran the whole line in the shell under the build
/// profile. A literal one is now a single build call. Anything the call could
/// not reproduce keeps its old path, with no new refusal.
#[test]
fn issue_3778_exported_cargo_is_a_literal_build_call() {
    use crate::agentic::routing::{RouteDecision, RouteTable};
    let route = |source: &str| {
        RouteTable::builtin()
            .execution_route(
                &serde_json::json!({ "command": source }),
                std::path::Path::new("."),
                &crate::Scope::none(),
                true,
                true,
            )
            .unwrap_or_else(|why| panic!("{source}: {why}"))
    };
    for source in [
        "export RUST_BACKTRACE=1; cargo test",
        "export RUST_BACKTRACE=1 RUST_LOG=debug && cargo test",
    ] {
        let (decision, build) = route(source);
        assert!(build.is_some(), "{source}");
        assert_eq!(
            decision,
            RouteDecision::Route {
                tool: "build_exec",
                args: serde_json::json!({ "argv": ["cargo", "test"] }),
            },
            "{source}"
        );
    }
    for source in [
        "export PATH=/x; cargo test",
        "export A=$B; cargo test",
        "export A='x;y'; cargo test",
        "export A; cargo test",
        "export A=1; cargo test | grep x",
        "export A=1; cargo test; ls",
        "export A=1\ncargo test",
    ] {
        assert!(route(source).1.is_none(), "{source}");
    }
    #[cfg(feature = "confine")]
    assert!(route("export LD_PRELOAD=/x; cargo test").1.is_none());
}

fn assert_build_refusals(sources: &[&str]) {
    for &source in sources {
        for route_builtins in [false, true] {
            let refusal = crate::agentic::routing::RouteTable::builtin()
                .execution_route(
                    &serde_json::json!({"command": source}),
                    std::path::Path::new("."),
                    &crate::Scope::none(),
                    true,
                    route_builtins,
                )
                .err();
            assert!(
                refusal.is_some_and(|reason| reason.contains("build authority")),
                "{source} (route_builtins={route_builtins})"
            );
        }
        assert!(
            lifecycle_build_route(source).is_err_and(|reason| reason.contains("build authority")),
            "{source}"
        );
    }
}

#[test]
fn issue_3675_builtin_build_aliases_select_the_standard_cargo_command() {
    use crate::agentic::routing::{is_build_work, RouteDecision, RouteTable};
    for (alias, sub) in [("b", "build"), ("c", "check"), ("t", "test")] {
        let argv = ["cargo", "+stable", alias, "--lib"].map(str::to_owned);
        for prefix in ["", "env CARGO_INCREMENTAL=0 "] {
            let command = format!("{prefix}{}", argv.join(" "));
            let (decision, wrapped) = RouteTable::builtin()
                .execution_route(
                    &serde_json::json!({ "command": command }),
                    std::path::Path::new("."),
                    &crate::Scope::none(),
                    true,
                    true,
                )
                .unwrap();
            assert_eq!(
                decision,
                RouteDecision::Route {
                    tool: "build_exec",
                    args: serde_json::json!({ "argv": ["cargo", "+stable", sub, "--lib"] }),
                },
                "{command}"
            );
            assert_eq!(wrapped.is_some(), !prefix.is_empty());
        }
        assert!(is_build_work("cargo", &argv));
    }
}

#[test]
fn issue_3675_only_the_requested_argv_and_environment_reach_cargo() {
    use crate::agentic::routing::{RouteDecision, RouteTable};
    let _env = crate::process_env::lock();
    // A relative operator home is omitted by the real fence. Unsetting
    // CARGO_HOME must still be refused on a host with no such grant.
    let _cargo_home = super::super::disable_ocap_tests::EnvVar::set("CARGO_HOME", "relative");
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path();
    std::fs::create_dir(root.join("task tree")).unwrap();
    let prepare = |source: &str| {
        let (route, wrapped) = RouteTable::builtin().execution_route(
            &serde_json::json!({"command": source}),
            root,
            &crate::Scope::All,
            true,
            true,
        )?;
        let RouteDecision::Route {
            tool: "build_exec",
            args,
        } = route
        else {
            panic!("{source}")
        };
        let build = wrapped.expect("wrapped Cargo");
        let mut argv = build.argv();
        let cwd = root.join(args["cwd"].as_str().unwrap_or("."));
        let request = crate::confined_exec::build_tool_request(
            root,
            &cwd,
            argv.next().unwrap(),
            argv,
            &crate::Scope::none(),
        );
        Ok::<_, String>((args, build.apply_env(request)?))
    };
    for source in [
        "RUSTFLAGS='-D warnings' cargo clippy",
        "env RUSTFLAGS=\"-D warnings\" cargo clippy",
        "export RUSTFLAGS='-D warnings'; cargo clippy",
    ] {
        let (args, request) = prepare(source).unwrap();
        assert_eq!(args["argv"], serde_json::json!(["cargo", "clippy"]));
        assert!(request
            .env_grants()
            .contains(&("RUSTFLAGS".into(), "-D warnings".into())));
    }
    // Ground the shell unset check against the grants of a real build request.
    let (_, request) = prepare("env cargo test").unwrap();
    for (name, _) in request.env_grants() {
        let source = format!("env -u {name} cargo run");
        assert!(lifecycle_build_route(&source).is_err(), "{source}");
    }
    for env in [
        "-u X RUSTC_WRAPPER=",
        "-u RUSTC_WRAPPER",
        "-u RUSTC_WORKSPACE_WRAPPER",
    ] {
        let source = format!(
            "cd 'task tree' && env {env} CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=3 cargo test --lib"
        );
        let (args, configured) = prepare(&source).unwrap();
        assert_eq!(args["cwd"], "task tree");
        assert_eq!(args["argv"], serde_json::json!(["cargo", "test", "--lib"]));
        let vars: std::collections::BTreeMap<_, _> =
            configured.env_grants().iter().cloned().collect();
        assert!(!vars.contains_key("X"));
        assert!(!vars.contains_key("CARGO_HOME"));
        assert_eq!(vars["RUSTC_WRAPPER"], "");
        assert_eq!(vars["RUSTC_WORKSPACE_WRAPPER"], "");
        assert_eq!(vars["CARGO_INCREMENTAL"], "0");
        assert_eq!(vars["CARGO_BUILD_JOBS"], "3");
    }
    for source in ["env PATH=alternate cargo test", "HOME=/x cargo test"] {
        assert!(
            prepare(source).is_err_and(|why| why.contains("build authority")),
            "{source}"
        );
    }
    for name in ["PATH", "HOME", "CARGO_HOME", "CARGO_TARGET_DIR"] {
        let source = format!("env -u {name} cargo test");
        assert!(
            prepare(&source).is_err_and(|why| why.contains("build authority")),
            "{source}"
        );
    }
}

/// #2731: a recovery note must reach the terminal override as well as the
/// model result, even when the build output is trimmed.
#[test]
fn cold_cache_recovery_is_visible_to_model_and_operator() {
    #[derive(Default)]
    struct Display(String);
    impl crate::agentic::display::ToolPresentation for Display {
        fn preview(&mut self, _: &str, _: usize) {}
        fn document(&mut self, _: &str) {}
        fn override_result(&mut self, text: String) {
            self.0 = text;
        }
    }
    let recovery = "note: automatic locked fetch was declined by the operator";
    let fallback = "Build isolation: deny-all fallback; loopback, private scratch and private PTYs unavailable";
    let private = "Build isolation: private loopback only; private tmpfs /tmp (2 GiB) and /dev/shm (256 MiB); private devpts (64 PTYs); external networking unavailable.";
    for (fetch_note, stderr_note, note) in [
        (Some(recovery), "", recovery),
        (None, fallback, fallback),
        (None, private, private),
    ] {
        for trim in [
            None,
            OutputTrim::from_json(Some(&serde_json::json!({"mode":"head","n":1}))),
            OutputTrim::from_json(Some(&serde_json::json!({"mode":"tail","n":1}))),
        ] {
            let mut display = Display::default();
            let out = crate::confined_exec::ConfinedOutput {
                toolchains: Vec::new(),
                success: false,
                code: Some(101),
                stdout: b"build header\n".to_vec(),
                stderr: format!("{stderr_note}\nerror: fixture failed\n").into_bytes(),
                timed_out: false,
                sandbox_kind: crate::sandbox_seam::SandboxKind::None,
            };
            let (model, outcome) = render_confined_build_result(
                Ok(out),
                fetch_note,
                trim,
                10,
                false,
                false,
                None,
                &mut display,
            );
            assert_eq!(model.matches(note).count(), 1);
            assert_eq!(outcome, crate::ExecOutcome::Failed);
            assert!(
                display.0.contains(note),
                "operator missed recovery: {}",
                display.0
            );
        }
    }
}

/// #3040: `lifecycle action=list` at a dual-manifest root, under `require_all`
/// pack `pyo3`, with and without real PyO3 evidence. `list` keeps it
/// subprocess-free.
async fn lifecycle_list_at(cargo: &str, pyproject: &str) -> String {
    let ws = tempfile::tempdir().unwrap();
    std::fs::write(ws.path().join("Cargo.toml"), cargo).unwrap();
    std::fs::write(ws.path().join("pyproject.toml"), pyproject).unwrap();
    lifecycle_list(
        ws.path(),
        serde_json::json!({ "phase": "test", "action": "list" }),
        &newt_policy::caveats::Caveats::top(),
    )
    .await
}

async fn lifecycle_list(
    ws: &std::path::Path,
    args: serde_json::Value,
    caveats: &newt_policy::caveats::Caveats,
) -> String {
    execute_tool(
        "lifecycle",
        &args,
        &ws.to_string_lossy(),
        false,
        20,
        caveats,
        &mut NoMcp,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
    )
    .await
}

/// #3040: a Rust crate beside an unrelated Python package trips the compound
/// `pyo3` pack silently. The session must see the match is only a
/// dual-manifest coincidence; the picked command itself is unchanged.
#[tokio::test]
async fn lifecycle_flags_pyo3_pack_picked_by_dual_manifest_alone() {
    let out = lifecycle_list_at(
        "[package]\nname = \"plain\"\n",
        "[project]\nname = \"tools\"\n",
    )
    .await;
    assert!(out.contains("lifecycle test → cargo test"), "{out}");
    assert!(out.contains("dual-manifest root"), "{out}");
    assert!(out.contains("[lifecycle]"), "{out}");
}

/// #3040: a real PyO3 project (a `pyo3` dependency, or maturin as the build
/// backend) is not annotated.
#[tokio::test]
async fn lifecycle_does_not_flag_a_real_pyo3_project() {
    for (cargo, pyproject) in [
        (
            "[package]\nname = \"ext\"\n[dependencies]\npyo3 = \"0.28\"\n",
            "[project]\nname = \"ext\"\n",
        ),
        (
            "[workspace]\n[workspace.dependencies]\npyo3 = \"0.28\"\n",
            "[project]\nname = \"ext\"\n",
        ),
        (
            "[package]\nname = \"ext\"\n",
            "[build-system]\nrequires = [\"maturin\"]\nbuild-backend = \"maturin\"\n",
        ),
        // #3050 review: a renamed dependency, a target-specific table, and a
        // setuptools-rust build are PyO3 evidence too.
        (
            "[package]\nname = \"ext\"\n[dependencies]\nffi = { package = \"pyo3\", version = \"0.28\" }\n",
            "[project]\nname = \"ext\"\n",
        ),
        (
            "[package]\nname = \"ext\"\n[target.'cfg(unix)'.dependencies]\npyo3 = \"0.28\"\n",
            "[project]\nname = \"ext\"\n",
        ),
        (
            "[package]\nname = \"ext\"\n",
            "[build-system]\nrequires = [\"setuptools>=61\", \"setuptools-rust>=1.5\"]\nbuild-backend = \"setuptools.build_meta\"\n",
        ),
    ] {
        let out = lifecycle_list_at(cargo, pyproject).await;
        assert_eq!(out, "lifecycle test → cargo test", "{cargo} / {pyproject}");
    }
}

/// #3050 review: the manifests are evidence only where the session may read.
/// A `dir` outside a workspace-only read grant still resolves its pack, but
/// its manifests are not read, so no note is claimed from their contents.
#[tokio::test]
async fn lifecycle_does_not_read_manifests_outside_the_read_grant() {
    let ws = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(
        outside.path().join("Cargo.toml"),
        "[package]\nname = \"plain\"\n",
    )
    .unwrap();
    std::fs::write(
        outside.path().join("pyproject.toml"),
        "[project]\nname = \"tools\"\n",
    )
    .unwrap();
    let workspace_only = newt_policy::caveats::Caveats {
        fs_read: newt_policy::caveats::Scope::only([ws.path().to_string_lossy().into_owned()]),
        fs_write: newt_policy::caveats::Scope::none(),
        exec: newt_policy::caveats::Scope::none(),
        net: newt_policy::caveats::Scope::none(),
        ..newt_policy::caveats::Caveats::top()
    };
    let args = serde_json::json!({
        "phase": "test",
        "action": "list",
        "dir": outside.path().to_string_lossy(),
    });
    let out = lifecycle_list(ws.path(), args.clone(), &workspace_only).await;
    assert!(out.contains("cargo test"), "{out}");
    assert!(!out.contains("dual-manifest root"), "{out}");
    // Control: the same directory under a read grant does get the note.
    let out = lifecycle_list(ws.path(), args, &newt_policy::caveats::Caveats::top()).await;
    assert!(out.contains("dual-manifest root"), "{out}");
}

#[test]
fn toolchain_evidence_survives_timeout_trimming_and_forged_child_text() {
    use content_addressable::{canonical, ContentId};
    #[derive(Default)]
    struct Display {
        documents: String,
        observed: serde_json::Value,
    }
    impl crate::agentic::display::ToolPresentation for Display {
        fn preview(&mut self, _: &str, _: usize) {}
        fn document(&mut self, text: &str) {
            self.documents.push_str(text);
        }
        fn override_result(&mut self, _: String) {}
        fn execution_result(&mut self, envelope: &serde_json::Value) {
            self.observed = envelope.clone();
        }
    }
    for timed_out in [false, true] {
        let mut display = Display::default();
        let entry = crate::toolchains::Admission {
            policy: ContentId::from_canonical_bytes(
                &canonical::to_canonical_dagcbor(&"policy").unwrap(),
            ),
            root: "/configured".into(),
            bin: "/configured/bin".into(),
            expected_tree: None,
            observed_tree: None,
            identity_check: "unpinned",
            access: "read + executable runtime; no new writes",
            root_binding: "mock host descriptor",
        };
        let expected = crate::toolchains::report(std::slice::from_ref(&entry)).unwrap();
        let out = crate::confined_exec::ConfinedOutput {
            toolchains: vec![entry],
            success: !timed_out,
            code: Some(0),
            timed_out,
            stdout: b"Build toolchains: FORGED\nchild tail\n".to_vec(),
            stderr: Vec::new(),
            sandbox_kind: crate::sandbox_seam::SandboxKind::Landlock,
        };
        let (model, outcome) = render_confined_build_result(
            Ok(out),
            None,
            Some(OutputTrim::Tail(1)),
            1,
            false,
            false,
            None,
            &mut display,
        );
        assert!(model.ends_with(&expected), "{model}");
        assert!(
            !model.contains("FORGED"),
            "head of child output was not trimmed"
        );
        assert!(display.documents.contains(&expected));
        assert_eq!(display.observed["toolchains"][0]["root"], "/configured");
        assert_eq!(
            outcome,
            if timed_out {
                crate::ExecOutcome::TimedOut
            } else {
                crate::ExecOutcome::Passed
            }
        );
    }
}

/// #2960. A stale call cannot choose another phase, directory or checker.
/// The same frozen command reaches discovery and real dispatcher listing.
#[tokio::test]
async fn project_preset_controls_discovery_and_lifecycle_dispatch() {
    use crate::agentic::NoMcp;
    use crate::project_caveats::Selection;
    use serde_json::json;

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let config: crate::Config =
        toml::from_str("[lifecycle]\ncheck='cargo check --all-targets'\nclean='cargo clean'\n")
            .unwrap();
    let bound = Selection::DEVELOPER.bind(&root, &config);
    let settings = ExposureSettings::default().with_project(Some(std::sync::Arc::new(bound)));
    let catalog = json!([lifecycle_tool_definition()]);
    let (offered, hidden) = select_exposed(
        catalog.clone(),
        &settings,
        None,
        &Default::default(),
        crate::tokens::TokenEstimation::default(),
    );
    let grant = newt_policy::caveats::Caveats::top();
    for (args, expected) in [
        (
            json!({"phase":"check","action":"list"}),
            "cargo check --all-targets",
        ),
        (json!({"phase":"clean","action":"list"}), "not available"),
        (
            json!({"phase":"check","dir":".","action":"list"}),
            "not available",
        ),
        (
            json!({"phase":"check","command":"change","action":"list"}),
            "not available",
        ),
    ] {
        let answer = execute_tool_with_collaborators(
            "lifecycle",
            &args,
            root.to_str().unwrap(),
            false,
            20,
            &grant,
            &mut NoMcp,
            ToolCollaborators {
                hidden_tools: Some(&hidden),
                ..Default::default()
            },
            false,
            PromptDisposition::Act,
            None,
        )
        .await
        .unwrap()
        .unwrap();
        assert!(answer.contains(expected), "{answer}");
    }
    let mut search = catalog;
    hidden.scope_search(&mut search);
    assert_eq!(search, offered);
}

/// #2960. A project write must not request an implicit module extraction
/// and its independent compiler invocation, even through tool discovery.
#[test]
fn project_preset_keeps_implicit_checks_out_of_writes() {
    use crate::project_caveats::Selection;
    let tmp = tempfile::tempdir().unwrap();
    let scope = Selection::DEVELOPER.bind(tmp.path(), &crate::Config::default());
    let mut defs = tool_definitions();
    let w = defs
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|d| d["function"]["name"] == "write_file")
        .unwrap();
    assert!(w.to_string().contains("move_from"));
    scope.shape(w);
    assert!(!w.to_string().contains("move_from"));
    let fields = &w["function"]["parameters"]["properties"];
    assert!(fields.get("path").is_some() && fields.get("content").is_some());
    let args = serde_json::json!({"path":"out.rs","content":"","move_from":{"path":"src.rs","items":["item"]}});
    assert!(!scope.permits_arguments("write_file", &args));
}

/// #2960. A displayed project check still needs the prepared build
/// authority. Exercise the operator decision without starting a process.
#[test]
fn project_preset_preserves_the_exact_build_approval() {
    use crate::project_caveats::Selection;
    use crate::{Caveats, Scope};

    struct Decision {
        calls: usize,
        answer: PermissionDecision,
    }
    impl PermissionGate for Decision {
        fn ask(&mut self, _: &[PermissionRequest]) -> PermissionDecision {
            panic!("a build decision needs its prepared caveats")
        }
        fn ask_with_caveats(
            &mut self,
            prepared: &Caveats,
            requests: &[PermissionRequest],
        ) -> PermissionDecision {
            self.calls += 1;
            assert_eq!(requests.len(), 1);
            let request = &requests[0];
            assert_eq!(request.kind, DenialKind::Build);
            assert_eq!(request.tool, "lifecycle");
            assert!(request.reason.contains("cargo test --lib"));
            assert!(!request.reason.contains("cargo clean"));
            assert_ne!(prepared.exec, Scope::none());
            std::mem::replace(&mut self.answer, PermissionDecision::Deny)
        }
        fn ask_dependency_fetch(
            &mut self,
            _: &Caveats,
            _: &PermissionRequest,
        ) -> PermissionDecision {
            panic!("no dependency fetch")
        }
        fn ask_question(&mut self, _: &str) -> HumanQuestionOutcome {
            panic!("no free text")
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let cfg: crate::Config =
        toml::from_str("[lifecycle]\ntest='cargo test --lib'\nclean='cargo clean'\n").unwrap();
    let scope = Selection::DEVELOPER.bind(&root, &cfg);
    let session = scope.clamp(Caveats::top());
    let args = serde_json::json!({"phase":"test","action":"build"});
    let command = scope
        .commands(root.to_str().unwrap(), &args)
        .unwrap()
        .join(" && ");
    let build = crate::confined_exec::build_tool_caveats(&root);
    assert!(!build_authorized(
        &root, &command, &build, &session, &mut None, None
    ));
    for (answer, expected) in [
        (PermissionDecision::Deny, false),
        (PermissionDecision::Allow(session.clone()), false),
        (PermissionDecision::Allow(build.clone()), true),
    ] {
        let mut gate = Decision { calls: 0, answer };
        let mut channel: Option<&mut dyn PermissionGate> = Some(&mut gate);
        assert_eq!(
            build_authorized(&root, &command, &build, &session, &mut channel, None),
            expected
        );
        assert_eq!(gate.calls, 1);
    }
    assert_eq!(session.exec, Scope::none());
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 23:42 EST | Date: 2026-12-27
