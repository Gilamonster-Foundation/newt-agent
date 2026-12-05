use super::*;

/// Real file reads supply fresh evidence on each round. The backend completes
/// after three reads, so a one-round cap needs two renewals and a final answer
/// round. This grounds the progress policy in all four production HTTP loops.
struct ToolsThenAnswer {
    wire: &'static str,
    calls: Arc<AtomicUsize>,
    tools: Vec<(&'static str, serde_json::Value)>,
    answer: &'static str,
}

impl Respond for ToolsThenAnswer {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        let tool = self.tools.get(n);
        let call = request_has_tools(req) && tool.is_some();
        let (name, args) = tool.cloned().unwrap_or(("", serde_json::Value::Null));
        let answer = if tool.is_none() {
            self.answer
        } else {
            "Premature stop."
        };
        let body = match self.wire {
            "ollama" => serde_json::json!({"message": {
                "role":"assistant", "content": if call { "" } else { answer },
                "tool_calls": if call { vec![serde_json::json!({"function": {
                    "name":name, "arguments":args
                }})] } else { vec![] }
            }, "done":true}),
            "anthropic" => serde_json::json!({"id":format!("msg_{n}"),"type":"message",
                "role":"assistant","model":"test-model", "stop_reason":if call {"tool_use"} else {"end_turn"},
                "content":if call { vec![serde_json::json!({"type":"tool_use","id":format!("call_{n}"),
                    "name":name,"input":args})] } else {vec![serde_json::json!({"type":"text","text":answer})]}
            }),
            "responses" => serde_json::json!({"id":format!("resp_{n}"),"status":"completed",
                "output":if call {vec![serde_json::json!({"type":"function_call","id":format!("fc_{n}"),
                    "call_id":format!("call_{n}"),"name":name,"arguments":args.to_string()})]}
                    else {vec![serde_json::json!({"type":"message","role":"assistant","content":[{"type":"output_text","text":answer}]})]}
            }),
            _ => serde_json::json!({"choices":[{"message":{"role":"assistant",
                "content":if call {""} else {answer},
                "tool_calls":if call {vec![serde_json::json!({"type":"function","id":format!("call_{n}"),
                    "function":{"name":name,"arguments":args.to_string()}})]} else {vec![]}},
                "finish_reason":if call {"tool_calls"} else {"stop"}}]}),
        };
        ResponseTemplate::new(200).set_body_json(body)
    }
}

/// #3373: spelling changes and a filler command cannot hide a repeated broker
/// refusal, but retrying after a new commit is legitimate. Only broker I/O is mocked.
#[cfg(feature = "confine")]
#[tokio::test(start_paused = true)]
#[serial_test::serial(anthropic_loop_env)]
async fn governed_push_refusal_stops_only_for_the_same_commit() {
    let _env = crate::agentic::anthropic_loop_tests::test_env(false);
    for (second_command, second_push, stop) in [
        ("git push origin", ("commit-a", "task", false), true),
        ("git push origin task", ("commit-b", "task", false), false),
        ("git push origin", ("commit-a", "other", false), false),
        ("git push origin", ("commit-a", "task", true), false),
    ] {
        let (answer, end) = tools::native_git::PUSH_FIXTURE
            .scope(
                std::cell::RefCell::new(vec![("commit-a", "task", false), second_push].into_iter()),
                scripted_publication(
                    ["git push origin task", "cd .", second_command],
                    display::PRE_PUSH_REFUSAL,
                    stop,
                ),
            )
            .await;
        if stop {
            assert_eq!(end, Some(crate::TurnEndReason::RepeatedPushRefusal));
            assert!(
                answer.contains("Stopped: governed `git push`")
                    && answer.contains("pre-push hook refused"),
                "{answer}"
            );
        }
    }
}

