use super::*;

/// First round: empty content with token usage near the safe-context
/// ceiling → the loop must emit the overflow notice, trim, and retry.
/// Second round: a real answer.
struct OverflowThenRecover {
    probes: Arc<AtomicUsize>,
    /// Reported prompt size of the empty overflow round — set ≥85% of the
    /// safe-context window so the silent-overflow gate fires.
    overflow_prompt: u32,
}
impl Respond for OverflowThenRecover {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let overflow_prompt = self.overflow_prompt;
        if is_stream(req) {
            // Streams mirror the probe sequence: empty first, content after.
            if self.probes.load(Ordering::SeqCst) <= 1 {
                ndjson(&[serde_json::json!({
                    "message": {"content": ""}, "done": true,
                    "prompt_eval_count": overflow_prompt, "eval_count": 1
                })])
            } else {
                ndjson(&[
                    serde_json::json!({"message": {"content": "recovered "}, "done": false}),
                    serde_json::json!({
                        "message": {"content": "after trim"}, "done": true,
                        "prompt_eval_count": 12, "eval_count": 4
                    }),
                ])
            }
        } else {
            let n = self.probes.fetch_add(1, Ordering::SeqCst) + 1;
            if n == 1 {
                ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "message": {"content": ""},
                    "prompt_eval_count": overflow_prompt, "eval_count": 1,
                }))
            } else {
                ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "message": {"content": "recovered after trim"},
                    "prompt_eval_count": 12, "eval_count": 4,
                }))
            }
        }
    }
}

#[tokio::test]
async fn context_overflow_trims_and_retries_then_recovers() {
    let server = MockServer::start().await;
    // Derive the safe window from the live catalog: the exact active prompt and
    // expanded tool catalog must fit, so reserve ~311 tokens of headroom above
    // the catalog (a catalog-INDEPENDENT figure for the tiny messages/card) as
    // the window. The empty round's reported prompt is then pinned at 88% of
    // that window — comfortably ≥85% — so the silent-overflow gate keeps firing
    // as the catalog grows. (Reproduces the historical 4,096 window / ~3,600
    // report at today's catalog size.)
    // (Step 18.1: the check compares the largest single prompt against the
    // window — the old multi-round sum, 180 here, inflated past 85% after
    // two rounds on EVERY long turn, firing spurious overflow retries.)
    let safe_context = (builtin_catalog_tokens(PromptDisposition::Act)
        + prompt_read::response_repository_policy_tokens()
        + 311
        + crate::agentic::compression_loop_tests::observed_note_tokens(NO_CHECKS_WORKSPACE))
        as u32;
    let overflow_prompt = safe_context * 88 / 100; // ≥85% of the window
    let probes = Arc::new(AtomicUsize::new(0));
    Mock::given(method("POST"))
        .and(path("/api/chat"))
        .respond_with(OverflowThenRecover {
            probes: probes.clone(),
            overflow_prompt,
        })
        .mount(&server)
        .await;

    let messages = msgs();
    let caveats = Caveats::top();
    let uri = server.uri();
    let mut c = ctx(&uri, &messages, &caveats);
    c.safe_context = Some(safe_context);
    let (reply, streamed, usage, _) = chat_complete(c, &mut NoMcp)
        .await
        .expect("chat_complete should succeed");

    assert_eq!(
        probes.load(Ordering::SeqCst),
        2,
        "overflow must trigger exactly one trim-and-retry probe"
    );
    assert_eq!(
        crate::agentic::model_explanation(&reply),
        "recovered after trim"
    );
    assert!(!streamed, "the host renders the accepted answer (#2372)");
    assert_eq!(
        usage
            .expect("accumulated usage survives the retry")
            .input_tokens,
        overflow_prompt,
        "largest single prompt across the overflowed + recovered rounds"
    );
}

