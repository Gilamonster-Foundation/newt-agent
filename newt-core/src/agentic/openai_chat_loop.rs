// ── OpenAI Chat Completions wire path (`POST /v1/chat/completions`) ─────────
//
// Extracted verbatim from `mod.rs` (PR #3996 pattern): the whole OpenAI
// Chat Completions wire path — request shaping, dispatch, attempt accounting,
// and cw-400 recovery. No logic changes.

use super::*;
// #4000: imported the same way `capped_accepted_prompt_tokens` is imported
// in `mod.rs` (the loop was extracted from it; PR #3996 pattern).
use crate::agentic::send_budget::probe_toward;

/// Project the internal protected-head representation onto chat templates that
/// accept exactly one system message at index zero.
///
/// Prompt provenance deliberately keeps the base prompt and active-prompt card
/// as separate leading system messages internally. Coalesce only that leading
/// run for the OpenAI Chat Completions wire; a genuinely late system message is
/// malformed and must not be silently promoted across conversation history.
pub(crate) fn openai_chat_wire_messages(
    messages: &[serde_json::Value],
) -> anyhow::Result<Vec<serde_json::Value>> {
    agent_harness::render::openai_chat_wire_messages(messages).map_err(|error| match error {
        // Preserve the public wire diagnostic when adapting the shared renderer.
        agent_harness::Error::Proposal(message) => anyhow::anyhow!(message),
        error => error.into(),
    })
}

pub(crate) fn prepare_openai_assistant_replay(
    message: &serde_json::Value,
    clean_content: &str,
    replay_scope: crate::model_card::ReasoningReplayScope,
    current_user_turn: bool,
) -> serde_json::Value {
    let mut assistant = message.clone();
    if assistant["role"].as_str().is_none() {
        assistant["role"] = serde_json::Value::String("assistant".into());
    }

    let keep_reasoning = replay_scope == crate::model_card::ReasoningReplayScope::FullHistory
        || (replay_scope == crate::model_card::ReasoningReplayScope::CurrentUserTurn
            && current_user_turn);
    if !keep_reasoning {
        assistant["content"] = serde_json::Value::String(clean_content.to_string());
        if let Some(object) = assistant.as_object_mut() {
            object.remove("reasoning_content");
        }
    }
    sanitize_replayed_tool_call_arguments(&mut assistant);
    assistant
}

/// #2558/F39: every replayed assistant turn routes through
/// [`prepare_openai_assistant_replay`] before entering `messages` — the one
/// place to make an unparseable `arguments` string harmless everywhere
/// (chat and the token-count preflight, which resend `messages` verbatim). A call whose `arguments` string
/// fails to parse as JSON is replayed as `"{}"`: the model already sees a
/// rejection naming the parse error (`validate_tool_call_batch` /
/// `ContentInvalid`), and never sees this call dispatched, so a small valid
/// stand-in cannot be mistaken for real input reaching a tool.
fn sanitize_replayed_tool_call_arguments(assistant: &mut serde_json::Value) {
    let Some(calls) = assistant["tool_calls"].as_array_mut() else {
        return;
    };
    for call in calls {
        let Some(args) = call["function"]["arguments"].as_str() else {
            continue;
        };
        let trimmed = args.trim();
        if trimmed.is_empty() || serde_json::from_str::<serde_json::Value>(trimmed).is_ok() {
            continue;
        }
        call["function"]["arguments"] = serde_json::Value::String("{}".to_string());
    }
}

/// Count only when the backend permits probes and admission has a bound.
/// Every caller invokes this anew immediately before its generation attempt.
async fn count_openai_request(
    client: Option<&reqwest::Client>,
    chat_url: &str,
    api_key: Option<&str>,
    body: &serde_json::Value,
    budget: Option<usize>,
) -> anyhow::Result<Option<crate::backend_probe::TokenCount>> {
    let (Some(client), Some(_)) = (client, budget) else {
        return Ok(None);
    };
    let endpoint = chat_url
        .strip_suffix("/v1/chat/completions")
        .ok_or_else(|| anyhow::anyhow!("invalid Chat Completions endpoint for token admission"))?;
    let model = body["model"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("token admission requires the assembled request model"))?;
    crate::backend_probe::count_chat_tokens(client, endpoint, model, api_key, body).await
}

fn enforce_counted_budget(
    count: Option<&crate::backend_probe::TokenCount>,
    budget: Option<usize>,
    estimated_tokens: usize,
) -> anyhow::Result<()> {
    if let (Some(count), Some(budget)) = (count, budget) {
        if count.tokens > budget {
            let error = observability::DispatchError::context_exceeded(format!(
                "pre-dispatch: Context size has been exceeded: measured {} input tokens \
                 exceed the {budget}-token input budget",
                count.tokens,
            ));
            return Err(
                anyhow::Error::new(error).context(context_recovery::PromptMeasurement {
                    tokens: count.tokens,
                    estimated_tokens,
                }),
            );
        }
    }
    Ok(())
}

/// Final tools-disabled completion for the OpenAI (`/v1/chat/completions`) path.
///
/// `messages` is the already-trimmed list (caller uses `trim_for_summary`).
/// `accumulated` carries usage from the preceding tool-call rounds.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn final_summary_openai(
    clients: (Option<&reqwest::Client>, &reqwest::Client),
    chat_url: &str,
    model: &str,
    api_key: Option<&str>,
    mut messages: Vec<serde_json::Value>,
    generation_policy: generation_policy::GenerationPolicy,
    context_window: Option<u32>,
    cap: &CapExit,
    attempts: Option<attempt_capture::AttemptScope<'_>>,
    sink: Option<&request_report::ReportSink>,
) -> anyhow::Result<(FinalReply, bool, Option<crate::TokenUsage>)> {
    let (count_client, stream_client) = clients;
    cap.push_nudge(&mut messages);
    let messages = openai_chat_wire_messages(&messages)?;
    if !cap.fits(&messages, model) {
        return Ok(cap.fallback());
    }
    // #2937: capture summary send (no tools field).
    if let Some(s) = sink {
        let sys_texts: Vec<&str> = messages
            .iter()
            .filter(|m| m["role"] == "system")
            .filter_map(|m| m["content"].as_str())
            .collect();
        s.observe_request(&sys_texts, None)?;
    }
    // Omit `tools` / `tool_choice` => the model cannot emit tool calls.
    let mut body = serde_json::json!({
        "model": model,
        "messages": &messages,
        "stream": true,
        "stream_options": {"include_usage": true},
    });
    generation_policy.apply_to_chat_completions_body(&mut body);
    generation_bounds::apply_chat(
        &mut body,
        chat_url,
        generation_policy.output_allowance,
        context_window,
        cap.request_budget.unwrap_or_else(|| {
            calibrate_up(estimate_tokens(&messages, cap.estimation), cap.calibration)
        }),
    )?;
    cap.finish_with_decoder(
        chat_url,
        attempts,
        || async {
            let count =
                count_openai_request(count_client, chat_url, api_key, &body, cap.request_budget)
                    .await?;
            let estimated_tokens = estimate_tokens(&messages, cap.estimation);
            if let Some(count) = &count {
                cap.record_measurement(context_recovery::PromptMeasurement {
                    tokens: count.tokens,
                    estimated_tokens,
                })?;
            }
            enforce_counted_budget(count.as_ref(), cap.request_budget, estimated_tokens)?;
            let mut req = stream_client.post(chat_url).json(&body);
            if let Some(key) = api_key {
                req = req.bearer_auth(key);
            }
            Ok(req)
        },
        "inference endpoint",
        estimate_tokens(&messages, cap.estimation),
        smart_harness::decode_openai_response,
        |json| {
            // #385: strip inline <think>…</think> reasoning from the content.
            let (content, _reasoning) = crate::reasoning::split_reasoning(
                json["choices"][0]["message"]["content"]
                    .as_str()
                    .unwrap_or(""),
            );
            (content, openai_usage(&json["usage"]))
        },
    )
    .await
}

/// OpenAI-compatible variant of [`chat_complete`]: the same agentic tool-call
/// loop, but over `POST {endpoint}/v1/chat/completions` with bearer auth and
/// the OpenAI `tool_calls` / `tool_call_id` / `usage` shapes.
///
/// Primary requests stream on the transport and are validated before tools
/// execute. An accepted final answer is returned as generated; the host
/// renders it (#2372).
pub async fn openai_chat_complete(
    ctx: ChatCtx<'_>,
    mcp: &mut dyn McpTools,
) -> anyhow::Result<(String, bool, Option<crate::TokenUsage>, u32)> {
    openai_chat_complete_with_prompt(ctx, None, None, mcp).await
}

/// Provenance-aware OpenAI Chat Completions loop. See
/// [`chat_complete_with_prompt`] for the compatibility contract.
pub async fn openai_chat_complete_with_prompt(
    ctx: ChatCtx<'_>,
    turn_prompt_context: Option<&crate::TurnPromptContext>,
    prompt_source: Option<&dyn PromptSource>,
    mcp: &mut dyn McpTools,
) -> anyhow::Result<(String, bool, Option<crate::TokenUsage>, u32)> {
    openai_chat_complete_with_prompt_and_artifacts(
        ctx,
        turn_prompt_context,
        prompt_source,
        None,
        None,
        mcp,
        None,
    )
    .await
}