/// A refused merge is the same operation only for the same PR, pinned head,
/// and reason. The broker's forge response and human decision are mocked.
#[cfg(feature = "confine")]
#[tokio::test(start_paused = true)]
#[serial_test::serial(anthropic_loop_env)]
async fn governed_merge_refusal_stops_only_for_the_same_pr_head_and_reason() {
    let _env = crate::agentic::anthropic_loop_tests::test_env(false);
    for (second_merge, stop) in [
        ((7, "head-a", true), true),
        ((7, "head-b", true), false),
        ((8, "head-a", true), false),
        ((7, "head-a", false), false),
    ] {
        let second_command = if second_merge.0 == 7 {
            "gh pr merge 7"
        } else {
            "gh pr merge 8"
        };
        let (answer, end) = tools::native_git::gh_merge::MERGE_FIXTURE
            .scope(
                std::cell::RefCell::new([(7, "head-a", true), second_merge].into_iter()),
                scripted_publication(
                    ["gh pr merge 7", "cd .", second_command],
                    "operator did not approve squash merge",
                    stop,
                ),
            )
            .await;
        if stop {
            assert_eq!(end, Some(crate::TurnEndReason::RepeatedMergeRefusal));
            assert!(
                answer.contains("Stopped: governed `gh pr merge`")
                    && answer.contains("operator did not approve squash merge"),
                "{answer}"
            );
        }
    }
}

/// #3493: both scripts still reach their brokers when the process environment
/// turns the OCAP bypass on, as a sibling test can at any moment.
#[cfg(feature = "confine")]
#[tokio::test(start_paused = true)]
#[serial_test::serial(anthropic_loop_env)]
async fn governed_refusal_scripts_ignore_a_live_ocap_bypass() {
    let _lock = tools::disable_ocap_tests::env_lock().await;
    let _bypass = tools::disable_ocap_tests::EnvVar::set("NEWT_DISABLE_OCAP", "1");
    let _env = crate::agentic::anthropic_loop_tests::test_env(false);
    let (_, end) = tools::native_git::gh_merge::MERGE_FIXTURE
        .scope(
            std::cell::RefCell::new([(7, "head-a", true), (7, "head-a", true)].into_iter()),
            scripted_publication(
                ["gh pr merge 7", "cd .", "gh pr merge 7"],
                "operator did not approve squash merge",
                true,
            ),
        )
        .await;
    assert_eq!(end, Some(crate::TurnEndReason::RepeatedMergeRefusal));
    let (_, end) = tools::native_git::PUSH_FIXTURE
        .scope(
            std::cell::RefCell::new(
                vec![("commit-a", "task", false), ("commit-a", "task", false)].into_iter(),
            ),
            scripted_publication(
                ["git push origin task", "cd .", "git push origin"],
                display::PRE_PUSH_REFUSAL,
                true,
            ),
        )
        .await;
    assert_eq!(end, Some(crate::TurnEndReason::RepeatedPushRefusal));
}