/// Tool calls every round with a tiny trim threshold: the mid-loop
/// compression must fire — observable as the compaction marker (NOT the
/// old amputation placeholder) reaching the model. With no summarizer
/// injected, this is the static-fallback path (Step 18.4).
struct TrimObservingResponder {
    marker_seen: Arc<AtomicBool>,
    old_placeholder_seen: Arc<AtomicBool>,
}
impl Respond for TrimObservingResponder {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let body = body_json(req);
        let contains = |needle: &str| {
            body["messages"]
                .as_array()
                .map(|m| {
                    m.iter().any(|msg| {
                        msg["content"]
                            .as_str()
                            .map(|c| c.contains(needle))
                            .unwrap_or(false)
                    })
                })
                .unwrap_or(false)
        };
        if contains(SUMMARY_PREFIX) && contains("Summary generation was unavailable.") {
            self.marker_seen.store(true, Ordering::SeqCst);
        }
        if body.get("tools").is_some() && contains("earlier tool-call messages omitted") {
            self.old_placeholder_seen.store(true, Ordering::SeqCst);
        }
        if body.get("tools").is_some() {
            ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "message": {"content": "", "tool_calls": [{
                    "function": {"name": "definitely_not_a_real_tool", "arguments": {}}
                }]}
            }))
        } else {
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({"message": {"content": "final after trim"}}))
        }
    }
}

#[tokio::test]
async fn mid_loop_compression_fires_when_message_list_grows() {
    let _settings = default_loop_settings();
    let server = MockServer::start().await;
    let marker_seen = Arc::new(AtomicBool::new(false));
    let old_placeholder_seen = Arc::new(AtomicBool::new(false));
    Mock::given(method("POST"))
        .and(path("/api/chat"))
        .respond_with(TrimObservingResponder {
            marker_seen: marker_seen.clone(),
            old_placeholder_seen: old_placeholder_seen.clone(),
        })
        .mount(&server)
        .await;

    let messages = msgs();
    let caveats = Caveats::top();
    let uri = server.uri();
    let mut c = ctx(&uri, &messages, &caveats);
    c.max_tool_rounds = 3;
    c.mid_loop_trim_threshold = 4;
    let (reply, _, _, _) = chat_complete(c, &mut NoMcp)
        .await
        .expect("chat_complete should succeed");

    assert!(
        marker_seen.load(Ordering::SeqCst),
        "the static compaction marker must have reached the model mid-loop"
    );
    assert!(
        !old_placeholder_seen.load(Ordering::SeqCst),
        "the pre-18.4 amputation placeholder must never be emitted"
    );
    assert_eq!(
        crate::agentic::model_explanation(&reply),
        "final after trim"
    );
}

/// OpenAI-path transcript regression for the 2026-07-16 amnesia failure:
/// after turn A completed, turn B grew large enough to compact mid-loop. The
/// continuation must point at the authoritative protected prompt B, never
/// rediscover the first user message (A) from retained conversation history.
struct OpenAiTaskAnchoringResponder {
    directive_seen: Arc<AtomicBool>,
    current_task_in_directive: Arc<AtomicBool>,
    historical_task_in_directive: Arc<AtomicBool>,
}

impl Respond for OpenAiTaskAnchoringResponder {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let body = body_json(req);
        let messages = body["messages"].as_array();
        let has_summary = messages.is_some_and(|messages| {
            messages.iter().any(|message| {
                message["content"]
                    .as_str()
                    .is_some_and(|content| content.contains(SUMMARY_PREFIX))
            })
        });

        if has_summary {
            let directive = messages.and_then(|messages| {
                messages.iter().find_map(|message| {
                    message["content"]
                        .as_str()
                        .filter(|content| content.starts_with(compress::CONTINUATION_PREFIX))
                })
            });
            if let Some(directive) = directive {
                self.directive_seen.store(true, Ordering::SeqCst);
                if directive.contains("prompt_read") {
                    self.current_task_in_directive.store(true, Ordering::SeqCst);
                }
                if directive.contains(HISTORICAL_TASK) {
                    self.historical_task_in_directive
                        .store(true, Ordering::SeqCst);
                }
            }
            return ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "choices": [{"message": {"content": "continued the current task"}}]
            }));
        }

        ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "choices": [{"message": {
                "content": null,
                "tool_calls": [{
                    "id": "call_1",
                    "type": "function",
                    "function": {
                        "name": "definitely_not_a_real_tool",
                        "arguments": "{}"
                    }
                }]
            }}]
        }))
    }
}

const HISTORICAL_TASK: &str = "OLD TASK: probe every ambient MCP server and report its health";
const CURRENT_TASK: &str =
    "CURRENT TASK: modify the newt-agent source code and implement MCP management";