pub(crate) async fn openai_chat_complete_with_prompt_and_artifacts(
    ctx: ChatCtx<'_>,
    turn_prompt_context: Option<&crate::TurnPromptContext>,
    prompt_source: Option<&dyn PromptSource>,
    artifact_source: Option<&dyn artifact_read::ArtifactSource>,
    artifact_sink: Option<&dyn artifact_read::PromptArtifactSink>,
    mcp: &mut dyn McpTools,
    mut handoff: Option<&mut FailedRound>,
) -> anyhow::Result<(String, bool, Option<crate::TokenUsage>, u32)> {
    let ChatCtx {
        shell_dialect,
        command_budget,
        verify_outcomes,
        smart_harness,
        url,
        model,
        kind: _,
        api_key,
        messages: mem_messages,
        task,
        workspace,
        default_command_cwd,
        worktree_session,
        color,
        // #2372: the host renders the accepted reply, markdown included.
        markdown: _,
        tool_offload,
        spill_store,
        disclosure,
        compaction_store,
        scratchpad,
        scratchpad_store,
        code_search,
        where_is,
        nav,
        exposure,
        experience_store,
        step_ledger,
        caveats,
        persona_tools,
        // Chat Completions does not use the Responses-only `reasoning_effort`
        // field. Explicit endpoint capability data may instead project cognition
        // into a local generation policy.
        cognition,
        output_allowance,
        overflow_retry: _,
        attempt_ledger,
        chat_completions_capability,
        responses_capability: _,
        openai_api: _,
        reasoning_replay_scope,
        max_tool_rounds,
        no_progress,
        workflow_grace_rounds,
        narration_nudge_cap,
        action_nudges,
        prompt_disposition,
        prompt_intake,
        tool_output_lines,
        debug,
        trace,
        num_ctx,
        connect_timeout_secs,
        inference_timeout_secs,
        mid_loop_trim_threshold,
        compaction_trigger_policy,
        mid_loop_trim_tokens,
        max_ok_input,
        reader_source,
        build_check_cmd,
        safe_context,
        output_ceiling: _,
        recover_cw_400,
        mut note_sink,
        mut note_nudge,
        recall_source,
        memory_source,
        summarizer,
        compress_state,
        mut tool_events,
        mut phantom_reaches,
        mut end_reason,
        mut round_cap_hit,
        mut solve_obs,
        mut permission_gate,
        mut on_round_usage,
        estimate_ratio,
        estimation,
        summary_input_cap_floor_chars,
        rewrites_history,
        input_ceiling_pct,
        low_budget_pct,
        exec_floor,
        write_ledger,
        attribution,
        cancel,
        run_allowance,
        live_output,
        git_tool,
        devops_pane,
        herdr_panes,
        herding,
        operating_mode_control,
        plan_mode_control,
        plan_draft_sink,
        steering,
        report_sink,
        completed_spill_renderer,
        // #2372: the primary content is filtered with the stream filter's
        // policy — a lone `</think>` is answer text unless the backend
        // declares the #528 leading shape.
        emits_leading_reasoning,
    } = ctx;
    // Any completed viewport this turn paints must not outlive the turn's
    // bookkeeping: on EVERY exit (return, `?`, cancel, panic) the guard
    // discards it — without terminal writes — so a stale rewind can never
    // replay over a later turn's prompt.
    let _completed_spill_guard = CompletedSpillDismissGuard(&completed_spill_renderer);
    // See the Ollama path: a non-Act turn is allowed bounded reads but never
    // execution-pressure nudges.
    let action_nudges = action_nudges && prompt_disposition == PromptDisposition::Act;
    if let Some(harness) = smart_harness {
        harness.start_turn()?;
    }
    // Smart mode retains full tool output before the existing shell cap runs.
    let spill_store = smart_harness.map(|h| h.spill_store()).or(spill_store);
    let tool_offload = tool_offload || smart_harness.is_some();
    let smart_verify = action_nudges && prompt_disposition == PromptDisposition::Act;
    let action_nudges = action_nudges && smart_harness.is_none();
    let max_tool_rounds = prompt_disposition.tool_round_limit(max_tool_rounds);
    let mut generation_window = num_ctx;
    let generation_policy = generation_policy::GenerationPolicy::resolve(
        cognition,
        output_allowance,
        chat_completions_capability,
        reasoning_replay_scope,
    );
    // Initial policy observation; each assembled request below records the
    // independent generation guard's actual server-enforced cap.
    observability::observe_output_allowance(
        &mut solve_obs,
        generation_policy.output_allowance,
        generation_policy.max_output_tokens.is_some(),
    );
    let reasoning_replay_scope = generation_policy.reasoning_replay_scope;
    // Headless callers may pass no session state (mirrors the Ollama path).
    let mut local_compress_state = CompressState::new();
    let compress_state = match compress_state {
        Some(s) => s,
        None => &mut local_compress_state,
    };
    let count_client = if chat_completions_capability.server_token_count == Some(false) {
        None
    } else {
        Some(
            reqwest::Client::builder()
                .connect_timeout(std::time::Duration::from_secs(connect_timeout_secs))
                .timeout(std::time::Duration::from_secs(inference_timeout_secs))
                .build()?,
        )
    };
    // #643: streamed generations get their OWN client, because a
    // whole-request `.timeout()` bounds connect + headers + the ENTIRE body —
    // it aborts a slow-but-progressing token stream the instant total time
    // crosses the deadline (the DGX retry-storm wedge the Ollama path already
    // learned). An IDLE `read_timeout` caps the gap BETWEEN chunks and resets
    // on every token, so a stream runs as long as it keeps producing while a
    // genuinely stalled connection still bails. Counting probes keep `count_client`;
    // every streamed generation uses `stream_client`.
    let stream_client = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(connect_timeout_secs))
        .read_timeout(std::time::Duration::from_secs(inference_timeout_secs))
        .build()?;
    let chat_url = format!("{}/v1/chat/completions", url.trim_end_matches('/'));
    let retry = tui_retry_policy(url);
    // The save_note tool is advertised only when a sink exists (Step 19.3);
    // recall only when a source exists (Step 17.5); memory_fetch only when a
    // memory source exists (#319) — mirrors the Ollama path.
    let advertise_save_note = note_sink.is_some();
    let advertise_recall = recall_source.is_some();
    let advertise_memory_fetch = memory_source.is_some();
    // Step 26.4 (#583): state tools only when the feature is on AND a store exists.
    let advertise_scratchpad = scratchpad_store.is_some() && scratchpad;
    // Step 26.5.5 (#582): the code_search tool when a searcher is present.
    let advertise_code_search = code_search.is_some();
    // Step 26.6a (#585): the experiential tools when a store is present.
    let advertise_experiential = experience_store.is_some();
    // Step 26.6b (#586): the scheduled plan tools when a ledger is present.
    let advertise_scheduled = step_ledger.is_some();
    // Native Git is the default interface; the injected adapter remains internal.
    let advertise_git = false;
    let advertise_operating_mode = operating_mode_control.is_some();
    let advertise_plan_mode = plan_mode_control.is_some();
    let advertise_plan_mode_active =
        plan_mode_control.is_some_and(|control| control.is_plan_mode());

    let base_system = mem_messages
        .first()
        .filter(|m| m.role.as_str() == "system")
        .map(|m| m.content.as_str());
    let mem_messages = observed_report::replay_messages(mem_messages);
    let mut messages: Vec<serde_json::Value> = mem_messages
        .iter()
        .map(|m| {
            let content = if m.role == crate::Role::Assistant
                && reasoning_replay_scope != crate::model_card::ReasoningReplayScope::FullHistory
            {
                crate::reasoning::split_reasoning(&m.content).0
            } else {
                m.content.clone()
            };
            serde_json::json!({"role": m.role.as_str(), "content": content})
        })
        .collect();
    if let Some(harness) = smart_harness {
        messages = harness.initial_messages(messages)?;
    }
    if let (Some(session), Some(context)) = (worktree_session, turn_prompt_context) {
        session
            .report
            .lock()
            .expect("report state")
            .begin(context.active().root_prompt_id());
    }
    let ephemeral_prompt = prompt_read::headless_prompt_fallback(turn_prompt_context, task);
    let turn_prompt_context = turn_prompt_context.or(ephemeral_prompt.as_ref());
    let prompt_context =
        prompt_read::PromptReadContext::new(turn_prompt_context, task, prompt_source);
    let artifact_context = turn_prompt_context
        .map(|turn| artifact_read::ArtifactReadContext::from_turn(turn, artifact_source));
    let active_task = prompt_context.active_text();
    prompt_read::ensure_active_prompt_card(&mut messages, prompt_context, prompt_intake, &exposure);
    // #2313: one ledger attempt per primary request, keyed at the send.
    let attempt_turn = turn_prompt_context
        .map(|turn| turn.active_operator_prompt().id().to_string())
        .unwrap_or_default();
    // An explicit inference budget applies even without an audit sink.
    let fallback_ledger = std::sync::Mutex::new(crate::attempts::AttemptLedger::default());
    let attempt_ledger = attempt_ledger.or_else(|| run_allowance.map(|_| &fallback_ledger));
    let attempts = attempt_ledger.map(|ledger| attempt_capture::AttemptScope {
        ledger,
        turn: &attempt_turn,
        model,
        backend: url,
        cancel,
        run_allowance,
    });

    // In-band memory nudge (Step 19.3) — mirrors the Ollama path.
    if !handoff.as_ref().is_some_and(|h| h.can_resume())
        && note_sink.is_some()
        && exposure.operator_visible("save_note")
    {
        if let Some(line) = note_nudge.as_deref_mut().and_then(NoteNudge::begin_turn) {
            if let Some(harness) = smart_harness {
                harness.host_message(&line)?;
                messages.push(serde_json::json!({"role":"user", "content":line}));
            } else {
                append_nudge_line(&mut messages, &line);
            }
        }
    }

    let mut accumulated_usage: Option<crate::TokenUsage> = None;
    let mut hallucination_count: u32 = 0;
    // Step 27.3/#771: guard against exact-repeat tool loops this run.
    // #2315: result-aware verification for this turn, decided once.
    let result_aware = self_verify::enabled() && verify_outcomes;
    let mut repeat_calls = RepeatCallGuard::default();
    // Plan-before-act: the ledger as this turn began (see `PlanRoundFacts`).
    let mut plan_at_turn_start = step_ledger
        .map(|ledger| ledger.snapshot())
        .unwrap_or_default();
    let mut read_history = tools::ReadHistory::default();
    // #2315: what each check actually did, fed at the per-tool-result funnel.
    let mut verification = self_verify::VerificationLedger::for_turn(task, result_aware);
    // #2683: HEAD before this turn's own tool calls run, so a "committed"
    // claim in the final report can be checked against whether HEAD actually
    // moved. `None` (off-repo, or the read scope refuses the probe) must
    // never manufacture a false refutation — see `claim_check::TurnGitEvidence`.
    let mut turn_claims =
        claim_check::TurnClaims::capture(workspace, &caveats.fs_read, worktree_session)
            .with_evidence(observed_report::review::Evidence {
                sink: artifact_sink,
                context: artifact_context,
                spill: spill_store,
            });
    // #1948: DETECTION beside the guard — it notices a clean-then-build
    // loop and says so once; it never blocks or rewrites the call.
    let mut clean_build = crate::loop_watch::CleanBuildWatch::default();
    // Consecutive context-window recoveries (parse limit → trim → retry).
    let mut cw_retries: u32 = 0;
    let mut output_recovery = output_limit_recovery::Recovery::default();
    // No-tools recovery (mirrors the Ollama path): a model that rejects the
    // `tools` field 400s even on "hello"; drop tools and retry, notice once.
    let mut tools_supported = true;
    let mut tools_unsupported_notified = false;
    // Pre-send token budget gate; tightened mid-turn by a recovered 400
    // (#223). `num_ctx` is not sent on this wire, but an operator-declared
    // local endpoint window still provides an authoritative input ceiling.
    // Cloud endpoints leave it unset and continue to fail open on proven-good
    // evidence alone.
    let mut effective_input_ceiling = num_ctx_input_ceiling(
        num_ctx,
        input_ceiling_pct,
        generation_policy.output_allowance,
    );
    let mut send_budget: Option<usize> =
        initial_send_budget(max_ok_input, safe_context, effective_input_ceiling);
    let mut send_budget_authoritative = safe_context.is_some() || effective_input_ceiling.is_some();
    // #4000: the working budget before a refusal that named no window. Accepted
    // rounds step `send_budget` back toward it.
    let mut budget_before_inferred_refusal: Option<usize> = None;
    // Tool schemas ride along in every request body; count them once (18.1).
    let (tools, hidden_tools) = tool_set::derive_tool_set(&tool_set::ToolSetInputs {
        mcp,
        advertise: tool_set::Advertise {
            save_note: advertise_save_note,
            recall: advertise_recall,
            memory_fetch: advertise_memory_fetch,
            git_read_scope: advertise_git.then_some(&caveats.fs_read),
            scratchpad: advertise_scratchpad,
            code_search: advertise_code_search,
            experiential: advertise_experiential,
            scheduled: advertise_scheduled,
            devops: devops_pane.is_some(),
            herdr: herdr_panes.is_some(),
            herding: herding.is_some(),
            operating_mode: advertise_operating_mode,
            plan_mode: advertise_plan_mode,
            plan_mode_active: advertise_plan_mode_active,
        },
        command_budget,
        shell_dialect,
        persona_tools,
        smart_harness,
        disposition: prompt_disposition,
        exposure: &exposure,
        exposure_budget_tokens: exposure_budget_tokens(send_budget, safe_context),
        estimation,
        openai_compatible: true,
    });
    let mut tools = tools;
    let mut tool_tokens = estimate_value_tokens(&tools, estimation);
    // Phase 20 §2.3: per-turn calibration ratio + real-token schema overhead
    // (mirrors the Ollama path).
    let mut cal = compress_state.calibration.ratio(estimate_ratio);
    let mut tool_tokens_real = calibrate_up(tool_tokens, cal);
    preflight_irreducible_request(
        &messages,
        Some(&tools),
        authoritative_request_budget(send_budget, send_budget_authoritative, mid_loop_trim_tokens),
        cal,
        estimation,
        model,
    )?;
    // Truthful context-size tracker (prompt-tokens-preferred, Step 18.1).
    let mut prompt_tracker = PromptTracker::new();
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();

    // #867 Part A: observed-paths ledger (matches the Ollama path).
    let mut observed_paths = claim_check::ObservedPaths::default();
    let mut observed_resolver = claim_check::workspace_resolver(workspace);

    // Narrate-then-stop rescue counter (mirror of the Ollama path).
    let mut narration_nudges: usize = 0;
    let mut readonly_completion_retried = false;
    // Self-verify gate (#23): times we've handed the model a round to run the
    // verification the workspace ships before letting it conclude. Capped so a
    // model that refuses to verify still ends the turn.
    let mut self_verify_nudges: usize = 0;
    let mut verification_nudges: usize = 0;
    const SELF_VERIFY_CAP: usize = 2;
    // Pending-plan final-answer gate counter (mirror of the Ollama path).
    let mut pending_plan_nudges: usize = 0;
    // Unverified stale-file blocker rescue counter (mirror of the Ollama path).
    let mut stale_file_nudges: usize = 0;
    let mut unverified_exec_blocker_nudges: usize = 0;
    let mut run_command_denial_observed = false;
    // #2628: see the primary loop declaration above for the invariant.
    let mut pending_rerun: Option<tools::PendingRerun> = None;
    let mut capability_evidence = capability_check::Evidence::default();
    let mut probe_correction_used = false;
    let mut suspicious_empty_retries = 0;
    let nudge_classifier = crate::NudgeClassifier::load_default();
    // #1152/#1162: same intent gate as the primary loop — see the comment there.
    let action_turn = action_nudges && crate::classifiers::user_turn_invites_action(active_task);
    let exec_grounding_turn = action_nudges && prompt_disposition == PromptDisposition::Act;
    let workflow_steerer = crate::WorkflowSteerer::load_default();
    let mut workflow_runtime = WorkflowRuntimeState {
        initiative: crate::initiative::effective_initiative(),
        no_progress,
        ..Default::default()
    };
    // See the Ollama path: a matching workflow's grace-horizon override.
    workflow_runtime.set_progress_horizon(
        workflow_steerer.progress_horizon(&workflow_classifier_text(&messages, "")),
    );

    // Same progress-backed renewable allowance as the other providers.
    let mut current_tool_round_limit = max_tool_rounds;
    // #1965: the turn's only whole-turn wall-clock signal. The evidenced
    // 32-minute turn emitted none — this file has per-tool `Instant` timers
    // and nothing watching the turn as a whole.
    let mut turn_started = std::time::Instant::now();
    let mut turn_heartbeat = TurnHeartbeat::default();
    let mut uncorrelatable_batches: u32 = 0;
    let mut selected_source = selected_target::Projection::default();
    let mut observed_facts = semantic_pins::Projection::default();
    let mut first_round = 0;
    if let Some(saved) = handoff.as_deref_mut().and_then(|h| h.saved.take()) {
        let history = failover::project(
            saved.messages,
            saved.base_system.as_deref(),
            base_system,
            crate::BackendKind::Openai,
            false,
        );
        messages = history;
        turn_claims.restore_baseline(saved.claim_baseline);
        first_round = saved.round + saved.output_recovery.skipped_rounds;
        output_recovery = saved.output_recovery;
        turn_started = saved.turn_started;
        current_tool_round_limit = saved.current_tool_round_limit;
        accumulated_usage = saved.accumulated_usage;
        hallucination_count = saved.hallucination_count;
        repeat_calls = saved.repeat_calls;
        verification = saved.verification;
        workflow_runtime = saved.workflow_runtime;
        capability_evidence = saved.capability_evidence;
        observed_paths = saved.observed_paths;
        read_history = saved.read_history;
        pending_rerun = saved.pending_rerun;
        plan_at_turn_start = saved.plan_at_turn_start;
    }
    'round_loop: for round in first_round..usize::MAX {
        let round = round.saturating_sub(output_recovery.skipped_rounds);
        selected_source.refresh(
            &mut messages,
            step_ledger,
            workspace,
            &caveats.fs_read,
            worktree_session,
            false,
        );
        observed_facts.verbatim = exposure.verbatim_system;
        observed_facts.omit_empty_report = exposure.windowed_headless;
        observed_facts.planning = match selected_target::root(workspace, worktree_session) {
            Ok(root) => output_budget::guidance(
                Some(generation_bounds::output_cap(
                    generation_policy.output_allowance,
                    generation_window.filter(|_| exposure.windowed_headless),
                    authoritative_request_budget(
                        send_budget,
                        send_budget_authoritative,
                        mid_loop_trim_tokens,
                    )
                    .unwrap_or_default(),
                )?),
                step_ledger,
                &root,
                &caveats.fs_read,
                estimation,
                &exposure,
            ),
            Err(error) => error,
        };
        semantic_pins::refresh(
            &mut observed_facts,
            smart_harness,
            &mut messages,
            prompt_context,
            selected_source.current(),
            &turn_claims,
            workspace,
            &caveats.fs_read,
        )?;
        let round_policy = generation_policy;
        // #2331: a call to an authorized tool whose schema was off the wire
        // promoted it; its schema rides every request from here on.
        if hidden_tools.append_promoted(&mut tools) {
            tool_tokens = estimate_value_tokens(&tools, estimation);
            tool_tokens_real = calibrate_up(tool_tokens, cal);
        }
        // Bounded to ONE line per interval, and the policy is pure over the
        // elapsed it is handed — this reads the clock, `due` does not.
        let turn_elapsed = turn_started.elapsed();
        if let Some(line) = turn_heartbeat.notice(turn_elapsed, round, current_tool_round_limit) {
            print_newt(&line, color, false);
        }
        // FIRST statement of every round: the previous round's completed
        // viewport must come down before ANY canonical line this round can
        // print — the grace-window debug note, the round separator, the
        // compression notices, the cancel checkpoint's return to a caller
        // that prints. Erasing here is safe precisely because nothing has
        // written since the frame was painted.
        dismiss_completed_spill(&completed_spill_renderer);
        if !workflow_runtime.admit_round(
            round,
            &mut current_tool_round_limit,
            workflow_grace_rounds,
        ) {
            break;
        }
        // Interrupt checkpoint (Esc / Ctrl-C), same contract as the Ollama path:
        // bail at the round boundary with an empty reply; tool dispatches below
        // are also raced so an interrupt can stop a hung command mid-round.
        if is_cancelled(cancel) {
            return Ok((
                smart_harness::cancelled(smart_harness, &mut end_reason)?,
                false,
                accumulated_usage,
                hallucination_count,
            ));
        }
        // #952/#1669: operator steering, delivered BEFORE this round's model
        // call and AFTER any tool that was already running finished above.
        // Steering changes what the agent does NEXT; it never abandons the
        // turn (that is `cancel`, checked immediately above).
        if drain_steering_into(steering, &mut messages, color) > 0 {
            workflow_runtime.note_operator_steering();
            // The operator may have changed files the harness did not see change.
            repeat_calls.release_search_memos();
        }
        if round > 0 && color {
            execute!(
                io::stdout(),
                SetForegroundColor(CtColor::DarkGrey),
                Print("…\n"),
                ResetColor
            )
            .ok();
        }

        // Conditional plan re-seat (#630 b) — mirror of the Ollama path: re-show
        // the active step each round so a multi-step plan doesn't go stale.
        // U4b: the brake's gate runs EVERY round, outside the nudge gate: nudges may
        // be off, a bound may not (only the steer honours `action_nudges`).
        if round > 0 {
            no_progress_gate!(
                workflow_runtime,
                worktree_session,
                prompt_disposition,
                action_nudges,
                messages,
                end_reason,
                solve_obs,
                accumulated_usage,
                hallucination_count,
                smart_harness,
                (
                    workspace,
                    &caveats.fs_read,
                    &capability_evidence,
                    disclosure,
                    &turn_claims,
                    &verification
                ),
                |harness| harness.record_messages(&messages)?
            );
        }
        if round > 0 && action_nudges {
            if let Some(ptr) = step_ledger.and_then(|ledger| plan_reseat_pointer(ledger, &exposure))
            {
                messages.push(serde_json::json!({ "role": "user", "content": ptr }));
            }
            // Initiative action-forcing: the OpenAI-chat loop had no read-only
            // action nudge (only the Ollama loop did), so a model driven here
            // could read/plan its whole budget without ever editing. Fire the
            // nudge once the initiative level's read-only budget is spent.
            let remaining = (workflow_grace_rounds == 0)
                .then_some(current_tool_round_limit.saturating_sub(round + 1));
            if let Some(nudge) =
                workflow_runtime.action_forcing_nudge(remaining, step_ledger, &exposure)
            {
                if debug {
                    print_debug(
                        &format!(
                            "initiative[{}]: forcing action, read-only budget spent (round {round})",
                            workflow_runtime.initiative
                        ),
                        color,
                    );
                }
                messages.push(serde_json::json!({ "role": "user", "content": nudge }));
            }
        }

        // Context compression (Step 18.4, #247 — mirrors the Ollama path):
        // the shared prune → boundary → redacted summary → marker pipeline
        // serves the mid-loop trigger and the pre-send budget guard.
        {
            // Phase 20 §2.3: calibrated `current` (real-token space) —
            // mirrors the Ollama path.
            let advertised_tools = tools_supported.then_some(&tools);
            if let Some(harness) = smart_harness {
                harness.record_messages(&messages)?;
            }
            let wire_messages = openai_chat_wire_messages(&messages)?;
            let current = full_message_request_pressure_tokens(
                prompt_tracker.current(&messages, advertised_tools, cal, estimation),
                &wire_messages,
                advertised_tools,
                cal,
                estimation,
            );
            // Count-only budget priced in message-token space (F1) — mirrors
            // the Ollama path.
            let message_tokens = estimate_tokens(&messages, estimation);
            let has_authoritative_headroom = count_guard_has_headroom(
                current,
                authoritative_request_budget(
                    send_budget,
                    send_budget_authoritative,
                    mid_loop_trim_tokens,
                ),
                max_ok_input,
            );
            let reasoning_tail_len =
                compress::protected_reasoning_tail_len(&messages, reasoning_replay_scope);
            if let Some(trigger) = compression_trigger(
                compress::compression_message_count(&messages, reasoning_tail_len),
                current,
                message_tokens,
                CompressionTriggerLimits {
                    count_threshold: mid_loop_trim_threshold,
                    token_threshold: mid_loop_trim_tokens,
                    send_budget,
                    tool_tokens: tool_tokens_real,
                    policy: compaction_trigger_policy,
                    has_authoritative_headroom,
                },
            ) {
                // Hard budgets are real-token currency → pipeline chars/4
                // (Phase 20 §2.3); count-only budgets pass through (F1).
                let pipeline_budget = if trigger.hard_budget {
                    calibrate_down(trigger.budget, cal)
                } else {
                    trigger.budget
                };
                // Step 20.3: authoritative iff a token threshold fired or the
                // send budget rests on a believed ceiling (mirrors the Ollama
                // loop). A lone-HWM guard is non-authoritative → fails open.
                let token_fired = mid_loop_trim_tokens.is_some_and(|t| t > 0 && current > t);
                let compression = context_recovery::before_dispatch(
                    CompressRequest {
                        messages: &messages,
                        budget: pipeline_budget,
                        // A current-turn reasoning transcript is one atomic
                        // logical item for count pressure. Token pressure still
                        // applies to its real size, but a physical count cap
                        // must not split away the plan the endpoint requires.
                        max_messages: if reasoning_tail_len > 0 {
                            None
                        } else {
                            trigger.max_messages
                        },
                        replay_protected_tail_len: reasoning_tail_len,
                        task: active_task,
                        hard_budget: trigger.hard_budget,
                        authoritative: token_fired || send_budget_authoritative,
                        focus: None,
                        est: estimation,
                        summary_input_cap_floor_chars,
                        rewrites_history,
                        compaction_store,
                        compaction_stage: None,
                    },
                    summarizer,
                    compress_state,
                    smart_harness,
                    exposure.windowed_headless,
                );
                let Some(outcome) = cancellable(cancel, compression).await else {
                    return Ok((
                        smart_harness::cancelled(smart_harness, &mut end_reason)?,
                        false,
                        accumulated_usage,
                        hallucination_count,
                    ));
                };
                let outcome = outcome?;
                if let Some(notice) = outcome.notice {
                    print_harness_notice(&notice, color);
                }
                if outcome.action == CompressAction::Refused {
                    anyhow::bail!(send_budget::InputBudgetExceeded(refusal_bail_message(
                        outcome.refusal,
                        current,
                        model
                    )));
                }
                if outcome.fired {
                    // N2 (mirrors the Ollama path): flag a still-over-budget
                    // assembly before the full-request preflight refuses its
                    // dispatch — compared in the pipeline's own chars/4
                    // currency (Phase 20 §2.3).
                    let suffix = if trigger.hard_budget && outcome.tokens_after > pipeline_budget {
                        ", still over budget"
                    } else {
                        ""
                    };
                    emit_compression_notice(
                        color,
                        outcome.tokens_before,
                        outcome.tokens_after,
                        outcome.action,
                        suffix,
                    );
                    if debug {
                        print_debug(
                            &format!(
                                "compression: {} → {} messages (budget ~{} tokens, \
                                 +~{tool_tokens} tool-schema tokens ride along)",
                                messages.len(),
                                outcome.messages.len(),
                                pipeline_budget,
                            ),
                            color,
                        );
                    }
                    messages = outcome.messages;
                    prompt_tracker.invalidate();
                    apply_post_compaction_continuation(
                        worktree_session,
                        &mut messages,
                        &mut narration_nudges,
                        outcome.action,
                        step_ledger,
                        prompt_context,
                        &exposure,
                        round > 0 && action_nudges,
                        |candidate| {
                            openai_chat_wire_messages(candidate).is_ok_and(|wire| {
                                preflight_full_message_request(
                                    &wire,
                                    tools_supported.then_some(&tools),
                                    authoritative_request_budget(
                                        send_budget,
                                        send_budget_authoritative,
                                        mid_loop_trim_tokens,
                                    ),
                                    cal,
                                    estimation,
                                    model,
                                )
                                .is_ok()
                            })
                        },
                    );
                    record_compaction_artifact(
                        &mut repeat_calls,
                        artifact_sink,
                        artifact_context,
                        outcome.action,
                        outcome.tokens_before,
                        outcome.tokens_after,
                        pipeline_budget,
                        round,
                        trigger.primary_cause.artifact_reason(),
                        Some(&trigger),
                        send_budget_authoritative,
                        compress_state.floor_trend(),
                        color,
                    );
                }
            }
        }

        // #1528: inner recovery loop — a cw-400 (or a tools-unsupported error)
        // retries THIS logical round IN PLACE. Only a COMPLETED dispatch `break`s
        // out and lets `round` advance, so recovery never consumes a tool-capable
        // round (critical at current_tool_round_limit == 1 or near the cap): the recovered
        // request is re-sent WITH tools, never demoted to the tools-disabled summary.
        // How long the model actually took, read off the spinner the operator
        // was watching rather than a second clock started beside it. Assigned
        // inside the retry loop below, where the spinner is still alive.
        let mut thought_for;
        let (json, round_est_raw): (serde_json::Value, usize) = loop {
            if let Some(harness) = smart_harness {
                harness.record_messages(&messages)?;
            }
            let wire_messages = openai_chat_wire_messages(&messages)?;

            // Mirror the Ollama full-request gate. A known authoritative ceiling
            // means the harness must not dispatch an impossible request,
            // especially after a giant exact prompt_read result.
            preflight_full_message_request(
                &wire_messages,
                tools_supported.then_some(&tools),
                authoritative_request_budget(
                    send_budget,
                    send_budget_authoritative,
                    mid_loop_trim_tokens,
                ),
                cal,
                estimation,
                model,
            )?;

            // Phase 20 §2.2: chars/4 estimate of exactly the request about to be
            // dispatched — mirrors the Ollama path.
            let round_est_raw = estimate_request_tokens(
                &wire_messages,
                tools_supported.then_some(&tools),
                estimation,
            );

            // OpenAI-compatible endpoints don't use Ollama's `options.num_ctx` —
            // context limits are configured server-side (vLLM --max-model-len).
            let mut body = serde_json::json!({
                "model": model,
                "messages": wire_messages,
                "tools": tools.clone(),
                "tool_choice": "auto",
                "stream": true,
                "stream_options": {"include_usage": true},
            });
            round_policy.apply_to_chat_completions_body(&mut body);
            // Drop tools (and the now-meaningless tool_choice) for a model that
            // rejected them on a prior "does not support tools" 400.
            if !tools_supported {
                if let Some(o) = body.as_object_mut() {
                    o.remove("tools");
                    o.remove("tool_choice");
                }
            }
            // #2937: capture per-round final body after tools gate.
            if let Some(sink) = report_sink {
                // Annotate active card before wire_messages coalesces the
                // message boundary (mirrors the Anthropic path at line ~10321).
                for msg in &messages {
                    if let Some(content) = msg["content"].as_str() {
                        if content.starts_with(prompt_read::ACTIVE_PROMPT_PREFIX) {
                            sink.annotate("card", "agentic::prompt_read", content);
                            break;
                        }
                    }
                }
                let sys_texts: Vec<&str> = wire_messages
                    .iter()
                    .filter(|m| m["role"] == "system")
                    .filter_map(|m| m["content"].as_str())
                    .collect();
                let send_tools: Option<&[serde_json::Value]> = if tools_supported {
                    Some(tools.as_array().map(|a| a.as_slice()).unwrap_or(&[]))
                } else {
                    None
                };
                sink.observe_request(&sys_texts, send_tools)?;
                if sink.take_show_flag() {
                    if let Some(r) = sink.last_report() {
                        crate::tty::Terminal::emit_line(crate::tty::Sink::Stdout, |w| {
                            use std::io::Write;
                            writeln!(w, "{}", r.to_markdown())
                        });
                    }
                }
            }
            // OpenAI-compatible endpoints do not accept a `num_ctx` request field,
            // but the operator-declared local window still bounds Newt's pre-send
            // budget. These endpoints reject oversize requests rather than silently
            // truncating them, so no wire field is needed to enforce the local cap.
            let request_budget = authoritative_request_budget(
                send_budget,
                send_budget_authoritative,
                mid_loop_trim_tokens,
            );
            let output_cap = generation_bounds::apply_chat(
                &mut body,
                &chat_url,
                output_recovery.allowance(round_policy.output_allowance),
                generation_window,
                request_budget.unwrap_or_else(|| calibrate_up(round_est_raw, cal)),
            )?;
            observability::observe_output_allowance(&mut solve_obs, Some(output_cap), true);
            let measured_prompt_tokens = std::sync::atomic::AtomicUsize::new(0);
            let admission_commit_failure = std::sync::OnceLock::new();
            let max_attempts = retry.max_retries.saturating_add(1);
            let attempts_started = std::cell::Cell::new(0u32);
            let spinner_label =
                inference_progress_label(model, 1, max_attempts, inference_timeout_secs);
            let spinner = if thinking_stream_enabled() {
                crate::tty::Spinner::start(&spinner_label, crate::tty::Sink::Stdout, color)
            } else {
                None
            };
            let dispatch = with_backoff_notify_error(
                &retry,
                || {
                    let attempt = attempts_started.get().saturating_add(1);
                    attempts_started.set(attempt);
                    if let Some(spinner) = spinner.as_ref() {
                        spinner.set_label(&inference_progress_label(
                            model,
                            attempt,
                            max_attempts,
                            inference_timeout_secs,
                        ));
                    }
                    async {
                        let mut req = smart_harness::request_with_messages(
                            stream_client.post(&chat_url),
                            &body,
                            smart_harness,
                            "openai",
                            &messages,
                        )?;
                        if let Some(key) = api_key {
                            req = req.bearer_auth(key);
                        }
                        let counted = count_openai_request(
                            count_client.as_ref(),
                            &chat_url,
                            api_key,
                            &body,
                            request_budget,
                        )
                        .await;
                        if let (Some(harness), Some(budget)) = (smart_harness, request_budget) {
                            let committed = match counted.as_ref() {
                                Ok(Some(count)) => harness.record_token_count(Ok(count), budget),
                                Err(error) => harness.record_token_count(Err(error), budget),
                                Ok(None) => Ok(()),
                            };
                            if let Err(error) = committed {
                                admission_commit_failure.get_or_init(|| error);
                                // The preserved diagnostic may itself contain a transient
                                // or context error. Storage failure must bypass both retries.
                                anyhow::bail!("token-count evidence could not be committed");
                            }
                        }
                        let counted = counted?;
                        if let Some(count) = &counted {
                            measured_prompt_tokens
                                .fetch_max(count.tokens, std::sync::atomic::Ordering::Relaxed);
                        }
                        enforce_counted_budget(counted.as_ref(), request_budget, round_est_raw)?;
                        // W0 (#1511): classify while the error is TYPED — the
                        // DispatchError keeps the historical message text and carries
                        // the structural class to the driver boundary.
                        let (resp, attempt) =
                            attempt_capture::send(attempts, "primary", req, "request failed")
                                .await?;
                        let json = smart_harness::response_with_decoder(
                            resp,
                            smart_harness,
                            "inference endpoint",
                            smart_harness::decode_openai_response,
                        )
                        .await
                        .inspect_err(|error| {
                            attempt_capture::failed(attempt.as_ref(), error);
                        })?;
                        attempt_capture::complete(attempt.as_ref(), openai_usage(&json["usage"]));
                        Ok(json)
                    }
                },
                |attempt, delay, error| {
                    if let Some(spinner) = spinner.as_ref() {
                        spinner.set_label(&format!(
                            "retry {attempt}/{} in {:.1}s…",
                            retry.max_retries,
                            delay.as_secs_f32(),
                        ));
                    }
                    print_retry_indicator(attempt, retry.max_retries, delay, error, color);
                },
            );
            let dispatch = cancellable(cancel, dispatch).await;
            thought_for = spinner
                .as_ref()
                .map_or(std::time::Duration::ZERO, crate::tty::Spinner::elapsed);
            drop(spinner);
            if let Some(error) = admission_commit_failure.into_inner() {
                return Err(error);
            }
            let measured = measured_prompt_tokens.load(std::sync::atomic::Ordering::Relaxed);
            if measured > 0 {
                compress_state
                    .calibration
                    .observe_count(measured, round_est_raw);
                cal = compress_state.calibration.ratio(estimate_ratio);
                tool_tokens_real = calibrate_up(tool_tokens, cal);
            }
            let Some(dispatch) = dispatch else {
                return Ok((
                    smart_harness::cancelled(smart_harness, &mut end_reason)?,
                    false,
                    accumulated_usage,
                    hallucination_count,
                ));
            };
            match dispatch {
                Ok(j) => {
                    // Success renews recovery attempts, not the learned budget.
                    read_history.expect_count(None);
                    cw_retries = 0;
                    break (j, round_est_raw);
                }
                Err(e) => {
                    if matches!(
                        e.downcast_ref::<generation_bounds::Stopped>(),
                        Some(generation_bounds::Stopped::ToolNarration)
                    ) && !is_cancelled(cancel)
                        && output_recovery.retry_narration(&mut messages, smart_harness)?
                    {
                        accumulated_usage =
                            merge_round_usage(accumulated_usage, observability::reported_usage(&e));
                        print_harness_notice(
                            "Stopped repeated tool narration. Retrying without it.",
                            color,
                        );
                        continue 'round_loop;
                    }
                    // No-tools recovery: a model that rejects the `tools` field
                    // (deepseek-r1) 400s even on "hello". Drop tools, notice once,
                    // and re-dispatch the same round — self-limiting (the rebuilt
                    // body omits tools) and session-persistent.
                    if tools_supported && is_tools_unsupported_error(&e) {
                        tools_supported = false;
                        if !tools_unsupported_notified {
                            tools_unsupported_notified = true;
                            print_newt(
                                &format!(
                                "{model} does not support tools — tools disabled for this session"
                            ),
                                color,
                                false,
                            );
                        }
                        continue;
                    }
                    // #1761. The endpoint counted the actual request and
                    // declined it before generation. Send a smaller verified
                    // page through the same gate, never replay a side effect.
                    if cw_retries < 2
                        && request_budget.is_some_and(|cap| measured > cap)
                        && read_history.narrow_counted_page(&mut messages, disclosure)
                    {
                        prompt_tracker.invalidate();
                        let projected = estimate_request_tokens(
                            &openai_chat_wire_messages(&messages)?,
                            tools_supported.then_some(&tools),
                            estimation,
                        );
                        if projected < round_est_raw
                            && request_budget.is_some_and(|cap| calibrate_up(projected, cal) <= cap)
                        {
                            context_recovery::record(
                                &mut solve_obs,
                                smart_harness,
                                round,
                                cw_retries + 1,
                                round_est_raw,
                                Some(calibrate_up(projected, cal)),
                            )?;
                            print_harness_notice(
                                "The input count exceeded the window. Retrying with a smaller file page.",
                                color,
                            );
                            cw_retries += 1;
                            continue;
                        }
                    }
                    // Graceful context-window overflow recovery: parse the model's
                    // real limit, tighten the budget, compress, and retry once (#223;
                    // compress-not-trim since Step 18.4). When the endpoint carries
                    // NO parseable limit — llama.cpp's numberless `500 "Context size
                    // has been exceeded"` — fall back to deriving a tightened cap
                    // from the current send budget. The shared parse-only hook reads
                    // both LiteLLM and vLLM numbered forms in interactive and
                    // headless drivers; this fallback is only for numberless errors.
                    // It remains capped by the operator-declared local window even
                    // though no `num_ctx` field rides on this wire.
                    let overflow =
                        crate::retry::classify(&e) == crate::retry::Retryability::ContextExceeded;
                    // Record the rejected size BEFORE increasing estimation slack.
                    let refused_tokens = cw_overflow::parse_context_window_error(&e.to_string())
                        .map(|(tokens, _)| usize::try_from(tokens).unwrap_or(usize::MAX))
                        .unwrap_or_else(|| calibrate_up(round_est_raw, cal));
                    if overflow {
                        cal = compress_state.calibration.overflow(cal);
                        tool_tokens_real = calibrate_up(tool_tokens, cal);
                    }
                    if cw_retries < 2 {
                        let recovered_window = recover_cw_400.and_then(|f| f(&e, model, &today));
                        if let Some(recovered_budget) = recovered_window
                            .map(|context_window| {
                                recovered_input_budget(
                                    context_window,
                                    input_ceiling_pct,
                                    round_policy.output_allowance,
                                    effective_input_ceiling,
                                )
                            })
                            // Exact admission rejected this candidate, not the
                            // configured server window. Keep its known bound.
                            .or_else(|| request_budget.filter(|budget| measured > *budget))
                            .or_else(|| {
                                cw_overflow::core_recover_overflow(
                                    &e.to_string(),
                                    send_budget,
                                    None,
                                )
                                .map(|cap| cap as usize)
                            })
                            .or_else(|| {
                                overflow.then_some(
                                    send_budget.unwrap_or_else(|| calibrate_up(round_est_raw, cal)),
                                )
                            })
                            .and_then(|budget| {
                                cw_overflow::recovery_target(
                                    budget,
                                    refused_tokens,
                                    effective_input_ceiling,
                                )
                            })
                        {
                            if let Some(context_window) = recovered_window {
                                generation_window = Some(
                                    generation_window
                                        .map_or(context_window, |old| old.min(context_window)),
                                );
                                emit_context_window_400(&mut on_round_usage, context_window);
                            }
                            // The callback returns the endpoint's full hard window,
                            // not an already-discounted input cap. Reserve this
                            // request's maximum output against the actual window,
                            // then retain any tighter declared-window ceiling.
                            let new_budget = effective_input_ceiling
                                .map_or(recovered_budget, |c| recovered_budget.min(c));
                            let new_budget = authoritative_request_budget(
                                Some(new_budget),
                                true,
                                mid_loop_trim_tokens,
                            )
                            .unwrap_or(new_budget);
                            emit_overflow_notice(
                                color,
                                &display::OverflowReason::Refused {
                                    request_estimate: Some(
                                        refused_tokens.min(u32::MAX as usize) as u32
                                    ),
                                    window: recovered_window,
                                    trim_to: new_budget.min(u32::MAX as usize) as u32,
                                },
                                model,
                                cw_retries + 1,
                            );
                            // #4000: only a window or numbers the server named
                            // are a hard ceiling. A refusal that names nothing
                            // lowers the working budget; accepted rounds step
                            // it back toward what it was.
                            let inferred = recovered_window.is_none()
                                && cw_overflow::parse_context_window_error(&e.to_string())
                                    .is_none();
                            if inferred {
                                budget_before_inferred_refusal =
                                    budget_before_inferred_refusal.or(send_budget);
                            } else {
                                effective_input_ceiling = Some(new_budget);
                            }
                            send_budget = Some(new_budget);
                            // The endpoint's parsed hard limit is authoritative
                            // from here on (Step 20.3; mirrors the Ollama path).
                            send_budget_authoritative = true;
                            let compression = context_recovery::compress(
                                CompressRequest {
                                    // Real-token cap minus real-token schema
                                    // overhead → pipeline chars/4 currency
                                    // (Phase 20 §2.3; mirrors the Ollama path).
                                    messages: &messages,
                                    budget: context_recovery::target(
                                        &messages,
                                        calibrate_down(
                                            new_budget.saturating_sub(tool_tokens_real),
                                            cal,
                                        ),
                                        estimation,
                                    ),
                                    max_messages: None,
                                    replay_protected_tail_len:
                                        compress::protected_reasoning_tail_len(
                                            &messages,
                                            reasoning_replay_scope,
                                        )
                                        .max(context_recovery::protected_tool_tail(&messages)),
                                    task: active_task,
                                    hard_budget: true,
                                    authoritative: true,
                                    focus: None,
                                    est: estimation,
                                    summary_input_cap_floor_chars,
                                    rewrites_history,
                                    compaction_store,
                                    compaction_stage: None,
                                },
                                summarizer,
                                compress_state,
                                smart_harness,
                            );
                            let Some(outcome) = cancellable(cancel, compression).await else {
                                context_recovery::record(
                                    &mut solve_obs,
                                    smart_harness,
                                    round,
                                    cw_retries + 1,
                                    round_est_raw,
                                    None,
                                )?;
                                return Ok((
                                    smart_harness::cancelled(smart_harness, &mut end_reason)?,
                                    false,
                                    accumulated_usage,
                                    hallucination_count,
                                ));
                            };
                            let outcome = match outcome {
                                Ok(outcome) => outcome,
                                Err(error) => {
                                    context_recovery::record(
                                        &mut solve_obs,
                                        smart_harness,
                                        round,
                                        cw_retries + 1,
                                        round_est_raw,
                                        None,
                                    )?;
                                    return Err(e.context(format!(
                                        "context re-projection failed: {error}"
                                    )));
                                }
                            };
                            if let Some(notice) = outcome.notice {
                                print_harness_notice(&notice, color);
                            }
                            if outcome.action == CompressAction::Refused
                                || !outcome.fired
                                || outcome.tokens_after >= outcome.tokens_before
                            {
                                context_recovery::record(
                                    &mut solve_obs,
                                    smart_harness,
                                    round,
                                    cw_retries + 1,
                                    round_est_raw,
                                    None,
                                )?;
                                return Err(e);
                            }
                            if outcome.fired {
                                messages = outcome.messages;
                                prompt_tracker.invalidate();
                                apply_post_compaction_continuation(
                                    worktree_session,
                                    &mut messages,
                                    &mut narration_nudges,
                                    outcome.action,
                                    step_ledger,
                                    prompt_context,
                                    &exposure,
                                    round > 0 && action_nudges,
                                    |candidate| {
                                        openai_chat_wire_messages(candidate).is_ok_and(|wire| {
                                            preflight_full_message_request(
                                                &wire,
                                                tools_supported.then_some(&tools),
                                                authoritative_request_budget(
                                                    send_budget,
                                                    send_budget_authoritative,
                                                    mid_loop_trim_tokens,
                                                ),
                                                cal,
                                                estimation,
                                                model,
                                            )
                                            .is_ok()
                                        })
                                    },
                                );
                                record_compaction_artifact(
                                    &mut repeat_calls,
                                    artifact_sink,
                                    artifact_context,
                                    outcome.action,
                                    outcome.tokens_before,
                                    outcome.tokens_after,
                                    calibrate_down(
                                        new_budget.saturating_sub(tool_tokens_real),
                                        cal,
                                    ),
                                    round,
                                    "context_window_400",
                                    None,
                                    false,
                                    compress_state.floor_trend(),
                                    color,
                                );
                            }
                            let projected = estimate_request_tokens(
                                &openai_chat_wire_messages(&messages)?,
                                tools_supported.then_some(&tools),
                                estimation,
                            );
                            if projected >= round_est_raw
                                || calibrate_up(projected, cal) > new_budget
                            {
                                context_recovery::record(
                                    &mut solve_obs,
                                    smart_harness,
                                    round,
                                    cw_retries + 1,
                                    round_est_raw,
                                    None,
                                )?;
                                return Err(e);
                            }
                            context_recovery::record(
                                &mut solve_obs,
                                smart_harness,
                                round,
                                cw_retries + 1,
                                round_est_raw,
                                Some(calibrate_up(projected, cal)),
                            )?;
                            cw_retries += 1;
                            continue;
                        }
                    }
                    if overflow {
                        context_recovery::record(
                            &mut solve_obs,
                            smart_harness,
                            round,
                            cw_retries + 1,
                            round_est_raw,
                            None,
                        )?;
                    }
                    if let Some(slot) = handoff {
                        slot.saved = Some(Box::new(failover::RoundState {
                            messages,
                            round,
                            base_system: base_system.map(str::to_owned),
                            claim_baseline: turn_claims.into_baseline(),
                            output_recovery,
                            turn_started,
                            current_tool_round_limit,
                            accumulated_usage,
                            hallucination_count,
                            repeat_calls,
                            verification,
                            workflow_runtime,
                            capability_evidence,
                            observed_paths,
                            read_history,
                            pending_rerun,
                            plan_at_turn_start,
                        }));
                    }
                    return Err(e);
                }
            }
        };
        // Merge per-round token usage (input = max single prompt, output =
        // sum — Step 18.1) and anchor the context-size tracker.
        let round_usage = openai_usage(&json["usage"]);
        // The model that actually answered this round, so commit credit names it
        // (a router such as `openrouter/auto` serves a different one).
        let round_model =
            attribution::served_or_requested(json["model"].as_str(), model).to_owned();
        if let Some(tool) = git_tool {
            tool.note_served_model(&round_model);
        }
        if let Some(prompt_tokens) = json["usage"]["prompt_tokens"]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
        {
            compress_state
                .calibration
                .observe(Some(prompt_tokens), round_est_raw);
            cal = compress_state.calibration.ratio(estimate_ratio);
            tool_tokens_real = calibrate_up(tool_tokens, cal);
            prompt_tracker.record(prompt_tokens, messages.len());
        }
        accumulated_usage = merge_round_usage(accumulated_usage, round_usage);

        // Phase 20 §2.2: no `num_ctx` on this wire, so there is no silent
        // head-truncation mode to suspect (oversize requests get a parseable
        // 400 instead). The declared local `num_ctx` still caps Newt's input
        // budget even though that field is not sent on this wire: accepting a
        // prompt with a short reply does not prove the same prompt leaves room
        // for the configured maximum output.
        let truncation_suspect = false;
        if let (Some(u), Some(budget), false) = (round_usage, send_budget, truncation_suspect) {
            let raised = capped_accepted_prompt_tokens(u.input_tokens, effective_input_ceiling);
            if raised > budget {
                send_budget = Some(raised);
                if debug {
                    print_debug(
                        &format!(
                            "send budget raised to ~{raised} tokens (backend accepted \
                             {}-token prompt)",
                            u.input_tokens
                        ),
                        color,
                    );
                }
            }
        }

        // #4000: this round was accepted after an inferred refusal.
        if let (Some(target), Some(budget)) = (budget_before_inferred_refusal, send_budget) {
            let stepped = probe_toward(budget, target);
            send_budget = Some(stepped);
            if stepped >= target {
                budget_before_inferred_refusal = None;
            }
        }

        let message = &json["choices"][0]["message"];

        // #857: split the reasoning OFF the answer. A `<think>` block (reasoning
        // parser off) must never be returned or fed to the content-scrape recovery,
        // and the separate `reasoning_content` channel (reasoning parser on) is read
        // but never concatenated into the reply. Normal replies (no reasoning) are
        // unchanged: `split_reasoning` returns the content verbatim.
        let (oa_content, inline_reasoning) = crate::reasoning::ThinkFilter::filter_complete(
            message["content"].as_str().unwrap_or(""),
            emits_leading_reasoning,
        );
        let separate_reasoning = message["reasoning_content"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if debug && (separate_reasoning.is_some() || inline_reasoning.is_some()) {
            let n = separate_reasoning
                .map(str::len)
                .or_else(|| inline_reasoning.as_deref().map(str::len))
                .unwrap_or(0);
            print_debug(
                &format!("reasoning ({n} chars) surfaced to the trace, not the answer"),
                color,
            );
        }
        // Show reasoning after the primary SSE response has been validated.
        // Transport streaming keeps cancellation effective; this fold retains
        // the existing presentation after a complete tool/answer decision.
        //
        // Same fold as the streaming path and as a tool result: the first
        // `spill_lines` rows commit, the rest are retained behind
        // `/spill open <id>`, and one line says how long it took.
        commit_reasoning_fold(
            separate_reasoning
                .map(str::to_string)
                .or_else(|| inline_reasoning.clone()),
            thought_for,
            completed_spill_renderer.as_deref(),
            color,
        );
        // Discard the whole capped batch before parsing or dispatching tools.
        if generation_bounds::output_limited(&json) {
            if output_recovery.retry(
                message["tool_calls"]
                    .as_array()
                    .is_some_and(|calls| !calls.is_empty()),
                &oa_content,
                round_policy.output_allowance,
                // #2874 C1: a raised cap is sent without admission — clamp it
                // to the window the capped reply's actual input leaves.
                output_limit_recovery::window_clamp(
                    output_limit_recovery::ceiling(),
                    safe_context,
                    json["usage"]["prompt_tokens"]
                        .as_u64()
                        .and_then(|n| u32::try_from(n).ok()),
                ),
                &mut messages,
                smart_harness,
            )? {
                continue;
            }
            if let Some(obs) = solve_obs.as_deref_mut() {
                obs.behavior_signals
                    .push(observability::BehaviorSignal::ChatCompletionFinish {
                        round,
                        finish_reason: Some("length".into()),
                    });
                let reasoning = separate_reasoning.or(inline_reasoning.as_deref());
                if observability::reasoning_overflow_signature(
                    Some("length"),
                    oa_content.is_empty(),
                    reasoning.is_some(),
                    message["tool_calls"]
                        .as_array()
                        .is_some_and(|calls| !calls.is_empty()),
                ) {
                    obs.behavior_signals
                        .push(observability::BehaviorSignal::ReasoningOverflow {
                            round,
                            reasoning_overflow_detected: true,
                            continuation_attempted: false,
                            continuation_succeeded: false,
                            finish_reason: "length".into(),
                            reasoning_tokens_estimate: estimation.tokens_for_chars(
                                reasoning.map(|text| text.chars().count()).unwrap_or(0),
                            ),
                        });
                }
            }
            let text = finalize_final_text(
                generation_bounds::output_limit_notice(
                    output_recovery.stitch(oa_content),
                    round_usage,
                ),
                workspace,
                &caveats.fs_read,
                &capability_evidence,
                disclosure,
                &turn_claims,
                &verification,
            );
            if let Some(slot) = &mut end_reason {
                **slot = Some(crate::TurnEndReason::Failed);
            }
            if let Some(harness) = smart_harness {
                harness.outcome(crate::TurnEndReason::Failed, &text)?;
            }
            return Ok((text, false, accumulated_usage, hallucination_count));
        }
        // Adjudicate, nudge and return the whole continued answer (#2874).
        let oa_content = output_recovery.stitch(oa_content);
        let native_calls = message["tool_calls"].as_array();
        // Recover tool calls emitted as content instead of the native field —
        // the #1 weak-model failure (see `tool_recovery`). Mirror of the Ollama
        // loop: a local vLLM/llama.cpp server reports OpenAI-wire, so weak models
        // there drop content-emitted calls too. Recovered calls are native-shaped
        // and flow into the executor + is_hallucination path below.
        let mut recovered = if native_calls.map(|t| t.is_empty()).unwrap_or(true) {
            tool_recovery::recover_tool_calls(&oa_content)
        } else {
            tool_recovery::Recovery::default()
        };
        // A recovered call has no provider id; the harness derives one from the
        // call and the attempt that produced it (never for a provider call).
        let recovered_identities = tool_recovery::assign_ids(
            &mut recovered,
            attempt_ledger.and_then(|l| l.lock().ok().and_then(|l| l.latest_primary())),
        );
        let tool_calls: Option<&Vec<serde_json::Value>> = match native_calls {
            Some(t) if !t.is_empty() => Some(t),
            _ if !recovered.calls.is_empty() => Some(&recovered.calls),
            _ => None,
        };
        let has_tools = tool_calls.map(|tc| !tc.is_empty()).unwrap_or(false);
        let finish_reason = json["choices"][0]["finish_reason"].as_str();
        if let Some(obs) = solve_obs.as_deref_mut() {
            obs.behavior_signals
                .push(observability::BehaviorSignal::ChatCompletionFinish {
                    round,
                    finish_reason: finish_reason.map(str::to_string),
                });
        }
        // W0 (#1511): served-model + parse-status observation for the solve
        // contract — mirror of the Ollama loop above.
        if let Some(obs) = solve_obs.as_deref_mut() {
            if let Some(m) = json["model"].as_str().filter(|m| !m.is_empty()) {
                obs.served_model = Some(m.to_string());
            }
            let native = native_calls.is_some_and(|t| !t.is_empty());
            if let Some(sig) = observability::round_parse_signal(
                round,
                !oa_content.is_empty(),
                native,
                recovered.dialect,
                recovered_identities.clone(),
            ) {
                obs.parse_signals.push(sig);
            }
        }
        if debug && !recovered.calls.is_empty() {
            print_debug(
                &format!(
                    "recovered {} tool call(s) from content (non-native emission)",
                    recovered.calls.len()
                ),
                color,
            );
        }

        if debug {
            let excerpt: String = oa_content.chars().take(80).collect();
            let tc_count = tool_calls.map(|tc| tc.len()).unwrap_or(0);
            let usage_str = match round_usage {
                Some(u) => format!("{} in / {} out", u.input_tokens, u.output_tokens),
                None => "no usage".into(),
            };
            print_debug(
                &format!(
                    "round {round}: tool_calls={tc_count} usage=[{usage_str}] content={excerpt:?}"
                ),
                color,
            );
        }

        if !has_tools {
            if let Some(nudge) = nudge_classifier.empty_reply_nudge(&oa_content).filter(|_| {
                !task.trim().is_empty()
                    || mem_messages
                        .iter()
                        .any(|message| message.role == crate::Role::User)
            }) {
                if workflow_runtime.has_next_round(
                    round,
                    current_tool_round_limit,
                    workflow_grace_rounds,
                ) && retry_empty_reply(&mut messages, &mut suspicious_empty_retries, nudge)
                {
                    continue;
                }
                if let Some(slot) = &mut end_reason {
                    **slot = Some(crate::TurnEndReason::Empty);
                }
                observability::observe_harness_reply(&mut solve_obs);
                let out = finalize_final_text(
                    FinalReply::harness(NO_USABLE_ANSWER.to_owned()),
                    workspace,
                    &caveats.fs_read,
                    &capability_evidence,
                    disclosure,
                    &turn_claims,
                    &verification,
                );
                if let Some(harness) = smart_harness {
                    harness.outcome(crate::TurnEndReason::Empty, &out)?;
                }
                return Ok((out, false, accumulated_usage, hallucination_count));
            }
            if let Some(mut nudge) = capability_evidence.correction(
                &oa_content,
                &tools,
                &mut probe_correction_used,
                tools_supported
                    && workflow_runtime.has_next_round(
                        round,
                        current_tool_round_limit,
                        workflow_grace_rounds,
                    )
                    && !is_cancelled(cancel),
            ) {
                if let Some(harness) = smart_harness {
                    nudge = harness.correct_answer(&oa_content, &nudge)?;
                }
                messages.push(serde_json::json!({"role":"assistant", "content":oa_content}));
                messages.push(serde_json::json!({"role":"user", "content":nudge}));
                continue 'round_loop;
            }
            if let Some(harness) = smart_harness {
                let more = workflow_runtime.has_next_round(
                    round,
                    current_tool_round_limit,
                    workflow_grace_rounds,
                );
                let control = harness
                    .classify(&oa_content, narration_nudge_cap, more, cancel, &exposure)
                    .await?;
                let control = harness
                    .verify_answer(
                        control,
                        self_verify::Concluding {
                            exposure: &exposure,
                            messages: &messages,
                            workspace,
                            task,
                            rounds_left: more,
                            round,
                            ledger: &verification,
                            solve_obs: solve_obs.as_deref_mut(),
                        },
                        smart_verify,
                        &oa_content,
                    )
                    .await?;
                let (text, reason) = match control {
                    smart_harness::Control::Continue(nudge) => {
                        messages
                            .push(serde_json::json!({"role":"assistant", "content":oa_content}));
                        messages.push(serde_json::json!({"role":"user", "content":nudge}));
                        continue 'round_loop;
                    }
                    smart_harness::Control::Answer => (
                        FinalReply::from(oa_content.clone()),
                        crate::TurnEndReason::Completed,
                    ),
                    smart_harness::Control::Finish { text, reason } => (text, reason),
                };
                if let Some(slot) = &mut end_reason {
                    **slot = Some(reason);
                }
                let text = finalize_final_text(
                    text,
                    workspace,
                    &caveats.fs_read,
                    &capability_evidence,
                    disclosure,
                    &turn_claims,
                    &verification,
                );
                harness.outcome(reason, &text)?;
                return Ok((text, false, accumulated_usage, hallucination_count));
            }

            // Format-hallucination tracker (mirror of the Ollama loop): content
            // that looked like a tool call but couldn't be recovered is counted.
            if recovered.tool_shaped {
                hallucination_count += 1;
                if debug {
                    print_debug(
                        "format-hallucination: tool call emitted as unrecoverable text",
                        color,
                    );
                }
            }
            let content = oa_content.clone();
            if !is_cancelled(cancel)
                && readonly_completion_pending(prompt_disposition, &nudge_classifier, &content)
            {
                let more_rounds = workflow_runtime.has_next_round(
                    round,
                    current_tool_round_limit,
                    workflow_grace_rounds,
                );
                if retry_readonly_completion(
                    &mut messages,
                    &content,
                    None,
                    &mut readonly_completion_retried,
                    more_rounds,
                ) {
                    continue 'round_loop;
                }
                let out = readonly_completion_handoff(
                    &content,
                    &mut end_reason,
                    workspace,
                    &caveats.fs_read,
                    &capability_evidence,
                    disclosure,
                    &turn_claims,
                    &verification,
                );
                return Ok((out, false, accumulated_usage, hallucination_count));
            }
            if content.is_empty() && debug {
                print_debug(
                    "empty content with no tool calls — model produced nothing",
                    color,
                );
            }
            // Narrate-then-stop rescue (mirror of the Ollama loop): non-empty
            // prose with no tool call. Nudge once and continue instead of ending
            // the turn — bounded by the configured narration_nudge_cap + the round budget.
            let nudge_classification =
                (!content.is_empty()).then(|| nudge_classifier.classify(&content));
            let workflow_classifier_text = workflow_classifier_text(&messages, &content);
            let workflow_hint = nudge_classification
                .as_ref()
                .filter(|classification| classification.is_plan_update())
                .and_then(|_| {
                    workflow_steerer.plan_update_hint(&workflow_classifier_text, &exposure)
                });
            let classifier_plan_direction = nudge_classification
                .as_ref()
                .filter(|classification| classification.is_plan_update())
                .and_then(|_| nudge_classifier.direction_for(crate::NudgeClass::PlanUpdate));
            let plan_nudge_hint =
                combine_nudge_hints(classifier_plan_direction, workflow_hint.as_deref());
            if should_ground_unverified_run_command_blocker(
                &content,
                &tools,
                run_command_denial_observed,
                exec_grounding_turn,
                unverified_exec_blocker_nudges,
                workflow_runtime.has_next_round(
                    round,
                    current_tool_round_limit,
                    workflow_grace_rounds,
                ),
            ) {
                if debug {
                    print_debug(
                        "unsupported run_command blocker — requiring a ground-truth probe",
                        color,
                    );
                }
                messages.push(serde_json::json!({ "role": "assistant", "content": content }));
                messages.push(serde_json::json!({
                    "role": "user",
                    "content": format!(
                        "{} {}",
                        compress::LOOP_GUIDANCE_PREFIX,
                        run_command_ground_truth_nudge()
                    )
                }));
                unverified_exec_blocker_nudges += 1;
                continue 'round_loop;
            }
            // An empty reply is nudged too (#3652): it is not a final answer.
            if pending_plan_nudges < PENDING_PLAN_NUDGE_CAP
                && workflow_runtime.has_next_round(
                    round,
                    current_tool_round_limit,
                    workflow_grace_rounds,
                )
                && action_turn
            {
                let needs_plan_update = nudge_classification
                    .as_ref()
                    .is_some_and(|c| c.is_plan_update());
                if let Some(nudge) = pending_plan_completion_nudge(
                    step_ledger,
                    needs_plan_update,
                    plan_nudge_hint.as_deref(),
                    &exposure,
                ) {
                    if debug {
                        print_debug(
                            "active plan has unfinished steps — nudging before final answer",
                            color,
                        );
                    }
                    if !content.is_empty() {
                        messages
                            .push(serde_json::json!({ "role": "assistant", "content": content }));
                    }
                    messages.push(serde_json::json!({
                        "role": "user",
                        "content": format!("{} {}", compress::LOOP_GUIDANCE_PREFIX, nudge)
                    }));
                    pending_plan_nudges += 1;
                    continue 'round_loop;
                }
            }
            if !content.is_empty()
                && stale_file_nudges < STALE_FILE_NUDGE_CAP
                && workflow_runtime.has_next_round(
                    round,
                    current_tool_round_limit,
                    workflow_grace_rounds,
                )
                && action_nudges
                && looks_like_unverified_stale_file_blocker(&content)
            {
                if debug {
                    print_debug(
                        "unverified stale-file blocker — nudging to check ground truth",
                        color,
                    );
                }
                messages.push(serde_json::json!({ "role": "assistant", "content": content }));
                messages.push(serde_json::json!({
                    "role": "user",
                    "content": format!(
                        "{} {}",
                        compress::LOOP_GUIDANCE_PREFIX,
                        stale_file_ground_truth_nudge(&exposure)
                    ),
                }));
                stale_file_nudges += 1;
                continue 'round_loop;
            }
            if !content.is_empty()
                && narration_nudges < narration_nudge_cap
                && workflow_runtime.has_next_round(
                    round,
                    current_tool_round_limit,
                    workflow_grace_rounds,
                )
                && action_turn
                && nudge_classification
                    .as_ref()
                    .is_some_and(|c| c.is_pending_action())
            {
                if debug {
                    print_debug(
                        "narrated intent with no tool call — nudging to act and continuing",
                        color,
                    );
                }
                // #1158: ephemeral — replace the prior nudge, don't stack.
                strip_trailing_nudge_exchange(&mut messages);
                messages.push(serde_json::json!({ "role": "assistant", "content": content }));
                let direction = narration_correction(
                    narration_nudges + 1,
                    narration_nudge_cap,
                    nudge_classification.as_ref().and_then(|classification| {
                        nudge_classifier.direction_for(classification.class)
                    }),
                    step_ledger,
                    &exposure,
                );
                messages.push(serde_json::json!({
                    "role": "user",
                    "content": format!("{} {}", compress::LOOP_GUIDANCE_PREFIX, direction),
                }));
                narration_nudges += 1;
                continue 'round_loop;
            }
            // Self-verify gate (#23): the model is concluding with usable content.
            // If the workspace ships a verification (tests / a make·just·npm·cargo
            // target / a command the instruction names) it NEVER ran this turn,
            // hand it one more round to run it before we accept the finish — the
            // measured #1 capability lever (models declare done on broken
            // solutions). Gated by the action-nudge switch (`/nudge off`) and
            // capped so a model that won't verify still ends the turn. The
            // `workflow_runtime.has_next_round(round, current_tool_round_limit, workflow_grace_rounds)` guard (cursor[bot], #1483)
            // mirrors the narration/stale-file nudges: on the FINAL round a
            // verify nudge would burn the pending answer into a cap-exit with
            // zero rounds left to actually run anything — step aside and accept.
            // #2315: in the opt-in result-aware mode the same position decides
            // from observed outcomes instead (A12: one decision, three callers).
            let mut verification_stop = None;
            if verification.result_aware() && action_nudges && !content.is_empty() {
                match self_verify::conclude_turn(
                    self_verify::Concluding {
                        exposure: &exposure,
                        messages: &messages,
                        workspace,
                        task: active_task,
                        rounds_left: workflow_runtime.has_next_round(
                            round,
                            current_tool_round_limit,
                            workflow_grace_rounds,
                        ),
                        round,
                        ledger: &verification,
                        solve_obs: solve_obs.as_deref_mut(),
                    },
                    verification_nudges,
                )
                .await
                {
                    self_verify::Decision::Nudge(nudge) => {
                        strip_trailing_nudge_exchange(&mut messages);
                        messages
                            .push(serde_json::json!({ "role": "assistant", "content": content }));
                        messages.push(serde_json::json!({
                            "role": "user",
                            "content": format!("{} {}", compress::LOOP_GUIDANCE_PREFIX, nudge),
                        }));
                        verification_nudges += 1;
                        continue 'round_loop;
                    }
                    self_verify::Decision::Stop(reason) => verification_stop = Some(reason),
                    self_verify::Decision::Accept => {}
                }
            } else if self_verify::enabled()
                && action_nudges
                && self_verify_nudges < SELF_VERIFY_CAP
                && workflow_runtime.has_next_round(
                    round,
                    current_tool_round_limit,
                    workflow_grace_rounds,
                )
                && !content.is_empty()
            {
                let cmds = self_verify::commands_from_messages(&messages);
                let checks = verification
                    .applicable_checks(workspace, active_task, &cmds)
                    .await
                    .unwrap_or_default();
                if let Some(nudge) = self_verify::verify_gate_nudge(&checks, &cmds, &exposure) {
                    if debug {
                        print_debug(
                            "concluding with unrun verification — self-verify nudge",
                            color,
                        );
                    }
                    strip_trailing_nudge_exchange(&mut messages);
                    messages.push(serde_json::json!({ "role": "assistant", "content": content }));
                    messages.push(serde_json::json!({
                        "role": "user",
                        "content": format!("{} {}", compress::LOOP_GUIDANCE_PREFIX, nudge),
                    }));
                    self_verify_nudges += 1;
                    continue 'round_loop;
                }
            }
            // Phase 20 §2.2: non-empty final content is usable output —
            // report the accepted prompt before returning.
            if !content.is_empty() {
                emit_accepted(
                    &mut on_round_usage,
                    round_usage,
                    truncation_suspect,
                    round_est_raw,
                );
            }
            let accepted_reason = accepted_reply_end_reason(
                nudge_classification.as_ref(),
                action_turn,
                workflow_runtime.has_next_round(
                    round,
                    current_tool_round_limit,
                    workflow_grace_rounds,
                ),
            );
            let accepted_reason = verification_stop.unwrap_or(accepted_reason);
            if debug && accepted_reason != crate::TurnEndReason::Completed {
                print_debug(
                    &format!("no-tool reply accepted as final answer ({accepted_reason:?})"),
                    color,
                );
            }
            if let Some(slot) = &mut end_reason {
                **slot = Some(accepted_reason);
            }
            if content.is_empty() {
                let out = FinalReply::harness("(model returned an empty response — try rephrasing, or check the model with `newt doctor`)".to_string());
                let out = finalize_final_text(
                    out,
                    workspace,
                    &caveats.fs_read,
                    &capability_evidence,
                    disclosure,
                    &turn_claims,
                    &verification,
                );
                observability::observe_harness_reply(&mut solve_obs);
                return Ok((out, false, accumulated_usage, hallucination_count));
            }
            // Esc after the answer arrived: the operator asked to stop, so the
            // turn ends empty (the round-boundary contract) while the paid
            // round's usage stands.
            if is_cancelled(cancel) {
                return Ok((
                    smart_harness::cancelled(smart_harness, &mut end_reason)?,
                    false,
                    accumulated_usage,
                    hallucination_count,
                ));
            }
            // #2372: the accepted, gated `content` IS the reply. It is never
            // generated a second time for display: the host renders it (the TUI
            // prints a non-streamed reply), so what the operator sees, what the
            // caller returns and what the ledger counts are one generation.
            // #1964: the same claim check + disclosure gate as a cap-exit summary.
            let out = finalize_final_text(
                content,
                workspace,
                &caveats.fs_read,
                &capability_evidence,
                disclosure,
                &turn_claims,
                &verification,
            );
            return Ok((out, false, accumulated_usage, hallucination_count));
        }

        // Record the assistant turn (it carries the tool_calls), then VALIDATE the
        // whole batch before emitting acceptance or running any call (#1528 B4).
        // The accepted observation is emitted AFTER whole-batch validation and
        // BEFORE the first tool side effect, below.
        // #857: unknown endpoints keep the historical clean replay (no inline
        // <think> or reasoning_content). A capability-profiled reasoning backend
        // may instead retain the assistant's current-turn plan across tool rounds.
        // Some proxies omit the otherwise-required role; preparation also
        // canonicalizes that field before compression can inspect tool pairs.
        let mut assistant_turn =
            prepare_openai_assistant_replay(message, &oa_content, reasoning_replay_scope, true);
        // A recovered call was never in the provider's message, so the replayed
        // turn has no `tool_calls` for its tool result to answer. Add them, in
        // wire shape, with the derived ids; the original text stays in
        // `content` as the evidence they were derived from.
        if !recovered_identities.is_empty() {
            assistant_turn["tool_calls"] =
                serde_json::Value::Array(tool_recovery::wire_tool_calls(&recovered.calls));
        }
        messages.push(assistant_turn);
        let mut round_modified_workspace = false;
        let mut round_progress = false;
        let mut round_succeeded = false;
        let tcs = tool_calls.unwrap();
        // Phase 1 (invariant #3, BATCH level): validate the ENTIRE batch before
        // any side effect. Every OpenAI `tool_call` must have a non-empty, UNIQUE
        // `id` and a valid name/object-args; a bad sibling rejects the WHOLE batch
        // — echo the reason for each call (keyed by its id) and execute nothing,
        // so no valid call mutates the workspace ahead of an unvalidated batch.
        //
        // Some API proxies (NVIDIA inference → Anthropic backend) wrap
        // Anthropic-native tool-use blocks in the OpenAI `tool_calls` array
        // without converting the inner schema, so fall back to `name`/`input`
        // when the `function` key is absent.
        let extracted: Vec<(Option<&str>, Option<&str>, &serde_json::Value)> = tcs
            .iter()
            .map(|tc| {
                if tc["function"].is_null() {
                    (tc["id"].as_str(), tc["name"].as_str(), &tc["input"])
                } else {
                    (
                        tc["id"].as_str(),
                        tc["function"]["name"].as_str(),
                        &tc["function"]["arguments"],
                    )
                }
            })
            .collect();
        let validated = match tools::validate_tool_call_batch(&extracted, true) {
            Ok(v) => {
                uncorrelatable_batches = 0;
                Some(v)
            }
            Err(tools::BatchRejection::CorrelationImpossible(reason)) => {
                // A missing/blank/duplicate `tool_call_id`: a tool result cannot
                // be correlated. Never fabricate an id — re-ask, or abort once
                // the budget is spent.
                let reask = tools::reask_uncorrelatable(
                    &mut uncorrelatable_batches,
                    &reason,
                    smart_harness,
                    tool_events.as_deref_mut(),
                )?;
                if let Some(turn) = messages.last_mut() {
                    tools::withdraw_tool_calls(turn);
                }
                messages.push(serde_json::json!({"role": "user", "content": reask}));
                continue 'round_loop;
            }
            Err(tools::BatchRejection::ContentInvalid(reason)) => {
                uncorrelatable_batches = 0;
                if let Some(harness) = smart_harness {
                    harness.reject_tools(&reason, true)?;
                }
                // ids are valid + unique → echo a correctly keyed rejection per
                // call and re-dispatch so the model can retry.
                for tc in tcs {
                    let id = tc["id"].as_str().unwrap_or("");
                    print_synthetic_tool_result(
                        "(rejected tool-call batch)",
                        &serde_json::Value::Null,
                        workspace,
                        &reason,
                        color,
                        &completed_spill_renderer,
                    );
                    if let Some(rec) = tool_events.as_deref_mut() {
                        rec.push(crate::ToolEvent::from_call(
                            "(rejected tool-call batch)",
                            &serde_json::Value::Null,
                            false,
                            Some(0),
                        ));
                    }
                    smart_harness::push_tool_message(
                        &mut messages,
                        serde_json::json!({
                            "role": "tool",
                            "tool_call_id": id,
                            "content": format!("tool-call batch rejected before execution: {reason}"),
                        }),
                        smart_harness,
                        true,
                        "(rejected tool-call batch)",
                    )?;
                }
                None
            }
        };
        // #1528 B4: a FULLY-VALIDATED tool-call batch is usable output — emit the
        // accepted-prompt observation now, AFTER whole-batch validation and BEFORE
        // the first tool side effect below. A correlation-impossible batch aborted
        // above (early `Err`, RR2) and a content-invalid batch leaves
        // `validated == None` (RR1); neither is provider-accept evidence, so
        // neither ratchets the learned budget.
        let batch = smart_harness
            .zip(validated.as_ref())
            .map(|(harness, calls)| harness.tool_batch(calls, &messages))
            .transpose()?;
        let mut tool_warnings = Vec::new();
        if validated.is_some() {
            emit_accepted(
                &mut on_round_usage,
                round_usage,
                truncation_suspect,
                round_est_raw,
            );
            commit_tool_round_narration(
                &oa_content,
                false,
                completed_spill_renderer.as_deref(),
                color,
            );
        }
        // Phase 2: every call is valid — execute in order (empty when rejected).
        for (call_index, (tc, vc)) in tcs.iter().zip(validated.iter().flatten()).enumerate() {
            let id = vc.call_id.as_str();
            let name = vc.name.as_str();
            let mut args = vc.args.clone();
            read_history.expect_count(
                (count_client.is_some()
                    && rewrites_history
                    && smart_harness.is_none()
                    && name == "read_file")
                    .then_some(id),
            );
            announce_tool_activity(name);
            // Per-tool head: any frame from the PREVIOUS tool in this batch
            // comes down before this iteration's first writer (the debug /
            // trace echoes below print BEFORE the wired `call()` erase).
            dismiss_completed_spill(&completed_spill_renderer);
            if debug && tc["function"].is_null() {
                print_debug(
                    &format!(
                        "tool call in Anthropic-native format inside tool_calls array \
                         (no `function` key) — name={name:?}"
                    ),
                    color,
                );
            }
            if trace {
                print_trace(
                    &format!(
                        "raw tool_call element: {}",
                        serde_json::to_string(tc).unwrap_or_else(|_| "?".into())
                    ),
                    color,
                );
            }
            let mcp_handles = mcp.handles(name);
            if debug {
                print_debug(
                    &format!("dispatching tool name={name:?} mcp_handles={mcp_handles}"),
                    color,
                );
            }
            let bound_user_tool = exposure.is_bound_user_tool(name);
            if !bound_user_tool && is_hallucination(name, &args) {
                hallucination_count += 1;
            }
            // Check the brief before #2637 reuses an unchanged bare read.
            let early = repeat_calls.before_dispatch(
                name,
                &mut args,
                &exposure,
                ReadScope { workspace, caveats },
            );
            if let Ok(Some(content)) = early {
                print_synthetic_tool_result(
                    name,
                    &args,
                    workspace,
                    &content,
                    color,
                    &completed_spill_renderer,
                );
                if let Some(rec) = tool_events.as_deref_mut() {
                    rec.push(crate::ToolEvent::from_cache(name, &args));
                }
                let offloaded =
                    maybe_offload_tool_result(name, content, tool_offload, spill_store, disclosure);
                smart_harness::push_tool_resolution(
                    &mut messages,
                    serde_json::json!({
                        "role": "tool",
                        "tool_call_id": id,
                        "content": offloaded,
                    }),
                    batch.as_ref(),
                    call_index,
                )?;
                continue;
            }
            // A host refusal or repeat guidance (#771) resolves this call without running it.
            if let Err(steer) = early {
                print_synthetic_tool_result(
                    name,
                    &args,
                    workspace,
                    &steer,
                    color,
                    &completed_spill_renderer,
                );
                if let Some(rec) = tool_events.as_deref_mut() {
                    rec.push(crate::ToolEvent::from_call(name, &args, false, Some(0)));
                }
                smart_harness::push_tool_resolution(
                    &mut messages,
                    serde_json::json!({
                        "role": "tool",
                        "tool_call_id": id,
                        "content": steer,
                    }),
                    batch.as_ref(),
                    call_index,
                )?;
                continue;
            }
            let invocation = batch
                .as_ref()
                .map(|batch| batch.start(call_index, disclosure))
                .transpose()?;
            record_organic_note_use(name, &note_sink, &mut note_nudge);
            let workspace_change = std::sync::OnceLock::new();
            // retry technique: snapshot the file's pre-write bytes before the
            // write tool runs, so the post-turn gate can revert exactly newt's writes.
            ledger_note_write(write_ledger, name, &args, workspace);
            let tool_t0 = attribution::ToolTimer::start();
            let execution = std::sync::OnceLock::new();
            let retry_authorized = std::sync::OnceLock::new();
            let routed_to = std::sync::OnceLock::new();
            let read_progress = std::sync::OnceLock::new();
            let governed_pr = std::sync::OnceLock::new();
            let governed_publication = std::sync::OnceLock::new();
            let report_capture = std::sync::Mutex::new(observed_report::Capture::default());
            let command_directory = std::sync::OnceLock::new();
            let attribution_epoch =
                AttributionEpoch::new(attribution, git_tool, &round_model, name);
            // #727: intercept the read-only budget self-read (see the Ollama path).
            // OpenAI-compatible endpoints do not receive `num_ctx`, but a local
            // endpoint's operator-declared window still provides the displayed
            // input ceiling. Cloud endpoints normally leave it unset.
            let mut reply_room = None;
            let result = if tools::is_context_remaining_call(name) {
                let report = budget::render_context_budget(
                    prompt_tracker.current(&messages, Some(&tools), cal, estimation),
                    effective_input_ceiling,
                    num_ctx,
                    input_ceiling_pct,
                    low_budget_pct,
                );
                let report = tools::member_hook::redact_result(name, &args, report);
                if let Some(invocation) = &invocation {
                    invocation.host();
                    invocation.observe(&report, None, spill_store)?;
                }
                print_synthetic_tool_result(
                    name,
                    &args,
                    workspace,
                    &report,
                    color,
                    &completed_spill_renderer,
                );
                report
            } else {
                // #1947: distil the ledger BEFORE the call. What a
                // `render_report` in THIS call can be checked against is what
                // the turn has already done — the events for this very call
                // are pushed after it returns.
                let tool_evidence = tool_events
                    .as_deref()
                    .map(|e| capability_check::Evidence::from_events(e));
                let Some(result) = tools::execute_tool_with_collaborators(
                    name,
                    &args,
                    workspace,
                    color,
                    tool_output_lines,
                    caveats,
                    mcp,
                    tools::ToolCollaborators {
                        #[cfg(test)]
                        command_probe: None,
                        command_budget,
                        shell_dialect,
                        read_history: Some(&mut read_history),
                        read_room: openai_chat_wire_messages(&messages)
                            .ok()
                            .and_then(|wire| {
                                send_budget::tool_result_room(
                                    authoritative_request_budget(
                                        send_budget,
                                        send_budget_authoritative,
                                        mid_loop_trim_tokens,
                                    ),
                                    send_budget::committed_request_tokens(
                                        &wire,
                                        tools_supported.then_some(&tools),
                                        estimation,
                                    ),
                                    loop_added_tokens(
                                        NextSend::after(
                                            &workflow_runtime,
                                            workflow_runtime.consecutive_read_only_rounds,
                                            action_nudges,
                                        ),
                                        step_ledger,
                                        &exposure,
                                        prompt_disposition,
                                        estimation,
                                    ),
                                    send_budget::TriggerFit::new(
                                        full_message_request_pressure_tokens(
                                            prompt_tracker.current(
                                                &messages,
                                                tools_supported.then_some(&tools),
                                                cal,
                                                estimation,
                                            ),
                                            &messages,
                                            tools_supported.then_some(&tools),
                                            cal,
                                            estimation,
                                        ),
                                        messages.len(),
                                        [
                                            authoritative_request_budget(
                                                send_budget,
                                                send_budget_authoritative,
                                                mid_loop_trim_tokens,
                                            ),
                                            mid_loop_trim_tokens,
                                            send_budget,
                                        ],
                                        compaction_trigger_policy,
                                        mid_loop_trim_threshold,
                                    ),
                                    cal,
                                    estimation,
                                )
                            })
                            .map(|room| room.for_turn(exposure.windowed_headless, &mut reply_room)),
                        default_command_cwd,
                        worktree_session,
                        invocation: invocation.as_ref(),
                        build_check_cmd: build_check_cmd.as_deref(),
                        tool_evidence: tool_evidence.as_ref(),
                        reader_source,
                        // Reborrow + re-coerce: shortens the trait-object
                        // lifetime to this call (Option<&mut dyn _> is
                        // invariant, so the longer ChatCtx lifetime can't
                        // unify directly).
                        note_sink: note_sink
                            .as_deref_mut()
                            .map(|s| &mut *s as &mut dyn NoteSink),
                        recall_source,
                        memory_source,
                        prompt_context: Some(prompt_context),
                        artifact_context,
                        artifact_sink,
                        // #263 prompted grants — same reborrow pattern.
                        permission_gate: permission_gate
                            .as_deref_mut()
                            .map(|g| &mut *g as &mut dyn PermissionGate),
                        exec_floor,
                        git_tool,
                        scratchpad_store,
                        code_search,
                        where_is,
                        nav,
                        experience_store,
                        step_ledger,
                        devops_pane,
                        herdr_panes,
                        herding,
                        operating_mode_control,
                        plan_mode_control,
                        plan_draft_sink,
                        spill_store,
                        persona_tools,
                        hidden_tools: Some(&hidden_tools),
                        live_output: live_output.clone(),
                        completed_spill_renderer: completed_spill_renderer.clone(),
                        execution: Some(&execution),
                        workspace_change: Some(&workspace_change),
                        retry_authorized: Some(&retry_authorized),
                        read_progress: Some(&read_progress),
                        interrupted_output: None,
                        cancel: None,
                        governed_pr: Some(&governed_pr),
                        governed_publication: Some(&governed_publication),
                        report_capture: Some(&report_capture),
                        command_directory: Some(&command_directory),
                        routed_to: Some(&routed_to),
                        pending_rerun: Some(&mut pending_rerun),
                    },
                    tool_offload,
                    prompt_disposition,
                    cancel,
                )
                .await?
                else {
                    return Ok((
                        smart_harness::cancelled(smart_harness, &mut end_reason)?,
                        false,
                        accumulated_usage,
                        hallucination_count,
                    ));
                };
                result
            };
            if debug {
                // This line lands directly below the viewport `result` just
                // painted — take the frame down first or its later rewind
                // erases this line and strands frame rows.
                dismiss_completed_spill(&completed_spill_renderer);
                let excerpt: String = result.chars().take(120).collect();
                print_debug(&format!("tool result: {excerpt:?}"), color);
            }
            // 17.6: record the call for the turn's events column (mirrors
            // the Ollama path) — digested args, duration as a display claim.
            // Step 27.3/#771: classify once; remember repeat-steered outcomes
            // (mirrors Ollama path).
            let ok = tools::tool_ok(&result, execution.get().copied());
            round_succeeded |= ok;
            attribution_epoch.finish(&args, ok);
            run_command_denial_observed |= run_command_result_is_denial(name, ok, &result);
            capability_evidence.record(name, ok, execution.get().copied());
            let (before_change, after_change) = workspace_change.get().copied().unzip();
            let changed = workflow_runtime.record_workspace_change(before_change, after_change);
            round_modified_workspace |= ok && changed;
            round_progress |= read_progress
                .get()
                .map(|evidence| {
                    evidence.is_some_and(|id| workflow_runtime.observed_results.insert(id))
                })
                .unwrap_or_else(|| {
                    workflow_runtime.record_observation(
                        name,
                        &args,
                        &result,
                        ok,
                        execution.get().copied(),
                        routed_to.get(),
                    )
                });
            repeat_calls.record(
                name,
                &args,
                ok,
                &result,
                execution.get().copied(),
                ReadScope { workspace, caveats },
            );
            repeat_calls.permit_authorized_retry(name, &args, &retry_authorized);
            // #3680: the same failure reached by a different command.
            let note = repeat_calls.same_failure_note(
                name,
                &args,
                ok,
                &result,
                execution.get().copied(),
                after_change,
            );
            let result = result + &note;
            append_clean_build_warning(
                if batch.is_some() {
                    &mut tool_warnings
                } else {
                    &mut messages
                },
                &mut clean_build,
                &args,
                None,
            )?;
            record_completed_tool_event(
                &mut tool_events,
                name,
                &args,
                ok,
                execution.get().copied(),
                tool_t0,
            );
            turn_claims.observe_report(
                workspace,
                &caveats.fs_read,
                &report_capture.lock().expect("report capture"),
                execution.get().copied(),
                governed_pr.get(),
            );
            if let Some(outcome) = governed_pr.get() {
                verification.record_publication_outcome(outcome);
            }
            if ok {
                if let Some(directory) = command_directory.get() {
                    verification.record_command_directory(directory);
                }
            }
            verification
                .observe_routed(
                    name,
                    &args,
                    ok,
                    execution.get().copied(),
                    workspace,
                    routed_to.get(),
                )
                .await;
            if !bound_user_tool {
                record_phantom_reach(&mut phantom_reaches, name, &args, &result, ok);
            }
            // #867 Part A: ledger verified paths (see the Ollama path).
            observed_paths.record(&result, &mut observed_resolver);
            let result =
                tools::output_budget::fit_turn_result(name, result, reply_room, spill_store);
            smart_harness::push_tool_return(
                &mut messages,
                serde_json::json!({
                    "role": "tool",
                    "tool_call_id": id,
                    // Step 26.3 (#584): see the Ollama path.
                    "content": smart_harness::tool_result(name, result, tool_offload, spill_store, disclosure, invocation.as_ref())?,
                }),
                invocation.as_ref(),
            )?;
            if let Some((reason, notice)) =
                repeat_calls.record_publication(&args, governed_publication.into_inner())
            {
                dismiss_completed_spill(&completed_spill_renderer);
                no_progress_gate!(@stop
                    reason, notice,
                    end_reason, solve_obs, accumulated_usage, hallucination_count, smart_harness,
                    (workspace, &caveats.fs_read, &capability_evidence, disclosure, &turn_claims, &verification),
                    |harness| harness.record_messages(&messages)?
                );
            }
        }
        // A reviewer's `submit_verdict` ends its turn once the round's calls ran.
        if let Some(reply) = shepherd::verdict_call::ends_turn(&oa_content) {
            dismiss_completed_spill(&completed_spill_renderer);
            no_progress_gate!(@stop_reply
                crate::TurnEndReason::Completed, reply,
                end_reason, solve_obs, accumulated_usage, hallucination_count, smart_harness,
                (workspace, &caveats.fs_read, &capability_evidence, disclosure, &turn_claims, &verification),
                |harness| harness.record_messages(&messages)?
            );
        }
        for message in tool_warnings {
            smart_harness::push_tool_message(
                &mut messages,
                message,
                smart_harness,
                true,
                "build guidance",
            )?;
        }
        if let Some(harness) = smart_harness {
            harness.record_messages(&messages)?;
        }
        if round_succeeded {
            output_recovery.completed_tool_round();
        }
        workflow_runtime.record_round_outcome(round_modified_workspace, round_progress);
        if let Some(text) = pending_plan_approval_handoff(
            plan_mode_control,
            PlanRoundFacts {
                disposition: prompt_disposition,
                step_ledger,
                plan_at_turn_start: &plan_at_turn_start,
                progressed: round_modified_workspace || round_progress,
            },
            smart_harness,
            cancel,
            &mut end_reason,
        )? {
            dismiss_completed_spill(&completed_spill_renderer);
            let text = finalize_final_text(
                FinalReply::harness(text),
                workspace,
                &caveats.fs_read,
                &capability_evidence,
                disclosure,
                &turn_claims,
                &verification,
            );
            return Ok((text, false, accumulated_usage, hallucination_count));
        }
    }

    // Reached the round cap; the last tool's completed viewport is still up
    // and nothing has written since — dismiss before any summary output.
    dismiss_completed_spill(&completed_spill_renderer);
    // Trim the message list and make ONE final
    // tools-disabled completion (matches the Ollama path).
    let protected_head = protected_prompt_head_len(&messages, prompt_read::ACTIVE_PROMPT_PREFIX);
    let replay_protected_tail_len =
        compress::protected_reasoning_tail_len(&messages, reasoning_replay_scope);
    let trimmed = trim_for_summary(&messages, protected_head, 6.max(replay_protected_tail_len));
    // Step 27.5: salvage progress + failed-call count (matches the Ollama path).
    let progress = cap_exit_progress(worktree_session, step_ledger, scratchpad_store);
    // #2374: a failed check at the round limit is a scored repair exhaustion.
    let cap_reason = verification
        .cap_exit_reason(
            workspace,
            if smart_harness.is_some() {
                smart_verify
            } else {
                action_nudges
            },
            current_tool_round_limit,
            solve_obs.as_deref_mut(),
            &exposure,
        )
        .await;
    if let Some(hit) = &mut round_cap_hit {
        **hit = true;
    }
    if let Some(harness) = smart_harness {
        harness.record_messages(&messages)?;
        let text = cap_exit_fallback(
            current_tool_round_limit,
            accumulated_usage,
            repeat_calls.total_failures(),
            progress.as_deref(),
        );
        let text = finalize_final_text(
            text,
            workspace,
            &caveats.fs_read,
            &capability_evidence,
            disclosure,
            &turn_claims,
            &verification,
        );
        harness.outcome(cap_reason, &text)?;
        if let Some(slot) = &mut end_reason {
            **slot = Some(cap_reason);
        }
        return Ok((text, false, accumulated_usage, hallucination_count));
    }

    let cap = CapExit {
        max_tool_rounds: current_tool_round_limit,
        accumulated: accumulated_usage,
        wasted_calls: repeat_calls.total_failures(),
        progress,
        observed: observed_paths.into_vec(),
        request_budget: authoritative_request_budget(
            send_budget,
            send_budget_authoritative,
            mid_loop_trim_tokens,
        ),
        calibration: cal,
        estimation,
        ollama_options: None,
        prompt_measurement: Default::default(),
        fell_back: Default::default(),
    };
    let summary = final_summary_openai(
        (count_client.as_ref(), &stream_client),
        &chat_url,
        model,
        api_key,
        trimmed,
        generation_policy,
        generation_window,
        &cap,
        attempts,
        report_sink,
    );
    let Some(result) = cancellable(cancel, summary).await else {
        cap.learn_measurement(compress_state)?;
        return Ok((
            smart_harness::cancelled(smart_harness, &mut end_reason)?,
            false,
            accumulated_usage,
            hallucination_count,
        ));
    };
    let (text, streamed, usage) = cap.recover_rejection(
        result,
        &mut solve_obs,
        compress_state,
        current_tool_round_limit,
        cw_retries + 1,
    )?;
    let text = finalize_final_text(
        text,
        workspace,
        &caveats.fs_read,
        &capability_evidence,
        disclosure,
        &turn_claims,
        &verification,
    );
    if let Some(slot) = &mut end_reason {
        **slot = Some(cap_reason);
    }
    Ok((text, streamed, usage, hallucination_count))
}