#[cfg(feature = "confine")]
async fn scripted_publication(
    commands: [&str; 3],
    refusal: &str,
    stop: bool,
) -> (String, Option<crate::TurnEndReason>) {
    // #3493: these scripts test the governed brokers, so pin the confined mode
    // on this thread. Live `NEWT_DISABLE_OCAP`, which sibling tests flip under
    // another lock, would otherwise route the commands past both brokers.
    let _confined = crate::launch_authority::ScopedAuthority::new(false, false);
    let server = MockServer::start().await;
    let calls = Arc::new(AtomicUsize::new(0));
    Mock::given(method("POST"))
        .respond_with(ToolsThenAnswer {
            wire: "ollama",
            calls: calls.clone(),
            tools: commands
                .into_iter()
                .map(|command| ("run_command", serde_json::json!({"command":command})))
                .collect(),
            answer: "Script finished.",
        })
        .mount(&server)
        .await;
    let uri = server.uri();
    let messages = msgs();
    let caveats = Caveats {
        fs_read: crate::Scope::none(),
        ..Caveats::top()
    };
    let mut end = None;
    let mut events = Vec::new();
    let mut ctx = hard_budget_ctx(
        &uri,
        &messages,
        &caveats,
        "Publish the task branch.",
        BackendKind::Ollama,
    );
    ctx.workspace = ".";
    ctx.safe_context = None;
    ctx.max_tool_rounds = 8;
    ctx.action_nudges = false;
    ctx.end_reason = Some(&mut end);
    ctx.tool_events = Some(&mut events);
    let mut mcp = NoMcp;
    let mut turn = Box::pin(chat_complete(ctx, &mut mcp));
    // Local HTTP uses real I/O; keep the paused clock from auto-advancing
    // request deadlines while wiremock services a request.
    let answer = loop {
        tokio::select! {
            result = &mut turn => break result.unwrap().0,
            _ = tokio::task::yield_now() => {},
        }
    };
    drop(turn);
    let requests = server.received_requests().await.unwrap();
    // #3493: a failure names what each request carried and what each fixture holds.
    let pushes = tools::native_git::PUSH_FIXTURE
        .try_with(|calls| calls.borrow().len())
        .unwrap_or(0);
    let merges = tools::native_git::gh_merge::MERGE_FIXTURE
        .try_with(|calls| calls.borrow().len())
        .unwrap_or(0);
    let seen = || {
        let shape: Vec<_> = requests
            .iter()
            .map(|r| String::from_utf8_lossy(&r.body).contains(refusal))
            .collect();
        format!("refusal per request={shape:?} fixtures left: push={pushes} merge={merges} answer={answer:?}")
    };
    assert!(
        requests
            .get(2)
            .is_some_and(|r| String::from_utf8_lossy(&r.body).contains(refusal)),
        "requests[2] lacks the refusal: {}",
        seen()
    );
    assert!(
        pushes == 0 && merges == 0,
        "both attempts must reach their broker: {}",
        seen()
    );
    assert_eq!(events.len(), 3, "{answer}");
    if stop {
        assert_eq!(calls.load(Ordering::SeqCst), 3, "{answer}");
    } else {
        assert_eq!(end, Some(crate::TurnEndReason::Completed));
        assert_eq!(
            crate::agentic::model_explanation(&answer),
            "Script finished."
        );
        assert_eq!(calls.load(Ordering::SeqCst), 4);
    }
    assert!(
        !events[0].ok && !events[2].ok,
        "both attempts must record failures"
    );
    (answer, end)
}

async fn complete_read_assignment(
    wire: &'static str,
    grace: usize,
    smart: bool,
    calls_allowed: Option<u32>,
) -> (anyhow::Result<String>, usize) {
    let _env = crate::agentic::anthropic_loop_tests::test_env(false);
    let server = MockServer::start().await;
    let calls = Arc::new(AtomicUsize::new(0));
    Mock::given(method("POST"))
        .respond_with(ToolsThenAnswer {
            wire,
            calls: calls.clone(),
            tools: (0..3)
                .map(|n| {
                    (
                        "read_file",
                        serde_json::json!({"path":format!("evidence-{n}.txt")}),
                    )
                })
                .collect(),
            answer: "All three files read.",
        })
        .mount(&server)
        .await;
    let workspace = tempfile::tempdir().unwrap();
    for n in 0..3 {
        std::fs::write(
            workspace.path().join(format!("evidence-{n}.txt")),
            format!("Fact {n}.\n"),
        )
        .unwrap();
    }
    let messages = vec![MemMessage::user(
        "Read the three evidence files and report their contents.",
    )];
    let caveats = crate::confined_exec::workspace_confined_caveats(workspace.path());
    let uri = server.uri();
    let harness = crate::agentic::smart_harness::SmartHarness::new(
        agent_harness::Session::new(crate::test_guard::unbudgeted_session_config()).unwrap(),
        Arc::new(|_| Box::pin(async { Ok(("\"answer\"".into(), None)) })),
        crate::agentic::smart_harness::AdjudicationSettings::default(),
    )
    .unwrap();
    let kind = match wire {
        "ollama" => BackendKind::Ollama,
        "anthropic" => BackendKind::Anthropic,
        _ => BackendKind::Openai,
    };
    let mut ctx = hard_budget_ctx(
        &uri,
        &messages,
        &caveats,
        "Read the three evidence files and report their contents.",
        kind,
    );
    ctx.api_key = Some("sk-test");
    ctx.workspace = workspace.path().to_str().unwrap();
    ctx.safe_context = None;
    ctx.max_tool_rounds = 1;
    ctx.workflow_grace_rounds = grace;
    ctx.action_nudges = false;
    ctx.smart_harness = smart.then_some(&harness);
    let allowance = calls_allowed.map(crate::agentic::run_allowance::RunAllowance::new);
    ctx.run_allowance = allowance.as_ref();
    let result = if wire == "responses" {
        openai_responses_complete(ctx, &mut NoMcp).await
    } else {
        chat_complete(ctx, &mut NoMcp).await
    };
    let requests = server.received_requests().await.unwrap();
    assert!(
        requests
            .iter()
            .all(|r| !String::from_utf8_lossy(&r.body).contains("<workflow_state>")),
        "cap renewal must not inject a new model-facing protocol"
    );
    (result.map(|result| result.0), calls.load(Ordering::SeqCst))
}