#[tokio::test]
async fn openai_mid_loop_compaction_anchors_the_current_turn_not_historical_prompt() {
    let _settings = default_loop_settings();
    let server = MockServer::start().await;
    let directive_seen = Arc::new(AtomicBool::new(false));
    let current_task_in_directive = Arc::new(AtomicBool::new(false));
    let historical_task_in_directive = Arc::new(AtomicBool::new(false));
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(OpenAiTaskAnchoringResponder {
            directive_seen: directive_seen.clone(),
            current_task_in_directive: current_task_in_directive.clone(),
            historical_task_in_directive: historical_task_in_directive.clone(),
        })
        .mount(&server)
        .await;

    let messages = vec![
        MemMessage::system("you are a test"),
        MemMessage::user(HISTORICAL_TASK),
        MemMessage::assistant("Ten ambient MCP servers are reachable."),
        MemMessage::user(CURRENT_TASK),
    ];
    let caveats = Caveats::top();
    let uri = server.uri();
    let mut c = ctx(&uri, &messages, &caveats);
    c.kind = BackendKind::Openai;
    c.task = CURRENT_TASK;
    c.max_tool_rounds = 3;
    // The protected active-prompt pair and four historical messages fit on
    // round 0; the first tool exchange grows the list past seven, forcing the
    // regression's MID-TURN compaction.
    c.mid_loop_trim_threshold = 7;

    let (reply, _, _, _) = chat_complete(c, &mut NoMcp)
        .await
        .expect("openai loop should continue after compaction");

    assert_eq!(
        crate::agentic::model_explanation(&reply),
        "continued the current task"
    );
    assert!(
        directive_seen.load(Ordering::SeqCst),
        "the post-compaction directive must reach the wire"
    );
    assert!(
        current_task_in_directive.load(Ordering::SeqCst),
        "the wire continuation must point back to the protected current prompt"
    );
    assert!(
        !historical_task_in_directive.load(Ordering::SeqCst),
        "the wire continuation must not relabel historical task A as current"
    );
}

#[test]
fn post_compaction_continuation_reanchors_on_ground_truth() {
    // Regression #1163 (2026-07-14 Opus session): after a mid-turn
    // compaction the model saw an empty `git diff`, concluded "the
    // worktree is clean, start fresh", DISOWNED its own branch+commit and
    // repeated finished work. The continuation directive must order a
    // ground-truth re-anchor and state the clean-tree≠no-work rule.
    let d = post_compaction_continuation(
        None,
        None,
        prompt_read::PromptReadContext::new(None, "", None),
        &Default::default(),
    );
    assert!(d.contains("re-anchor on ground truth"), "{d}");
    assert!(d.contains("current branch"), "{d}");
    assert!(
        d.contains("clean working tree does NOT mean no work happened"),
        "{d}"
    );
    assert!(d.contains("artifact_read {\"address\":\"root\"}"), "{d}");
    assert!(d.contains("do not repeat work"), "{d}");
}

#[test]
fn post_compaction_continuation_preserves_work_but_defers_to_operator_corrections() {
    // Preserve the full plan and its progress while allowing the operator to
    // correct it; continuity must not turn an old checklist into authority.
    use crate::agentic::scheduled::{SessionStepLedger, StepLedger};
    let ledger = SessionStepLedger::default();
    ledger.set_plan(&[
        "verify state".to_string(),
        "wire the lazy-emission guard".to_string(),
        "wire nudger profiles".to_string(),
    ]);
    ledger.advance(); // step 1 done, step 2 active
    let d = post_compaction_continuation(
        None,
        Some(&ledger),
        prompt_read::PromptReadContext::new(None, "", None),
        &Default::default(),
    );
    // The full plan is present — including the not-yet-reached step.
    assert!(
        d.contains("wire the lazy-emission guard"),
        "active step: {d}"
    );
    assert!(
        d.contains("wire nudger profiles"),
        "future step present: {d}"
    );
    assert!(d.contains("verify state"), "done step present: {d}");
    assert!(d.contains("latest operator instruction"), "{d}");
    assert!(d.contains("update_plan"), "{d}");
    assert!(!d.contains("NEVER to replace"), "{d}");
    assert!(!d.contains("do not re-plan"), "{d}");
    // No plan → no plan clause (and no panic).
    let empty = post_compaction_continuation(
        None,
        None,
        prompt_read::PromptReadContext::new(None, "", None),
        &Default::default(),
    );
    assert!(!empty.contains("saved plan is below"), "{empty}");
}