#[tokio::test]
#[serial_test::serial(anthropic_loop_env)]
async fn fresh_evidence_renews_rounds_without_nudges_on_every_provider() {
    for wire in ["ollama", "openai", "anthropic", "responses"] {
        for smart in [false, true] {
            let (answer, calls) = complete_read_assignment(wire, 1, smart, None).await;
            let answer = answer.unwrap_or_else(|error| panic!("{wire}: {error:#}"));
            assert_eq!(
                crate::agentic::model_explanation(&answer),
                "All three files read.",
                "{wire}, smart={smart}: {answer}"
            );
            assert_eq!(
                calls, 4,
                "{wire}, smart={smart}: three tools and their final answer"
            );
        }
    }
}

#[tokio::test]
#[serial_test::serial(anthropic_loop_env)]
async fn zero_grace_preserves_operator_hard_cap_on_every_provider() {
    for wire in ["ollama", "openai", "anthropic", "responses"] {
        let (answer, calls) = complete_read_assignment(wire, 0, false, None).await;
        let answer = answer.unwrap_or_else(|error| panic!("{wire}: {error:#}"));
        assert!(!answer.contains("All three files read."), "{wire}");
        assert_eq!(calls, 2, "{wire}: one tool and the cap summary");
    }
}

#[tokio::test]
#[serial_test::serial(anthropic_loop_env)]
async fn automatic_renewal_preserves_explicit_inference_call_budget() {
    for wire in ["ollama", "openai", "anthropic", "responses"] {
        let (result, calls) = complete_read_assignment(wire, 1, false, Some(2)).await;
        let error = result.expect_err("progress cannot enlarge an operator's call budget");
        assert!(
            format!("{error:#}").contains("run allowance is exhausted"),
            "{wire}: {error:#}"
        );
        assert_eq!(
            calls, 2,
            "{wire}: the refused third request must not reach the provider"
        );
    }
}

/// Capture the actual provider requests after enough distinct real reads to
/// trigger initiative reminders and cross more than one renewable boundary.
async fn read_only_nudge_requests(wire: &'static str, grace: usize) -> (usize, Vec<String>) {
    let server = MockServer::start().await;
    let calls = Arc::new(AtomicUsize::new(0));
    Mock::given(method("POST"))
        .respond_with(ToolsThenAnswer {
            wire,
            calls: calls.clone(),
            tools: (0..7)
                .map(|n| {
                    (
                        "read_file",
                        serde_json::json!({"path":format!("evidence-{n}.txt")}),
                    )
                })
                .collect(),
            answer: "All seven files read.",
        })
        .mount(&server)
        .await;
    let workspace = tempfile::tempdir().unwrap();
    for n in 0..7 {
        std::fs::write(
            workspace.path().join(format!("evidence-{n}.txt")),
            format!("Fact {n}.\n"),
        )
        .unwrap();
    }
    let task = "Read the evidence files and report their contents.";
    let messages = vec![MemMessage::user(task)];
    let caveats = crate::confined_exec::workspace_confined_caveats(workspace.path());
    let uri = server.uri();
    let kind = match wire {
        "ollama" => BackendKind::Ollama,
        "anthropic" => BackendKind::Anthropic,
        _ => BackendKind::Openai,
    };
    let mut ctx = hard_budget_ctx(&uri, &messages, &caveats, task, kind);
    ctx.api_key = Some("sk-test");
    ctx.workspace = workspace.path().to_str().unwrap();
    ctx.safe_context = None;
    ctx.max_tool_rounds = 4;
    ctx.workflow_grace_rounds = grace;
    ctx.action_nudges = true;
    let result = if wire == "responses" {
        openai_responses_complete(ctx, &mut NoMcp).await
    } else {
        chat_complete(ctx, &mut NoMcp).await
    }
    .unwrap_or_else(|error| panic!("{wire}, grace={grace}: {error:#}"));
    if grace > 0 {
        assert_eq!(
            crate::agentic::model_explanation(&result.0),
            "All seven files read.",
            "{wire}"
        );
    }
    let requests = server.received_requests().await.unwrap();
    (
        calls.load(Ordering::SeqCst),
        requests
            .iter()
            .map(|request| String::from_utf8_lossy(&request.body).into_owned())
            .collect(),
    )
}

#[tokio::test]
#[serial_test::serial(anthropic_loop_env)]
async fn renewable_read_only_nudges_do_not_invent_a_final_round_countdown() {
    let _settings = crate::test_guard::GlobalSettingsGuard::acquire();
    crate::initiative::set_initiative_config(Default::default());
    crate::initiative::set_cli_initiative(crate::initiative::Initiative::Measured);
    let _env = crate::agentic::anthropic_loop_tests::test_env(false);
    for wire in ["ollama", "openai", "anthropic", "responses"] {
        let (calls, requests) = read_only_nudge_requests(wire, 2).await;
        assert_eq!(calls, 8, "{wire}: seven reads and their final answer");
        let reminders: Vec<_> = requests
            .iter()
            .filter(|request| request.contains("read-only rounds so far"))
            .collect();
        assert_eq!(reminders.is_empty(), wire == "responses", "{wire}");
        assert!(
            reminders
                .iter()
                .all(|request| !request.contains("round(s) left")
                    && !request.contains("configured hard limit")),
            "{wire}: renewable reminders must not claim a final deadline: {reminders:#?}"
        );
    }
}

#[tokio::test]
#[serial_test::serial(anthropic_loop_env)]
async fn zero_grace_read_only_nudges_describe_only_rounds_after_the_current_round() {
    let _settings = crate::test_guard::GlobalSettingsGuard::acquire();
    crate::initiative::set_initiative_config(Default::default());
    crate::initiative::set_cli_initiative(crate::initiative::Initiative::Measured);
    let _env = crate::agentic::anthropic_loop_tests::test_env(false);
    for wire in ["ollama", "openai", "anthropic", "responses"] {
        let (calls, requests) = read_only_nudge_requests(wire, 0).await;
        assert_eq!(calls, 5, "{wire}: four tool rounds and the cap summary");
        let final_tool_request = &requests[3];
        if wire == "responses" {
            assert!(!final_tool_request.contains("read-only rounds so far"));
        } else {
            assert!(final_tool_request.contains(
                "After this round, at most 0 further tool rounds remain under the configured hard limit."
            ), "{wire}: the currently admitted round remains usable: {final_tool_request}");
        }
    }
}