#[test]
fn post_compaction_continuation_points_to_the_immutable_prompt_without_quoting_it() {
    // Regression #1163 (second repro, corporate-box Opus 2026-07-14):
    // compaction summarized the middle and the model re-derived a WRONG
    // task ("deliver a report") from the summary, dropping the operator's
    // actual instruction and confabulating. The exact instruction now lives
    // in a protected user-priority pair, so this directive points to its
    // immutable receipt rather than injecting a truncated user-role quote.
    let task = "make a plan, make a branch, write me a commit for each suggestion";
    let turn = crate::TurnPromptContext::ephemeral_operator("conv", task, task);
    let d = post_compaction_continuation(
        None,
        None,
        prompt_read::PromptReadContext::new(Some(&turn), task, None),
        &Default::default(),
    );
    assert!(d.contains(&turn.active().id().to_string()), "{d}");
    assert!(d.contains(turn.active().model_digest()), "{d}");
    assert!(d.contains("prompt_read"), "{d}");
    assert!(!d.contains(task), "must not duplicate operator text: {d}");
    assert!(d.contains("silently narrow the task"), "{d}");
}

/// #3834. A long planner consultation could summarize the stop away, leaving
/// only the original request to implement the change. Restore the exact
/// harness message once, even with action nudges off. Keep tool pairs intact.
#[test]
fn compaction_keeps_the_current_stopped_step_without_resuming_work() {
    use serde_json::json;
    let task = "Fix the parser";
    let stopped = shepherd::return_turn(
        &shepherd::plan_from_steps(None, &[]),
        &PlanRun {
            failed: Some("operator interrupted the check".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let store = prompt_read::SessionPromptStore::default();
    let parent = store
        .begin_prompt(
            "parser",
            crate::NewPrompt::operator(task.as_bytes().to_vec(), task.as_bytes().to_vec()),
        )
        .unwrap();
    let turn = store
        .begin_prompt(
            "parser",
            crate::NewPrompt::harness_retry(
                stopped.as_bytes().to_vec(),
                stopped.as_bytes().to_vec(),
                parent.active().id(),
            ),
        )
        .unwrap();
    let summary = json!({"role":"user","content":format!("{SUMMARY_PREFIX}\n{task}")});
    let mut history = vec![
        json!({"role":"system","content":"read only"}),
        json!({"role":"user","content":task}),
        summary,
        json!({"role":"assistant","tool_calls":[{"id":"read","type":"function","function":{"name":"read_file","arguments":"{}"}}]}),
        json!({"role":"tool","tool_call_id":"read","content":"parser"}),
    ];
    let run = |messages: &mut Vec<serde_json::Value>,
               context: &crate::TurnPromptContext,
               action,
               nudges| {
        let mut spent = 1;
        apply_post_compaction_continuation(
            None,
            messages,
            &mut spent,
            action,
            None,
            prompt_read::PromptReadContext::new(Some(context), task, None),
            &Default::default(),
            nudges,
            |_| true,
        );
        assert_eq!(spent, 1);
    };
    let initial = history.clone();
    let quoted =
        crate::TurnPromptContext::ephemeral_operator("parser", stopped.as_str(), stopped.as_str());
    run(&mut history, &quoted, CompressAction::Summarized, false);
    run(&mut history, &turn, CompressAction::Pruned, false);
    assert_eq!(history, initial);
    let mut expected = initial.clone();
    expected.insert(3, json!({"role":"user","content":stopped}));
    for action in [CompressAction::Summarized, CompressAction::StaticFallback] {
        let mut compacted = initial.clone();
        for enabled in [false, true] {
            run(&mut compacted, &turn, action, enabled);
            assert_eq!(compacted, expected);
        }
    }
}

#[test]
fn post_compaction_uses_the_current_turn_task_not_the_first_conversation_prompt() {
    // Regression (2026-07-16 Opus transcript): turn A asked Newt to probe
    // ambient MCP servers. Turn B asked it to implement MCP management.
    // After a mid-turn compaction the harness rediscovered turn A with
    // `find()` and injected it as "the instruction for this turn", causing
    // the model to abandon the repository work and repeat the old probes.
    let old_task = "can you access any of the ambient MCP servers?";
    let current_task = "modify the newt-agent source code and implement MCP management";
    let turn = crate::TurnPromptContext::ephemeral_operator("conv", current_task, current_task);
    let prompt_context = prompt_read::PromptReadContext::new(Some(&turn), current_task, None);
    let mut messages = vec![
        serde_json::json!({"role": "system", "content": "you are newt"}),
        serde_json::json!({"role": "user", "content": old_task}),
        serde_json::json!({"role": "assistant", "content": "Ten servers are reachable."}),
        serde_json::json!({"role": "user", "content": current_task}),
        serde_json::json!({"role": "assistant", "content": "I will inspect the repository."}),
    ];
    let mut nudges = 1usize;

    apply_post_compaction_continuation(
        None,
        &mut messages,
        &mut nudges,
        CompressAction::Summarized,
        None,
        prompt_context,
        &Default::default(),
        true,
        |_| true,
    );

    let directive = messages
        .last()
        .and_then(|message| message["content"].as_str())
        .expect("post-compaction continuation");
    assert!(
        directive.contains(&turn.active().id().to_string()),
        "{directive}"
    );
    assert!(
        directive.contains(turn.active().model_digest()),
        "{directive}"
    );
    assert!(!directive.contains(current_task), "{directive}");
    assert!(
        !directive.contains(old_task),
        "the first conversation prompt must not be relabeled as current: {directive}"
    );
}

#[test]
fn post_compaction_refunds_rescue_budget_and_appends_one_directive() {
    let directive_count = |messages: &[serde_json::Value]| {
        messages
            .iter()
            .filter(|m| {
                m["content"]
                    .as_str()
                    .is_some_and(|c| c.starts_with(compress::CONTINUATION_PREFIX))
            })
            .count()
    };
    let mut messages = vec![
        serde_json::json!({"role": "system", "content": "you are a test"}),
        serde_json::json!({"role": "user", "content": "do the thing"}),
        serde_json::json!({
            "role": "user",
            "content": format!("{} stale directive", compress::CONTINUATION_PREFIX)
        }),
    ];
    let mut nudges = 1usize;
    let prompt_context = prompt_read::PromptReadContext::new(None, "do the thing", None);

    // Prune-only passes keep the corrective text: no refund, no anchor.
    apply_post_compaction_continuation(
        None,
        &mut messages,
        &mut nudges,
        CompressAction::Pruned,
        None,
        prompt_context,
        &Default::default(),
        true,
        |_| true,
    );
    assert_eq!(nudges, 1, "prune must not refund the rescue budget");
    assert_eq!(messages.len(), 3, "prune must not touch the directive");

    // Round 0 (a FRESH turn whose between-turn growth fired the pre-send
    // compaction): no directive — "You are mid-task … do not summarize"
    // would countermand the operator's brand-new ask sitting above it.
    apply_post_compaction_continuation(
        None,
        &mut messages,
        &mut nudges,
        CompressAction::Summarized,
        None,
        prompt_context,
        &Default::default(),
        false,
        |_| true,
    );
    assert_eq!(nudges, 1, "round 0 must not touch the rescue budget");
    assert_eq!(messages.len(), 3, "round 0 must not inject the directive");

    // A MID-TURN summarization refunds the budget, drops the stale
    // directive, and appends exactly one fresh act-now anchor as the last
    // user message.
    apply_post_compaction_continuation(
        None,
        &mut messages,
        &mut nudges,
        CompressAction::Summarized,
        None,
        prompt_context,
        &Default::default(),
        true,
        |_| true,
    );
    assert_eq!(nudges, 0, "summarization refunds the rescue budget");
    assert_eq!(directive_count(&messages), 1, "at most one directive alive");
    let last = messages.last().unwrap();
    assert_eq!(last["role"], "user");
    let content = last["content"].as_str().unwrap();
    assert!(
        content.starts_with(compress::CONTINUATION_PREFIX),
        "{content}"
    );
    assert!(content.contains("tool call"), "{content}");
    assert!(!content.contains("stale directive"), "{content}");
}

#[test]
fn post_compaction_optional_hint_obeys_each_provider_budget() {
    let original = vec![
        serde_json::json!({"role": "system", "content": "exact system policy"}),
        serde_json::json!({"role": "user", "content": "exact operator request\nkeep these bytes"}),
        serde_json::json!({"role": "assistant", "content": null, "tool_calls": [{
            "id": "read-1", "type": "function", "function": {
                "name": "read_file", "arguments": "{\"path\":\"state.txt\"}"
            }
        }]}),
        serde_json::json!({"role": "tool", "tool_call_id": "read-1", "content": "exact result\r\nπ\n"}),
    ];
    let tools = serde_json::json!([{"type": "function", "function": {
        "name": "read_file", "parameters": {"type": "object"}
    }}]);
    let est = crate::tokens::TokenEstimation::default();
    let calibration = 1.25;
    for provider in ["ollama", "openai", "anthropic"] {
        let wire = |messages: &[serde_json::Value]| match provider {
            "ollama" => messages.to_vec(),
            "openai" => openai_chat_wire_messages(messages).unwrap(),
            "anthropic" => anthropic_wire::anthropic_wire_messages(messages).unwrap().1,
            _ => unreachable!(),
        };
        let cost = |messages: &[serde_json::Value]| {
            calibrate_up(
                estimate_request_tokens(&wire(messages), Some(&tools), est),
                calibration,
            )
        };
        let base_cost = cost(&original);
        let prompt = prompt_read::PromptReadContext::new(None, "exact operator request", None);
        let mut with_hint = original.clone();
        let mut nudges = 1;
        apply_post_compaction_continuation(
            None,
            &mut with_hint,
            &mut nudges,
            CompressAction::StaticFallback,
            None,
            prompt,
            &Default::default(),
            true,
            |_| true,
        );
        let hint_cost = cost(&with_hint);
        assert!(hint_cost > base_cost);

        for (budget, hint_expected) in [
            (Some(base_cost), false),
            (Some(hint_cost), true),
            (None, true),
            (Some(base_cost - 1), false),
        ] {
            let admits = |messages: &[serde_json::Value]| {
                preflight_full_message_request(
                    &wire(messages),
                    Some(&tools),
                    budget,
                    calibration,
                    est,
                    "fixture",
                )
                .is_ok()
            };
            let mut messages = original.clone();
            let mut nudges = 1;
            apply_post_compaction_continuation(
                None,
                &mut messages,
                &mut nudges,
                CompressAction::StaticFallback,
                None,
                prompt,
                &Default::default(),
                true,
                admits,
            );
            assert_eq!(nudges, 0, "compaction still refunds narration rescue");
            assert_eq!(
                messages,
                if hint_expected { &with_hint } else { &original }.clone(),
                "{provider}, budget {budget:?}: only an admitted optional hint may change the transcript"
            );
            assert_eq!(
                admits(&messages),
                budget != Some(base_cost - 1),
                "{provider}: an irreducible request must still fail final preflight"
            );
        }
    }
}

/// #2932 round 3: the continuation keeps pointing at the protected prompt but
/// recommends `prompt_read` / `artifact_read` only when the operator left
/// them visible.
#[test]
fn post_compaction_continuation_omits_recovery_recipes_for_operator_hidden_tools() {
    let task = "make a plan, make a branch, write me a commit for each suggestion";
    let turn = crate::TurnPromptContext::ephemeral_operator("conv", task, task);
    let four_tools = crate::agentic::tools::ExposureSettings {
        allow_list: Some(
            ["read_file", "run_command", "edit_file", "write_file"]
                .map(String::from)
                .to_vec(),
        ),
        ..Default::default()
    };
    for prompt in [
        prompt_read::PromptReadContext::new(Some(&turn), task, None),
        prompt_read::PromptReadContext::new(None, "", None),
    ] {
        let d = post_compaction_continuation(None, None, prompt, &four_tools);
        assert!(d.contains("[NEWT ACTIVE PROMPT v1]"), "{d}");
        assert!(!d.contains("prompt_read"), "{d}");
        assert!(!d.contains("artifact_read"), "{d}");
    }
    let d = post_compaction_continuation(
        None,
        None,
        prompt_read::PromptReadContext::new(Some(&turn), task, None),
        &four_tools,
    );
    assert!(d.contains(&turn.active().id().to_string()), "{d}");
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 15:49 EST | Date: 2026-12-28