/// Grounds the Lab failure in the real tool dispatcher: an invalid working
/// directory followed by a successful file observation is ordinary recovery,
/// not an instruction to manufacture a source edit. All provider requests must
/// retain both results without injecting a repair-lock or rediscovery prompt.
#[tokio::test]
#[serial_test::serial(anthropic_loop_env)]
async fn recovered_command_error_does_not_invent_a_repair_task_on_any_provider() {
    let _settings = crate::test_guard::GlobalSettingsGuard::acquire();
    crate::initiative::set_initiative_config(Default::default());
    crate::initiative::set_cli_initiative(crate::initiative::Initiative::Measured);
    let _env = crate::agentic::anthropic_loop_tests::test_env(false);
    let command = if cfg!(windows) {
        "cmd.exe /d /c cd"
    } else {
        "pwd"
    };
    for wire in ["ollama", "openai", "anthropic", "responses"] {
        let server = MockServer::start().await;
        let calls = Arc::new(AtomicUsize::new(0));
        let answer =
            "Summary of findings: the cwd error is resolved; the root evidence is available.";
        Mock::given(method("POST"))
            .respond_with(ToolsThenAnswer {
                wire,
                calls: calls.clone(),
                tools: vec![
                    (
                        "run_command",
                        serde_json::json!({"command":command, "cwd":"missing-subdirectory"}),
                    ),
                    ("read_file", serde_json::json!({"path":"evidence.txt"})),
                ],
                answer,
            })
            .mount(&server)
            .await;
        let workspace = tempfile::tempdir().unwrap();
        std::fs::write(
            workspace.path().join("evidence.txt"),
            "Root evidence is available.\n",
        )
        .unwrap();
        let task = "Inspect the workspace and report the findings.";
        let messages = vec![MemMessage::user(task)];
        // Windows: this is a recovery-transcript fixture, not an AppContainer
        // proof. Unrestricted axes model the ambient session; the missing
        // cwd is rejected before spawn. AppContainer evidence lives in the
        // dedicated Windows evidence lane.
        #[cfg(windows)]
        let caveats = newt_policy::caveats::Caveats::top();
        // Everywhere else: exercise the invalid cwd under the same confined
        // caveats (network excepted) this scenario runs under in practice,
        // so the non-Windows lane still covers "confined except network"
        // rather than losing that coverage to the Windows exception above.
        #[cfg(not(windows))]
        let caveats = {
            let mut caveats = crate::confined_exec::workspace_confined_caveats(workspace.path());
            caveats.net = newt_policy::caveats::Scope::All;
            caveats
        };
        let uri = server.uri();
        let kind = match wire {
            "ollama" => BackendKind::Ollama,
            "anthropic" => BackendKind::Anthropic,
            _ => BackendKind::Openai,
        };
        let mut events = Vec::new();
        let mut ctx = hard_budget_ctx(&uri, &messages, &caveats, task, kind);
        ctx.api_key = Some("sk-test");
        ctx.workspace = workspace.path().to_str().unwrap();
        ctx.safe_context = None;
        ctx.max_tool_rounds = crate::TuiConfig::default().max_tool_rounds;
        ctx.workflow_grace_rounds = crate::TuiConfig::default().workflow_grace_rounds;
        ctx.action_nudges = true;
        ctx.tool_events = Some(&mut events);
        let result = if wire == "responses" {
            openai_responses_complete(ctx, &mut NoMcp).await
        } else {
            chat_complete(ctx, &mut NoMcp).await
        };
        assert_eq!(
            crate::agentic::model_explanation(&(result.unwrap().0)),
            answer,
            "{wire}"
        );
        assert_eq!(events.len(), 2, "{wire}: {events:?}");
        assert!(!events[0].ok, "{wire}: the invalid cwd must really fail");
        assert!(
            events[1].ok,
            "{wire}: the subsequent observation must succeed"
        );
        let requests = server.received_requests().await.unwrap();
        let request_text: Vec<_> = requests
            .iter()
            .map(|r| String::from_utf8_lossy(&r.body))
            .collect();
        // #2773: dispatch reports a portable cwd precondition error before
        // attempting the command, rather than leaking OS-specific spawn text.
        assert!(
            request_text
                .last()
                .unwrap()
                .contains("does not exist; no command ran"),
            "{wire}: failure must come from the absent cwd: {}",
            request_text.last().unwrap()
        );
        assert!(
            request_text.iter().all(|r| !r.contains("<workflow_state>")
                && !r.contains("You are rediscovering an error")),
            "{wire}: ordinary tool recovery must not become a repair instruction"
        );
        assert!(
            request_text
                .last()
                .unwrap()
                .contains("Root evidence is available."),
            "{wire}: the observation remains available to the model"
        );
        assert_eq!(
            calls.load(Ordering::SeqCst),
            3,
            "{wire}: recovery does not need a forced extra turn"
        );
    }
}

/// Stage 2 applies at both finish seams on every wire, without another model
/// request. Replaying the operator report must not attribute corrections to it.
/// PR #2860: hold the shared env lane so concurrent SSE fixtures cannot flip
/// this JSON fixture into streaming mode and silently erase its answer.
#[tokio::test]
#[serial_test::serial(anthropic_loop_env)]
async fn report_stage2_four_wires_normal_cap_and_replay() {
    // The serial lane alone does not exclude process_env-only fixtures.
    let _settings = crate::test_guard::GlobalSettingsGuard::acquire();
    for wire in ["ollama", "openai", "responses", "anthropic"] {
        for capped in [false, true] {
            let _env = crate::agentic::anthropic_loop_tests::test_env_with_process_lock(false);
            let server = MockServer::start().await;
            let calls = Arc::new(AtomicUsize::new(0));
            Mock::given(method("POST"))
                .respond_with(ToolsThenAnswer {
                    wire,
                    calls: calls.clone(),
                    tools: if capped {
                        vec![("definitely_not_a_real_tool", serde_json::json!({}))]
                    } else {
                        vec![]
                    },
                    answer: "src/mod.rs is 999 lines.",
                })
                .mount(&server)
                .await;
            let dir = crate::agentic::observed_report::tests::fixture();
            let workspace = dir.path().to_str().unwrap();
            let messages = msgs();
            let caveats = Caveats::top();
            let spill = SessionSpillStore::new([9; 16]);
            let uri = server.uri();
            let kind = match wire {
                "ollama" => BackendKind::Ollama,
                "anthropic" => BackendKind::Anthropic,
                _ => BackendKind::Openai,
            };
            let mut context = hard_budget_ctx(&uri, &messages, &caveats, "report file size", kind);
            context.workspace = workspace;
            context.safe_context = None;
            context.model = "test-model";
            context.spill_store = Some(&spill);
            context.action_nudges = false;
            let (out, ..) = if wire == "responses" {
                openai_responses_complete(context, &mut NoMcp).await
            } else {
                chat_complete(context, &mut NoMcp).await
            }
            .unwrap();
            assert!(
                out.contains("[corrected by newt: src/mod.rs: 2 lines]"),
                "{wire}/{capped}: {out}"
            );
            assert!(!model_reply_for_history(&out).contains("999"));
            assert!(!model_reply_for_history(&out).contains("corrected by newt"));
            assert_eq!(
                calls.load(Ordering::SeqCst),
                if capped { 2 } else { 1 },
                "{wire}: extra repair request"
            );
            let replay = vec![
                MemMessage::system("test"),
                MemMessage::user("report file size"),
                MemMessage::assistant(out),
                MemMessage::user("continue"),
            ];
            let mut context = hard_budget_ctx(&uri, &replay, &caveats, "continue", kind);
            context.workspace = workspace;
            context.safe_context = None;
            context.model = "test-model";
            context.spill_store = Some(&spill);
            context.action_nudges = false;
            if wire == "responses" {
                openai_responses_complete(context, &mut NoMcp).await
            } else {
                chat_complete(context, &mut NoMcp).await
            }
            .unwrap();
            let requests = server.received_requests().await.unwrap();
            let body: serde_json::Value =
                serde_json::from_slice(&requests.last().unwrap().body).unwrap();
            for message in body[if wire == "responses" {
                "input"
            } else {
                "messages"
            }]
            .as_array()
            .unwrap()
            {
                if message["role"] == "assistant" {
                    let text = message.to_string();
                    assert!(
                        !text.contains("corrected by newt") && !text.contains("999"),
                        "{wire}: {text}"
                    );
                }
            }
        }
    }
}
