// ── OpenAI Responses API (`POST /v1/responses`) ────────────────────────────
//
// Extracted verbatim from `mod.rs` (PR #3996 pattern): the whole Responses-API
// wire path — request shaping, dispatch, attempt accounting, and cw-400
// recovery. No logic changes.

use super::*; // ── OpenAI Responses API (`POST /v1/responses`) ────────────────────────────
              // ── OpenAI Responses API (`POST /v1/responses`) ────────────────────────────
              //
              // The newer OpenAI surface. Models like `gpt-5-codex` are served ONLY here and
              // 404 on `/v1/chat/completions`. The request/response shapes differ (input vs
              // messages, instructions vs system message, a flatter tool schema, `output[]`
              // items vs `choices`, `input_tokens`/`output_tokens` usage), so this is a
              // parallel — deliberately leaner — loop. Selected per backend via
              // `api = "responses"` (surfaced to the loop as `NEWT_OPENAI_API`). Non-streaming
              // in v1 (matching the chat path's UX). Reactive context-window-400 recovery is
              // now present here too (#1528): a hard cw-400 learns the true window, tightens a
              // monotone input ceiling, compacts the running history through the shared
              // `compress::compress` (via `responses_compaction`), and re-dispatches — bounded
              // to 2 recoveries. The remaining #1528 follow-ups are PROACTIVE mid-loop
              // compaction (compact before overflow) and usage-learning ceiling raises.

/// `true` when the active OpenAI backend selected the Responses API
/// Used only for the legacy constructor default; explicit hosts supply typed API.
pub(crate) fn responses_api_selected() -> bool {
    std::env::var("NEWT_OPENAI_API")
        .ok()
        .is_some_and(|v| v.eq_ignore_ascii_case("responses"))
}

/// Serialize only the effort admitted by the captured Responses policy.
pub(crate) fn responses_reasoning_field(
    effort: Option<crate::model_card::ReasoningEffort>,
) -> Option<serde_json::Value> {
    effort.map(|value| serde_json::json!({ "effort": value }))
}

/// Translate the chat/completions tool array (`{type:function,
/// function:{name,…}}` elements, as returned by `merged_tool_definitions`) to
/// the Responses API's flatter `{type:function, name, description, parameters}`.
/// An already-flat (or unknown) element passes through.
pub(crate) fn tools_to_responses(tools: &serde_json::Value) -> Vec<serde_json::Value> {
    tools
        .as_array()
        .map(|arr| {
            arr.iter()
                .map(|t| {
                    let f = &t["function"];
                    if f.is_object() {
                        // `parameters` is copied wholesale, so `required` /
                        // `additionalProperties` / nested schemas keep their exact
                        // validation semantics.
                        let mut tool = serde_json::json!({
                            "type": "function",
                            "name": f["name"],
                            "description": f["description"],
                            "parameters": f["parameters"],
                        });
                        // #1526 (invariant #6): a schema conversion must not
                        // silently change validation semantics. Chat Completions
                        // puts `strict` on the `function` object; the Responses API
                        // puts it at the tool's TOP level. Dropping it would
                        // downgrade a strict schema (additionalProperties:false +
                        // all-required enforced) to permissive — so the model could
                        // send args the strict schema rejects. Carry it through
                        // verbatim; absent stays absent (no spurious strictness).
                        if let Some(strict) = f.get("strict").filter(|s| !s.is_null()) {
                            tool["strict"] = strict.clone();
                        }
                        tool
                    } else {
                        t.clone()
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Extract `(assistant_text, function_call_items, echo_items)` from a Responses
/// reply's `output[]`. `text` is the concatenation of `output_text` parts inside
/// `message` items. `function_call_items` are the calls the loop executes.
/// `echo_items` is the ordered subsequence of `reasoning` AND `function_call`
/// items that must be echoed VERBATIM into the next request's `input`: a
/// reasoning model (gpt-5.6-sol, gpt-5-codex) pairs each `function_call` with a
/// preceding `reasoning` item (`rs_…`) and 400s ("function_call … without its
/// required 'reasoning' item") if the call is sent back without it. Preserving
/// original order keeps each reasoning item adjacent to its call. Falls back to a
/// flattened top-level `output_text` if the structured walk found no text.
/// The OpenAI **Responses API** agentic loop (`POST {endpoint}/v1/responses`).
/// Parallel to [`openai_chat_complete`] but over the Responses shapes, for
/// models served only there (`gpt-5-codex`). Non-streaming; selected via
/// `api = "responses"`.
///
/// ## Long-turn budgeting: fail-closed ceiling + reactive cw-400 recovery
///
/// This loop enforces a configured context window as a local ceiling and
/// reserves output headroom (`BHV-CONTEXT-001`), refusing an over-budget request
/// **before** dispatch. On top of that (#1528 slice 1) it now mirrors the Chat
/// Completions path's **reactive** context-limit survival: a hard context-window
/// 400 learns the endpoint's true window (`recover_cw_400`), tightens a
/// **monotonically** shrinking learned input ceiling, **compacts** the running
/// history to fit through the shared [`compress`] pipeline (bridged in/out of the
/// Responses `input` shape by [`responses_compaction`], and reported through
/// `on_round_usage` / `compress_state`), and **re-dispatches** — bounded to 2
/// recoveries, after which the raw 400 surfaces. A numberless overflow falls back
/// to a derived cap. So a long tool turn that overflows now compacts and
/// continues instead of failing (still never a silent truncation).
///
/// Remaining #1528 follow-ups (NOT in this slice): **proactive** mid-loop
/// compaction (compact *before* the overflow, driven by the mid-loop trim
/// threshold) and **usage-learning** acceptance-side ceiling *raises* (an
/// `on_round_usage` `Accepted` widening the budget on proven-good rounds).
pub async fn openai_responses_complete(
    ctx: ChatCtx<'_>,
    mcp: &mut dyn McpTools,
) -> anyhow::Result<(String, bool, Option<crate::TokenUsage>, u32)> {
    openai_responses_complete_with_prompt(ctx, None, None, mcp).await
}

pub async fn openai_responses_complete_with_prompt(
    ctx: ChatCtx<'_>,
    turn_prompt_context: Option<&crate::TurnPromptContext>,
    prompt_source: Option<&dyn PromptSource>,
    mcp: &mut dyn McpTools,
) -> anyhow::Result<(String, bool, Option<crate::TokenUsage>, u32)> {
    openai_responses_complete_with_prompt_and_artifacts(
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

fn responses_source_messages(
    instructions: Option<&str>,
    input: &[serde_json::Value],
) -> Vec<serde_json::Value> {
    let mut messages = Vec::with_capacity(input.len() + 1);
    if let Some(text) = instructions {
        messages.push(serde_json::json!({"role":"system", "content":text}));
    }
    messages.extend_from_slice(input);
    messages
}

/// One retrying Responses dispatch: POST the VALIDATED body, classify + retry
/// transient transport failures via [`with_backoff_notify_error`], surface a typed
/// HTTP-status error, and parse the JSON body. BOTH the per-round loop and the final
/// tools-disabled summary go through this, so a transient 500 / timeout /
/// connection reset on the LAST request no longer discards the turn after every
/// tool round was already spent — the summary retries like any other round.
///
/// #1528 B5: this takes a [`ValidatedResponsesRequest`] — a newtype with no public
/// constructor other than a successful [`validate_responses_request`] — so an
/// unvalidated `serde_json::Value` body cannot compile its way to `POST /v1/responses`.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn dispatch_responses_json<'a>(
    client: &reqwest::Client,
    url: &str,
    api_key: Option<&str>,
    validated: &responses_wire_validation::ValidatedResponsesRequest,
    retry: &RetryPolicy,
    color: bool,
    smart_harness: Option<(&smart_harness::SmartHarness, &[serde_json::Value])>,
    attempts: Option<attempt_capture::AttemptScope<'a>>,
) -> anyhow::Result<(serde_json::Value, Option<attempt_capture::Attempt<'a>>)> {
    let body = validated.body();
    let body_bytes = smart_harness
        .map(|(h, messages)| h.prepare_with_messages(body, "responses", messages))
        .transpose()?;
    dispatch_with_decoder(
        retry,
        attempts,
        || async {
            let mut req = match &body_bytes {
                Some(bytes) => client
                    .post(url)
                    .header(reqwest::header::CONTENT_TYPE, "application/json")
                    .body(bytes.clone()),
                None => client.post(url).json(body),
            };
            if let Some(key) = api_key {
                req = req.bearer_auth(key);
            }
            Ok(req)
        },
        // Keep the status prefix exact: retry classification reads the message.
        "inference endpoint",
        |attempt, delay, error| {
            print_retry_indicator(attempt, retry.max_retries, delay, error, color);
        },
        smart_harness.map(|(h, _)| h),
        |bytes| Ok(serde_json::from_slice(bytes)?),
    )
    .await
}

/// Send with retries and decode. With an attempt scope, every try is one
/// recorded attempt; the caller completes the returned attempt with the usage
/// it extracts, because only it knows the wire's usage shape.
pub(crate) async fn dispatch_with_decoder<'a, Fut>(
    retry: &RetryPolicy,
    attempts: Option<attempt_capture::AttemptScope<'a>>,
    request: impl Fn() -> Fut,
    http_error_prefix: &str,
    on_retry: impl FnMut(u32, std::time::Duration, &anyhow::Error),
    smart_harness: Option<&smart_harness::SmartHarness>,
    decode: fn(&[u8]) -> anyhow::Result<serde_json::Value>,
) -> anyhow::Result<(serde_json::Value, Option<attempt_capture::Attempt<'a>>)>
where
    Fut: std::future::Future<Output = anyhow::Result<reqwest::RequestBuilder>>,
{
    with_backoff_notify_error(
        retry,
        || async {
            // Typed classification at the source (W0 #1511).
            let (resp, attempt) =
                attempt_capture::send(attempts, "primary", request().await?, "request failed")
                    .await?;
            let json = smart_harness::response_with_decoder(
                resp,
                smart_harness,
                http_error_prefix,
                decode,
            )
            .await
            .inspect_err(|error| attempt_capture::failed(attempt.as_ref(), error))?;
            Ok((json, attempt))
        },
        on_retry,
    )
    .await
}

/// Record a decoded 2xx Responses reply's attempt by the #2313 state rule: a
/// complete terminal response is ok whatever its content shape — an answer, a
/// refusal, a truncation (`incomplete`), or content the loop rejects: a mixed
/// refusal and tool calls (whatever the status, since it is real output), or
/// malformed content under status `completed`. A failed, provider-error or
/// non-terminal body is failed, and so is a body with neither a status nor any
/// output: that is not a Responses reply at all. How the loop handles the content is
/// separate from the attempt state. The usage the body reported attaches either
/// way.
fn complete_responses_attempt(
    attempt: Option<&attempt_capture::Attempt<'_>>,
    json: &serde_json::Value,
    decoded: &Result<
        crate::responses_wire::DecodedResponse,
        crate::responses_wire::ResponseDecodeError,
    >,
) {
    use crate::attempts::AttemptState;
    use crate::responses_wire::ResponseDecodeError as E;
    // Every variant is named, so a new one cannot default to ok.
    let state = match decoded {
        Ok(_)
        | Err(E::Refused { .. } | E::Incomplete { .. } | E::MixedRefusalAndToolCalls { .. }) => {
            AttemptState::Ok
        }
        Err(E::Malformed(_)) if json["status"].as_str() == Some("completed") => AttemptState::Ok,
        Err(E::Malformed(_) | E::ProviderError(_) | E::Failed(_) | E::NonTerminal(_)) => {
            AttemptState::Failed
        }
    };
    attempt_capture::finish(
        attempt,
        state,
        crate::responses_wire::decode_usage(&json["usage"]),
    );
}

pub(crate) async fn openai_responses_complete_with_prompt_and_artifacts(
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
        cognition,
        chat_completions_capability: _,
        responses_capability,
        openai_api: _,
        output_allowance,
        overflow_retry: _,
        attempt_ledger,
        reasoning_replay_scope: _,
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
        // #727: bound (not `_`) so get_context_remaining can report the budget;
        // on the Responses wire num_ctx is normally unset (cloud), so the report
        // is honestly ceiling-less.
        num_ctx,
        connect_timeout_secs,
        inference_timeout_secs,
        mid_loop_trim_threshold: _,
        compaction_trigger_policy: _,
        mid_loop_trim_tokens,
        max_ok_input,
        reader_source,
        build_check_cmd,
        safe_context,
        output_ceiling: _,
        // #1528: activated — the Responses loop now recovers a hard cw-400 by
        // learning the window, tightening a monotone ceiling, compacting via the
        // shared `compress::compress`, and re-dispatching (bounded to 2).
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
        // #727: bound for the get_context_remaining used-token estimate.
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
        // The Responses wire carries reasoning in its own items, never as a
        // lone leading `</think>` closer, so the declared #528 shape does not
        // apply. Bound and ignored rather than dropped from the pattern: a
        // future field added to ChatCtx then fails HERE, forcing a decision
        // about what it means for this wire instead of silently defaulting.
        emits_leading_reasoning: _,
    } = ctx;
    let mut generation_window = num_ctx;
    let generation_policy = generation_policy::GenerationPolicy::resolve_responses(
        cognition,
        output_allowance,
        &responses_capability,
    )?;
    if let Some(obs) = solve_obs.as_deref_mut() {
        obs.responses_capability = Some(responses_capability);
        obs.reasoning_effort = generation_policy.reasoning_effort;
    }
    // Any completed viewport this turn paints must not outlive the turn's
    // bookkeeping: on EVERY exit (return, `?`, cancel, panic) the guard
    // discards it — without terminal writes — so a stale rewind can never
    // replay over a later turn's prompt.
    let _completed_spill_guard = CompletedSpillDismissGuard(&completed_spill_renderer);
    if let Some(harness) = smart_harness {
        harness.start_turn()?;
    }
    // Smart mode retains full tool output before the existing shell cap runs.
    let spill_store = smart_harness.map(|h| h.spill_store()).or(spill_store);
    let tool_offload = tool_offload || smart_harness.is_some();
    let smart_verify = action_nudges && prompt_disposition == PromptDisposition::Act;
    let action_nudges = action_nudges && smart_harness.is_none();
    let max_tool_rounds = prompt_disposition.tool_round_limit(max_tool_rounds);
    // #1528: headless callers may pass no session state — fall back to a local
    // one so the cw-400 recovery's `compress::compress` always has anti-thrash
    // state to consult (mirrors the Chat Completions path).
    let mut local_compress_state = CompressState::new();
    let compress_state = match compress_state {
        Some(s) => s,
        None => &mut local_compress_state,
    };

    let client = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(connect_timeout_secs))
        .read_timeout(std::time::Duration::from_secs(inference_timeout_secs))
        .build()?;
    let responses_url = format!("{}/v1/responses", url.trim_end_matches('/'));
    let retry = tui_retry_policy(url);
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
    let mut msgs_json: Vec<serde_json::Value> = mem_messages
        .iter()
        .map(|m| serde_json::json!({"role": m.role.as_str(), "content": m.content}))
        .collect();
    if let Some(harness) = smart_harness {
        msgs_json = harness.initial_messages(msgs_json)?;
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
    prompt_read::ensure_active_prompt_card(
        &mut msgs_json,
        prompt_context,
        prompt_intake,
        &exposure,
    );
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
    let exec_grounding_turn = action_nudges && prompt_disposition == PromptDisposition::Act;
    let (mut instructions, mut input) = crate::responses_wire::build_responses_input(&msgs_json);
    // Smart preflight, pin registration and composition must all see the same
    // canonical sources. Split system instructions only in the wire renderer.
    if smart_harness.is_some() {
        if let Some(text) = instructions.take() {
            input.insert(0, serde_json::json!({"role":"system", "content":text}));
        }
    }
    // #TEC Pass 1: exposure stage on the chat-shaped catalog before it is
    // projected to Responses tools, so the estimate and the wire agree.
    // Identity under `ExposureProfile::Full`. The send budget is computed just
    // below on this wire, so derive the live budget inline here.
    // #1526 (invariant #4): the configured context window is a LOCAL safety
    // limit even though the Responses wire never carries `num_ctx` (provider-side
    // limits). Derive its input ceiling here and thread it through every local
    // budget below, so a request that would overflow a declared window is refused
    // pre-dispatch instead of relying solely on a reactive 400 / silent
    // truncation. `None` num_ctx (the cloud default) resolves to `None` and
    // leaves the prior behaviour unchanged.
    //
    // R4: RESERVE local output headroom in the ceiling. This wire sends no
    // `max_output_tokens`, but a configured window must still leave room for the
    // model's generation — else the input ceiling over-counts and a long turn
    // refuses with no headroom. Reserve uses the cognition dial directly (opt-in:
    // `None` cognition reserves nothing), so a declared window now composes with
    // the output reserve exactly as the Chat Completions path does.
    // #1526 (invariant #4) + #1528: ONE budget state is the single source of
    // truth for this loop's context budget — the declared-window hard ceiling,
    // the soft send budget, the monotone learned ceiling, and the authoritative
    // preflight refusal budget all derive from it (see `ResponsesBudgetState`).
    // It reserves local output headroom via the cognition dial (this wire sends
    // no `max_output_tokens`) so a declared window composes with the reserve
    // exactly as the Chat Completions path does; `None` num_ctx (the cloud
    // default) stays ceiling-less, leaving hosted OpenAI unchanged.
    //
    // NOTE (out of #1528 B1 scope): the Ollama (~1363) and Chat Completions
    // (~4887) loops rebuild this identical trio inline and differ ONLY in the
    // output-reserve argument — the sibling duplication this state is designed to
    // absorb next (one-issue-one-PR).
    let mut budget_state = resolve_responses_budget(
        num_ctx,
        safe_context,
        max_ok_input,
        mid_loop_trim_tokens,
        input_ceiling_pct,
        None,
        generation_policy.output_allowance,
    );
    observability::observe_output_allowance(&mut solve_obs, budget_state.output_reserve(), false);
    let (tools_chat, hidden_tools) = tool_set::derive_tool_set(&tool_set::ToolSetInputs {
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
        exposure_budget_tokens: budget_state.exposure_budget(),
        estimation,
        openai_compatible: true,
    });
    let mut tools_chat = tools_chat;
    let mut tools = tools_to_responses(&tools_chat);
    let mut tools_for_estimate = serde_json::Value::Array(tools.clone());
    let mut cal = compress_state.calibration.ratio(estimate_ratio);
    // #1528: real-token schema overhead of the EXPOSED tool set — subtracted from
    // a recovered input cap before the compaction budget is converted back to
    // chars/4 currency, so the compacted history leaves room for the tool schemas
    // that ride every request. Known only after exposure, so it is set on the
    // state here (mirrors the Chat Completions path's `tool_tokens_real`).
    budget_state.set_tool_schema_tokens(calibrate_up(
        estimate_value_tokens(&tools_for_estimate, estimation),
        cal,
    ));
    // #1528: consecutive context-window recoveries (parse limit → tighten
    // → compact → redispatch), bounded to 2 until a generation succeeds.
    let mut cw_retries: u32 = 0;
    let mut output_recovery = output_limit_recovery::Recovery::default();
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    preflight_irreducible_request(
        &msgs_json,
        Some(&tools_for_estimate),
        budget_state.actionable_input_budget(),
        cal,
        estimation,
        model,
    )?;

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
    let mut tools_supported = true;
    let mut tools_unsupported_notified = false;
    let mut unverified_exec_blocker_nudges: usize = 0;
    let mut run_command_denial_observed = false;
    // #2628: see the primary loop declaration above for the invariant.
    let mut pending_rerun: Option<tools::PendingRerun> = None;
    let mut capability_evidence = capability_check::Evidence::default();
    let mut probe_correction_used = false;
    let mut readonly_completion_retried = false;
    let mut suspicious_empty_retries = 0;
    let nudge_classifier = crate::NudgeClassifier::load_default();
    // Keep the same cap-exit evidence ledger as the three chat-shaped wires.
    // It must record before result offload/compaction removes the source text.
    let mut observed_paths = claim_check::ObservedPaths::default();
    let mut observed_resolver = claim_check::workspace_resolver(workspace);

    if let Some(saved) = handoff.as_deref_mut().and_then(|h| h.saved.as_mut()) {
        let history = failover::project(
            std::mem::take(&mut saved.messages),
            saved.base_system.as_deref(),
            base_system,
            crate::BackendKind::Openai,
            true,
        );
        (instructions, input) = crate::responses_wire::build_responses_input(&history);
    }
    let reasoning = responses_reasoning_field(generation_policy.reasoning_effort);
    // Tools are passed per call (#2331): a promotion can append to them.
    let build_body = |input: &[serde_json::Value], tools: &[serde_json::Value]| {
        // `store` is set EXPLICITLY (#1526, invariant #5): the Responses API
        // defaults it to `true` (server-side retention). Newt is stateless — it
        // replays the full history here and never uses `previous_response_id` —
        // so retention buys nothing and would leave an unaudited copy of the
        // operator's prompts/source/reasoning on the provider. Policy lives in
        // one place (`responses_wire::STORE_RESPONSE_SERVER_SIDE`).
        let source = responses_source_messages(instructions.as_deref(), input);
        let (wire_instructions, input) = crate::responses_wire::build_responses_input(&source);
        let mut body = serde_json::json!({
            "model": model,
            "input": input,
            "stream": false,
            "store": crate::responses_wire::STORE_RESPONSE_SERVER_SIDE,
        });
        if let Some(ins) = &wire_instructions {
            body["instructions"] = serde_json::json!(ins);
        }
        // Psyche cognition → `reasoning.effort` (omitted entirely when unset).
        if let Some(reasoning) = &reasoning {
            body["reasoning"] = reasoning.clone();
        }
        if !tools.is_empty() {
            body["tools"] = serde_json::json!(tools);
            body["tool_choice"] = serde_json::json!("auto");
        }
        body
    };

    // #1965: the turn's only whole-turn wall-clock signal. The evidenced
    // 32-minute turn emitted none — this file has per-tool `Instant` timers
    // and nothing watching the turn as a whole.
    let mut turn_started = std::time::Instant::now();
    let mut turn_heartbeat = TurnHeartbeat::default();
    // The same progress tracker, cap renewal, and brake as the chat arms.
    let mut workflow_runtime = WorkflowRuntimeState {
        no_progress,
        ..Default::default()
    };
    let mut uncorrelatable_batches: u32 = 0;
    let mut current_tool_round_limit = max_tool_rounds;
    let mut selected_source = selected_target::Projection::default();
    let mut observed_facts = semantic_pins::Projection::default();
    let mut first_round = 0;
    if let Some(saved) = handoff.as_deref_mut().and_then(|h| h.saved.take()) {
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
    for round in first_round..usize::MAX {
        let round = round.saturating_sub(output_recovery.skipped_rounds);
        selected_source.refresh(
            &mut input,
            step_ledger,
            workspace,
            &caveats.fs_read,
            worktree_session,
            true,
        );
        observed_facts.verbatim = exposure.verbatim_system;
        observed_facts.omit_empty_report = exposure.windowed_headless;
        observed_facts.planning = match selected_target::root(workspace, worktree_session) {
            Ok(root) => output_budget::guidance(
                Some(generation_bounds::output_cap(
                    generation_policy.output_allowance,
                    generation_window.filter(|_| exposure.windowed_headless),
                    budget_state.actionable_input_budget().unwrap_or_default(),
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
            &mut input,
            prompt_context,
            selected_source.current(),
            &turn_claims,
            workspace,
            &caveats.fs_read,
        )?;
        // #2331: a call to an authorized tool whose schema was off the wire
        // promoted it; its schema rides every request from here on.
        if hidden_tools.append_promoted(&mut tools_chat) {
            tools = tools_to_responses(&tools_chat);
            tools_for_estimate = serde_json::Value::Array(tools.clone());
            budget_state.set_tool_schema_tokens(calibrate_up(
                estimate_value_tokens(&tools_for_estimate, estimation),
                cal,
            ));
        }
        // Bounded to ONE line per interval, and the policy is pure over the
        // elapsed it is handed — this reads the clock, `due` does not.
        let turn_elapsed = turn_started.elapsed();
        if let Some(line) = turn_heartbeat.notice(turn_elapsed, round, current_tool_round_limit) {
            print_newt(&line, color, false);
        }
        // FIRST statement of every round: the previous round's completed
        // viewport comes down while the cursor is still just below it — before
        // the cancel checkpoint's return, the trace writer, or any dispatch
        // output can land a canonical line under the frame.
        dismiss_completed_spill(&completed_spill_renderer);
        if !workflow_runtime.admit_round(
            round,
            &mut current_tool_round_limit,
            workflow_grace_rounds,
        ) {
            break;
        }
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
        if drain_steering_into(steering, &mut input, color) > 0 {
            workflow_runtime.note_operator_steering();
            // The operator may have changed files the harness did not see change.
            repeat_calls.release_search_memos();
        }
        // The drain precedes the gate: steering delivered now resets the brake.
        // U4b: the brake's gate runs EVERY round (see the chat arms).
        if round > 0 {
            no_progress_gate!(
                workflow_runtime,
                worktree_session,
                prompt_disposition,
                action_nudges,
                input,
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
                |harness| harness.record_responses_messages(instructions.as_deref(), &input)?
            );
        }
        // #1528: inner recovery loop — a cw-400 (or a tools-unsupported error)
        // retries THIS logical round IN PLACE. Only a COMPLETED dispatch `break`s
        // out and lets `round` advance, so recovery never consumes a tool-capable
        // round (critical at max_tool_rounds == 1 or near the cap): the recovered
        // request is re-sent WITH tools, never demoted to the tools-disabled summary.
        let (json, attempt) = loop {
            // #1528 B3: PROACTIVE pre-dispatch compaction — when the request is
            // LOCALLY known to exceed the budget, compact BEFORE dispatch instead of
            // paying a round-trip to learn it from a cw-400. Reuses the ONE
            // `compact_responses_input` (the SAME path the reactive recovery uses).
            // It fires at the TOP of the inner loop, BEFORE `build_body`, within the
            // SAME iteration — so the outer `round` counter never advances
            // (retry-in-place, the B2 P1 invariant). BEST-EFFORT + BOUNDED: a SINGLE
            // compaction attempt that commits `input` only to a form which fits the
            // post-bridge budget (BHV-BUDGET-004; otherwise `input` is untouched).
            // The `preflight_responses_request` below is the ONE authoritative
            // fail-closed gate: if the request still does not fit — an irreducible
            // head or a fresh, un-summarizable newest tool output — it refuses THERE,
            // with the precise "function outputs were not truncated" message. So this
            // never spins compact→still-too-big→compact and never dispatches oversized.
            // B3-CG-003: the compaction target reserves tool-schema overhead ONLY if
            // THIS request actually carries tools (`tools_supported`) — an
            // unsupported-tools retry sends none, so it must not subtract them.
            // B3-CG-004: `compact_responses_input` is TRANSACTIONAL — on any reject it
            // leaves `input` / `compress_state` / the notice stream untouched; the
            // rejection REASON rides the preflight error chain (item 4), not a notice.
            let mut proactive_rejection: Option<CompactionRejection> = None;
            if let Some(budget) = budget_state.actionable_input_budget() {
                let before = estimate_responses_request_real_tokens(
                    instructions.as_deref(),
                    &input,
                    tools_supported.then_some(tools.as_slice()),
                    estimation,
                    cal,
                );
                if before > budget {
                    let compression = compact_responses_input(
                        Some(&observed_facts),
                        worktree_session,
                        &mut input,
                        instructions.as_deref(),
                        tools_supported.then_some(tools.as_slice()),
                        Some(budget),
                        budget_state.compaction_budget(cal, tools_supported),
                        cal,
                        estimation,
                        task,
                        summary_input_cap_floor_chars,
                        rewrites_history,
                        compaction_store,
                        summarizer,
                        compress_state,
                        color,
                        smart_harness,
                        exposure.windowed_headless,
                        &exposure,
                    );
                    let Some(outcome) = cancellable(cancel, compression).await else {
                        return Ok((
                            smart_harness::cancelled(smart_harness, &mut end_reason)?,
                            false,
                            accumulated_usage,
                            hallucination_count,
                        ));
                    };
                    // #2555: this loop's ONE compaction entry point
                    // (`compact_responses_input`) reports a committed
                    // compaction as `Compacted` — release repeat-read memos
                    // there, mirroring `record_compaction_artifact`'s hook
                    // in the three legacy chat loops.
                    if matches!(outcome, ResponsesCompaction::Compacted) {
                        repeat_calls.release_read_memos();
                    }
                    proactive_rejection = outcome.rejection();
                }
            }
            // #1528 B5: the ONE typed strict-wire gate. Build the EXACT body, then
            // validate it — the budget-fit refusal is the same `preflight_responses_request`
            // primitive, now wrapped by the full wire-invariant set (store policy,
            // no num_ctx, one instruction source, supported input shapes, correlation,
            // flattened+strict tools, in-session CID markers). A failure dispatches
            // NOTHING and does not advance the round; if compaction could not fit the
            // request, the local reason is attached so the headless error chain
            // explains WHY. Only a `ValidatedResponsesRequest` reaches the dispatcher.
            if let Some(harness) = smart_harness {
                harness.record_responses_messages(instructions.as_deref(), &input)?;
            }
            let mut body = build_body(&input, if tools_supported { &tools } else { &[] });
            // #2937: capture per-round final body after tools gate.
            if let Some(sink) = report_sink {
                // Annotate active card before the body join loses the message boundary.
                for msg in &msgs_json {
                    if let Some(content) = msg["content"].as_str() {
                        if content.starts_with(prompt_read::ACTIVE_PROMPT_PREFIX) {
                            sink.annotate("card", "agentic::prompt_read", content);
                            break;
                        }
                    }
                }
                let ins_str: &str = body["instructions"].as_str().unwrap_or("");
                let sys_arr: &[&str] = if ins_str.is_empty() {
                    &[]
                } else {
                    std::slice::from_ref(&ins_str)
                };
                let send_tools: Option<&[serde_json::Value]> = if tools_supported {
                    body.get("tools")
                        .and_then(|v| v.as_array())
                        .map(|a| a.as_slice())
                } else {
                    None
                };
                sink.observe_request(sys_arr, send_tools)?;
                if sink.take_show_flag() {
                    if let Some(r) = sink.last_report() {
                        crate::tty::Terminal::emit_line(crate::tty::Sink::Stdout, |w| {
                            use std::io::Write;
                            writeln!(w, "{}", r.to_markdown())
                        });
                    }
                }
            }
            let output_cap = generation_bounds::apply_responses(
                &mut body,
                output_recovery.allowance(generation_policy.output_allowance),
                generation_window,
                estimate_responses_request_real_tokens(
                    instructions.as_deref(),
                    &input,
                    tools_supported.then_some(tools.as_slice()),
                    estimation,
                    cal,
                ),
            );
            let policy = responses_wire_validation::ResponsesWirePolicy {
                store: crate::responses_wire::STORE_RESPONSE_SERVER_SIDE,
                tools_permitted: true,
                model,
                authoritative_budget: budget_state.actionable_input_budget(),
                calibration: cal,
                estimation,
                spill: spill_store,
                compaction: compaction_store,
            };
            let validated = responses_wire_validation::validate_responses_request(&body, &policy)
                .map_err(|e| match proactive_rejection.take() {
                Some(reason) => anyhow::Error::new(e).context(reason.to_string()),
                None => anyhow::Error::new(e),
            })?;
            observability::observe_output_allowance(&mut solve_obs, Some(output_cap?), true);
            let source = responses_source_messages(instructions.as_deref(), &input);
            let dispatch = dispatch_responses_json(
                &client,
                &responses_url,
                api_key,
                &validated,
                &retry,
                color,
                smart_harness.map(|h| (h, source.as_slice())),
                attempts,
            )
            .await;

            match dispatch {
                Ok(j) => {
                    // Success renews recovery attempts, not the learned ceiling.
                    // #4010: after a refusal that named nothing it steps the
                    // working budget back toward what it was.
                    cw_retries = 0;
                    budget_state.accepted();
                    break j;
                }
                Err(e) => {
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
                    // #1528: graceful context-window overflow recovery on the
                    // Responses wire — parse the model's real limit, tighten the input
                    // ceiling MONOTONICALLY, compact the running history via the shared
                    // `compress::compress` (bridged in/out of the Responses `input`
                    // shape), and re-dispatch. Bounded to 2 recoveries; a numberless
                    // overflow falls back to a derived cap. Mirrors the Chat
                    // Completions path (see #223 + the block above `chat_url`).
                    let overflow = cw_overflow::is_context_overflow(&e.to_string());
                    let round_est_raw = estimate_responses_request_tokens(
                        instructions.as_deref(),
                        &input,
                        tools_supported.then_some(tools.as_slice()),
                        estimation,
                    );
                    // Record the rejected size BEFORE increasing estimation slack.
                    let refused_tokens = cw_overflow::parse_context_window_error(&e.to_string())
                        .map(|(tokens, _)| usize::try_from(tokens).unwrap_or(usize::MAX))
                        .unwrap_or_else(|| calibrate_up(round_est_raw, cal));
                    if overflow {
                        cal = compress_state.calibration.overflow(cal);
                        budget_state.set_tool_schema_tokens(calibrate_up(
                            estimate_value_tokens(&tools_for_estimate, estimation),
                            cal,
                        ));
                    }
                    if cw_retries < 2 {
                        let recovered_window = recover_cw_400.and_then(|f| f(&e, model, &today));
                        if let Some(recovered_budget) = recovered_window
                            .map(|context_window| {
                                budget_state.recovered_budget_for_window(context_window)
                            })
                            .or_else(|| {
                                cw_overflow::core_recover_overflow(
                                    &e.to_string(),
                                    budget_state.soft_send_budget(),
                                    None,
                                )
                                .map(|cap| cap as usize)
                            })
                            .or_else(|| {
                                overflow.then_some(
                                    budget_state
                                        .soft_send_budget()
                                        .unwrap_or_else(|| calibrate_up(round_est_raw, cal)),
                                )
                            })
                            .and_then(|budget| {
                                cw_overflow::recovery_target(
                                    budget,
                                    refused_tokens,
                                    budget_state.actionable_input_budget(),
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
                            // Tighten the shared state MONOTONICALLY (a recovery may
                            // only tighten the input budget, never raise it), collapse
                            // the soft budget to the new hard ceiling, and recompute
                            // the authoritative preflight bound — the endpoint's parsed
                            // hard limit is authoritative from here on.
                            // #4010: only a window or numbers the server named
                            // are a hard ceiling. A refusal that names nothing
                            // lowers the working budget.
                            if recovered_window.is_none()
                                && cw_overflow::parse_context_window_error(&e.to_string()).is_none()
                            {
                                budget_state.recover_from_inferred_refusal(recovered_budget);
                            } else {
                                budget_state.recover_from_cw400(recovered_budget);
                            }
                            // #1528 B3: the compaction "dance" is the ONE shared
                            // `compact_responses_input` — the SAME path the PROACTIVE
                            // pre-dispatch guard uses. A successful compaction (or a
                            // no-op that keeps the round eligible) falls through to the
                            // bounded redispatch below; a refusal / bridge error /
                            // post-fence overflow surfaces the provider's ORIGINAL 400
                            // (ZERO redispatch) with the local compaction reason attached
                            // to the error chain (item 4) — no separate notice.
                            // B3-CG-003: the compaction target reserves tool-schema
                            // overhead ONLY if this recovered request actually carries
                            // tools (`tools_supported`) — after a tools-unsupported error
                            // it does not, so it must not subtract them.
                            let target = context_recovery::target(
                                &input,
                                budget_state.compaction_budget(cal, tools_supported),
                                estimation,
                            );
                            let compression = compact_responses_input(
                                Some(&observed_facts),
                                worktree_session,
                                &mut input,
                                instructions.as_deref(),
                                tools_supported.then_some(tools.as_slice()),
                                budget_state.actionable_input_budget(),
                                target,
                                cal,
                                estimation,
                                task,
                                summary_input_cap_floor_chars,
                                rewrites_history,
                                compaction_store,
                                summarizer,
                                compress_state,
                                color,
                                smart_harness,
                                true,
                                &exposure,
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
                            // #2555: same release as the proactive branch above.
                            if matches!(outcome, ResponsesCompaction::Compacted) {
                                repeat_calls.release_read_memos();
                            }
                            match outcome {
                                ResponsesCompaction::Compacted | ResponsesCompaction::NotFired => {}
                                // ZERO second inference: surface the original 400 with the
                                // local compaction context attached for headless callers.
                                other => {
                                    context_recovery::record(
                                        &mut solve_obs,
                                        smart_harness,
                                        round,
                                        cw_retries + 1,
                                        round_est_raw,
                                        None,
                                    )?;
                                    return Err(match other.rejection() {
                                        Some(reason) => e.context(reason.to_string()),
                                        None => e,
                                    });
                                }
                            }
                            let projected = estimate_responses_request_tokens(
                                instructions.as_deref(),
                                &input,
                                tools_supported.then_some(tools.as_slice()),
                                estimation,
                            );
                            if projected >= round_est_raw {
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
                            messages: responses_source_messages(instructions.as_deref(), &input),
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

        // Fail-closed decode (invariant #2). A `200 OK` is NOT a completed turn:
        // only affirmative success output decodes to `Ok`. A refusal is the
        // model's final answer for this turn; every other error (provider error,
        // failed / incomplete / non-terminal status, malformed/empty body) is
        // surfaced — never mistaken for a benign empty reply.
        let decoded = crate::responses_wire::decode_response(&json);
        // The model that actually answered this round, so commit credit names it
        // (a router such as `openrouter/auto` serves a different one).
        let round_model =
            attribution::served_or_requested(json["model"].as_str(), model).to_owned();
        if let Some(tool) = git_tool {
            tool.note_served_model(&round_model);
        }
        complete_responses_attempt(attempt.as_ref(), &json, &decoded);
        if generation_bounds::output_limited(&json) {
            let usage = crate::responses_wire::decode_usage(&json["usage"]);
            accumulated_usage = merge_round_usage(accumulated_usage, usage);
            let partial = generation_bounds::partial_responses_text(&json);
            if output_recovery.retry(
                json["output"]
                    .as_array()
                    .is_some_and(|items| items.iter().any(|item| item["type"] == "function_call")),
                &partial,
                generation_policy.output_allowance,
                // #2874 C1: a raised cap is sent without admission — clamp it
                // to the window the capped reply's actual input leaves.
                output_limit_recovery::window_clamp(
                    output_limit_recovery::ceiling(),
                    safe_context,
                    json["usage"]["input_tokens"]
                        .as_u64()
                        .and_then(|n| u32::try_from(n).ok()),
                ),
                &mut input,
                smart_harness,
            )? {
                continue;
            }
            let text = finalize_final_text(
                generation_bounds::output_limit_notice(output_recovery.stitch(partial), usage),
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
        let refused = matches!(
            decoded,
            Err(crate::responses_wire::ResponseDecodeError::Refused { .. })
        );
        let decoded = match decoded {
            Ok(d) => d,
            Err(crate::responses_wire::ResponseDecodeError::Refused { message, usage })
                if smart_harness.is_some() =>
            {
                crate::responses_wire::DecodedResponse {
                    text: message,
                    tool_calls: Vec::new(),
                    echo: Vec::new(),
                    model: None,
                    usage,
                }
            }
            Err(crate::responses_wire::ResponseDecodeError::Refused { message, usage }) => {
                accumulated_usage = merge_round_usage(accumulated_usage, usage);
                // #1964: this normal (non-cap) finish gets the same claim
                // check + disclosure gate as a cap-exit summary.
                let out = finalize_final_text(
                    FinalReply::from(message).with_notice("The model refused the request.".into()),
                    workspace,
                    &caveats.fs_read,
                    &capability_evidence,
                    disclosure,
                    &turn_claims,
                    &verification,
                );
                return Ok((out, false, accumulated_usage, hallucination_count));
            }
            Err(e) => {
                if let Some(harness) = smart_harness {
                    harness.provider_failure(&e.to_string())?;
                }
                return Err(anyhow::anyhow!("Responses turn not usable: {e}"));
            }
        };
        compress_state.calibration.observe(
            decoded.usage.map(|usage| usage.input_tokens),
            estimate_responses_request_tokens(
                instructions.as_deref(),
                &input,
                tools_supported.then_some(tools.as_slice()),
                estimation,
            ),
        );
        cal = compress_state.calibration.ratio(estimate_ratio);
        budget_state.set_tool_schema_tokens(calibrate_up(
            estimate_value_tokens(&tools_for_estimate, estimation),
            cal,
        ));
        accumulated_usage = merge_round_usage(accumulated_usage, decoded.usage);
        let (text, calls, echo) = (
            output_recovery.stitch(decoded.text),
            decoded.tool_calls,
            decoded.echo,
        );

        if debug {
            let excerpt: String = text.chars().take(80).collect();
            print_debug(
                &format!(
                    "responses round {round}: function_calls={} content={excerpt:?}",
                    calls.len()
                ),
                color,
            );
        }

        if calls.is_empty() {
            if let Some(nudge) = nudge_classifier.empty_reply_nudge(&text).filter(|_| {
                !task.trim().is_empty()
                    || mem_messages
                        .iter()
                        .any(|message| message.role == crate::Role::User)
            }) {
                if workflow_runtime.has_next_round(
                    round,
                    current_tool_round_limit,
                    workflow_grace_rounds,
                ) && retry_empty_reply(&mut input, &mut suspicious_empty_retries, nudge)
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
                &text,
                &tools_chat,
                &mut probe_correction_used,
                !refused
                    && tools_supported
                    && workflow_runtime.has_next_round(
                        round,
                        current_tool_round_limit,
                        workflow_grace_rounds,
                    )
                    && !is_cancelled(cancel),
            ) {
                if let Some(harness) = smart_harness {
                    nudge = harness.correct_answer(&text, &nudge)?;
                }
                input.extend(echo.clone());
                input.push(serde_json::json!({"role":"assistant", "content":text}));
                input.push(serde_json::json!({"role":"user", "content":nudge}));
                continue;
            }
            if let Some(harness) = smart_harness {
                let more = workflow_runtime.has_next_round(
                    round,
                    current_tool_round_limit,
                    workflow_grace_rounds,
                );
                let control = harness
                    .classify(&text, narration_nudge_cap, more, cancel, &exposure)
                    .await?;
                let control = harness
                    .verify_answer(
                        control,
                        self_verify::Concluding {
                            exposure: &exposure,
                            messages: &input,
                            workspace,
                            task,
                            rounds_left: more,
                            round,
                            ledger: &verification,
                            solve_obs: solve_obs.as_deref_mut(),
                        },
                        smart_verify,
                        &text,
                    )
                    .await?;
                let (text, reason) = match control {
                    smart_harness::Control::Continue(nudge) => {
                        input.extend(echo.clone());
                        input.push(serde_json::json!({"role":"assistant", "content":text}));
                        input.push(serde_json::json!({"role":"user", "content":nudge}));
                        continue;
                    }
                    smart_harness::Control::Answer => {
                        (FinalReply::from(text), crate::TurnEndReason::Completed)
                    }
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

            if !is_cancelled(cancel)
                && readonly_completion_pending(prompt_disposition, &nudge_classifier, &text)
            {
                let more_rounds = workflow_runtime.has_next_round(
                    round,
                    current_tool_round_limit,
                    workflow_grace_rounds,
                );
                if retry_readonly_completion(
                    &mut input,
                    &text,
                    Some(&echo),
                    &mut readonly_completion_retried,
                    more_rounds,
                ) {
                    continue;
                }
                let out = readonly_completion_handoff(
                    &text,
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
            if should_ground_unverified_run_command_blocker(
                &text,
                &tools_chat,
                run_command_denial_observed,
                exec_grounding_turn && tools_supported,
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
                input.push(serde_json::json!({ "role": "assistant", "content": text }));
                input.push(serde_json::json!({
                    "role": "user",
                    "content": format!(
                        "{} {}",
                        compress::LOOP_GUIDANCE_PREFIX,
                        run_command_ground_truth_nudge()
                    )
                }));
                unverified_exec_blocker_nudges += 1;
                continue;
            }
            // The decoder guarantees affirmative output here (text or calls); with
            // no calls, `text` is non-empty — return it as the turn's answer.
            if let Some(slot) = &mut end_reason {
                **slot = Some(accepted_reply_end_reason(
                    Some(&nudge_classifier.classify(&text)),
                    false, // Responses has no action rescue.
                    workflow_runtime.has_next_round(
                        round,
                        current_tool_round_limit,
                        workflow_grace_rounds,
                    ),
                ));
            }
            // #1964: this normal (non-cap) finish gets the same claim check
            // + disclosure gate as a cap-exit summary.
            let text = finalize_final_text(
                text,
                workspace,
                &caveats.fs_read,
                &capability_evidence,
                disclosure,
                &turn_claims,
                &verification,
            );
            return Ok((text, false, accumulated_usage, hallucination_count));
        }

        // Echo the model's reasoning + function_call items back into the running
        // input (in output order, so each call keeps its required reasoning item),
        // then run each call and append its function_call_output.
        // Phase 1 (invariant #3, BATCH level): validate the ENTIRE batch BEFORE
        // echoing anything into `input` and before any side effect. Nothing is
        // echoed until validation decides, so a correlation-impossible batch
        // leaves `input` untouched and no follow-up request is issued.
        let extracted: Vec<(Option<&str>, Option<&str>, &serde_json::Value)> = calls
            .iter()
            .map(|c| {
                (
                    c["call_id"].as_str().or_else(|| c["id"].as_str()),
                    c["name"].as_str(),
                    &c["arguments"],
                )
            })
            .collect();
        let validated = match tools::validate_tool_call_batch(&extracted, true) {
            Ok(v) => {
                uncorrelatable_batches = 0;
                v
            }
            Err(tools::BatchRejection::CorrelationImpossible(reason)) => {
                // A missing/blank/duplicate call id: a `function_call_output`
                // cannot be correlated. Never fabricate an id — re-ask, or abort
                // once the budget is spent. Nothing was echoed, so `input` needs
                // only the plain user message.
                let reask = tools::reask_uncorrelatable(
                    &mut uncorrelatable_batches,
                    &reason,
                    smart_harness,
                    tool_events.as_deref_mut(),
                )?;
                input.push(serde_json::json!({"role": "user", "content": reask}));
                continue;
            }
            Err(tools::BatchRejection::ContentInvalid(reason)) => {
                uncorrelatable_batches = 0;
                if let Some(harness) = smart_harness {
                    harness.reject_tools(&reason, true)?;
                }
                // ids are valid + unique → echo the calls and a correctly keyed
                // rejection per call, then re-dispatch so the model can retry.
                for item in &echo {
                    input.push(item.clone());
                }
                for call in &calls {
                    let call_id = call["call_id"]
                        .as_str()
                        .or_else(|| call["id"].as_str())
                        .unwrap_or("");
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
                        &mut input,
                        serde_json::json!({
                            "type": "function_call_output",
                            "call_id": call_id,
                            "output": format!("tool-call batch rejected before execution: {reason}"),
                        }),
                        smart_harness,
                        true,
                        "(rejected tool-call batch)",
                    )?;
                }
                continue;
            }
        };
        // Every call is valid: echo the reasoning + function_call items (in output
        // order, so each call keeps its required reasoning item), then execute.
        // #1761: this round's items start here; a read shares the budget with them.
        let round_start = input.len();
        for item in &echo {
            input.push(item.clone());
        }
        commit_tool_round_narration(&text, false, completed_spill_renderer.as_deref(), color);
        let batch = smart_harness
            .map(|harness| {
                let mut messages = Vec::with_capacity(input.len() + 1);
                if let Some(text) = &instructions {
                    messages.push(serde_json::json!({"role":"system","content":text}));
                }
                messages.extend_from_slice(&input);
                harness.tool_batch(&validated, &messages)
            })
            .transpose()?;
        let mut round_modified_workspace = false;
        let mut round_progress = false;
        let mut round_succeeded = false;
        let mut tool_warnings = Vec::new();
        // Phase 2: execute in order.
        for (call_index, (call, vc)) in calls.iter().zip(validated.iter()).enumerate() {
            let call_id = vc.call_id.as_str();
            let name = vc.name.as_str();
            let mut args = vc.args.clone();
            announce_tool_activity(name);
            // Per-tool head: any frame from the PREVIOUS tool in this batch
            // comes down before this iteration's first writer (the debug /
            // trace echoes below print BEFORE the wired `call()` erase).
            dismiss_completed_spill(&completed_spill_renderer);
            if trace {
                print_trace(
                    &format!(
                        "raw function_call: {}",
                        serde_json::to_string(call).unwrap_or_else(|_| "?".into())
                    ),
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
                    &mut input,
                    serde_json::json!({
                        "type": "function_call_output",
                        "call_id": call_id,
                        "output": offloaded,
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
                    &mut input,
                    serde_json::json!({
                        "type": "function_call_output",
                        "call_id": call_id,
                        "output": steer,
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
            // The Responses loop has no PromptTracker, so `used` is the chars/4
            // estimate of the ACTUAL Responses request; num_ctx is normally unset
            // here, so the report is honestly ceiling-less.
            let mut reply_room = None;
            let result = if tools::is_context_remaining_call(name) {
                // #1528: the self-read must describe the NEXT dispatch, so it reads
                // the SAME derivation the preflight enforces against — the
                // `actionable_input_budget` (hard ceiling / soft send / mid-loop
                // trim, the value dispatch refuses at) as the ceiling, and the SAME
                // CALIBRATED real-token estimate of the exact request (instructions
                // + the running Responses `input` + the real Responses-wire tool
                // schemas, respecting tools-disabled) as `used` — via the shared
                // `responses_context_remaining_report`. Both operate in real-token
                // currency (BHV-BUDGET-001/002/003). The pre-fix path subtracted the
                // RAW chars/4 estimate from the calibrated ceiling — over-reporting
                // remaining by the calibration factor — and, earlier, read
                // `learned_hard_ceiling` and the Chat-shaped catalog.
                let report = responses_context_remaining_report(
                    instructions.as_deref(),
                    &input,
                    tools_supported.then_some(tools.as_slice()),
                    &budget_state,
                    cal,
                    estimation,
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
                        read_room: send_budget::tool_result_room(
                            budget_state.actionable_input_budget(),
                            send_budget::committed_responses_tokens(
                                instructions.as_deref(),
                                &input,
                                round_start,
                                tools_supported.then_some(tools.as_slice()),
                                estimation,
                            ),
                            loop_added_tokens(
                                // The Responses loop sends only the steer.
                                NextSend {
                                    nudge: false,
                                    pointer: false,
                                    ..NextSend::after(&workflow_runtime, 0, action_nudges)
                                },
                                step_ledger,
                                &exposure,
                                prompt_disposition,
                                estimation,
                            ),
                            // Responses compacts on its own path: keep the marker reserve.
                            None,
                            cal,
                            estimation,
                        )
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
            // Step 27.3/#771: classify once; remember repeat-steered outcomes
            // (mirrors Ollama path).
            let ok = tools::tool_ok(&result, execution.get().copied());
            round_succeeded |= ok;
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
            attribution_epoch.finish(&args, ok);
            run_command_denial_observed |= run_command_result_is_denial(name, ok, &result);
            capability_evidence.record(name, ok, execution.get().copied());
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
                    &mut input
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
            observed_paths.record(&result, &mut observed_resolver);
            let result =
                tools::output_budget::fit_turn_result(name, result, reply_room, spill_store);
            smart_harness::push_tool_return(
                &mut input,
                serde_json::json!({
                    "type": "function_call_output",
                    "call_id": call_id,
                    // Step 26.3 (#584): see the Ollama path (Responses output shape).
                    "output": smart_harness::tool_result(name, result, tool_offload, spill_store, disclosure, invocation.as_ref())?,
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
                    |harness| harness.record_responses_messages(instructions.as_deref(), &input)?
                );
            }
        }
        // A reviewer's `submit_verdict` ends its turn once the round's calls ran.
        if let Some(reply) = shepherd::verdict_call::ends_turn(&text) {
            dismiss_completed_spill(&completed_spill_renderer);
            no_progress_gate!(@stop_reply
                crate::TurnEndReason::Completed, reply,
                end_reason, solve_obs, accumulated_usage, hallucination_count, smart_harness,
                (workspace, &caveats.fs_read, &capability_evidence, disclosure, &turn_claims, &verification),
                |harness| harness.record_responses_messages(instructions.as_deref(), &input)?
            );
        }
        for message in tool_warnings {
            smart_harness::push_tool_message(
                &mut input,
                message,
                smart_harness,
                true,
                "build guidance",
            )?;
        }
        if let Some(harness) = smart_harness {
            harness.record_responses_messages(instructions.as_deref(), &input)?;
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

    // The Responses wire reaches the same semantic cap as the chat backends:
    // ask for a grounded progress handoff, then return it as a resumable pause.
    // Keep the pre-summary usage separate so the footer's "across N rounds"
    // count does not include this extra tools-disabled completion.
    let cap_accumulated = accumulated_usage;
    let progress = cap_exit_progress(worktree_session, step_ledger, scratchpad_store);
    // #2374: a failed check at the round limit is a scored repair exhaustion.
    let cap_reason = verification
        .cap_exit_reason(
            workspace,
            smart_harness.is_some() && smart_verify,
            current_tool_round_limit,
            solve_obs.as_deref_mut(),
            &exposure,
        )
        .await;
    if let Some(hit) = &mut round_cap_hit {
        **hit = true;
    }
    if let Some(harness) = smart_harness {
        harness.record_responses_messages(instructions.as_deref(), &input)?;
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

    let observed = observed_paths.into_vec();
    input.push(serde_json::json!({
        "role": "user",
        "content": cap_exit_nudge(current_tool_round_limit, progress.as_deref(), &observed),
    }));

    // #1528 B3: proactively compact the tools-DISABLED final summary if it is
    // LOCALLY over budget. No round to protect (the loop is over), so it is a
    // BEST-EFFORT, single-shot compaction; the `preflight_responses_request` below
    // is the ONE authoritative fail-closed gate. Every tools argument is `None` —
    // the summary sends NO tool schemas — so the estimate drops them AND the
    // compaction target does NOT reserve their overhead (`with_tool_schemas =
    // false`), avoiding over-compaction (req #7).
    let mut summary_rejection: Option<CompactionRejection> = None;
    if let Some(budget) = budget_state.actionable_input_budget() {
        let before = estimate_responses_request_real_tokens(
            instructions.as_deref(),
            &input,
            None,
            estimation,
            cal,
        );
        if before > budget {
            let compression = compact_responses_input(
                Some(&observed_facts),
                worktree_session,
                &mut input,
                instructions.as_deref(),
                None,
                Some(budget),
                budget_state.compaction_budget(cal, false),
                cal,
                estimation,
                task,
                summary_input_cap_floor_chars,
                rewrites_history,
                compaction_store,
                summarizer,
                compress_state,
                color,
                smart_harness,
                false,
                &exposure,
            );
            let Some(outcome) = cancellable(cancel, compression).await else {
                return Ok((
                    smart_harness::cancelled(smart_harness, &mut end_reason)?,
                    false,
                    accumulated_usage,
                    hallucination_count,
                ));
            };
            // #2555: same release as the proactive branch above.
            if matches!(outcome, ResponsesCompaction::Compacted) {
                repeat_calls.release_read_memos();
            }
            summary_rejection = outcome.rejection();
        }
    }

    // Round cap: the last tool's completed viewport is still up and nothing
    // has written since — dismiss before any summary output.
    dismiss_completed_spill(&completed_spill_renderer);
    // One final tools-disabled call for a summary answer (mirrors
    // the chat path's final_summary, in the Responses shape). #1528 B5: the SAME
    // typed strict-wire gate the rounds use, with `tools_permitted = false` so the
    // final summary can carry NO tools; a proactive-compaction reason (if any) rides
    // its error chain. Only a `ValidatedResponsesRequest` reaches the dispatcher.
    let mut body = build_body(&input, &[]);
    // #2937: capture summary send (no tools field — None distinguishes from []).
    if let Some(sink) = report_sink {
        let body_instr = body["instructions"].as_str().unwrap_or("");
        let sys_arr: &[&str] = if body_instr.is_empty() {
            &[]
        } else {
            &[body_instr]
        };
        sink.observe_request(sys_arr, None)?;
        if sink.take_show_flag() {
            if let Some(r) = sink.last_report() {
                crate::tty::Terminal::emit_line(crate::tty::Sink::Stdout, |w| {
                    use std::io::Write;
                    writeln!(w, "{}", r.to_markdown())
                });
            }
        }
    }
    let output_cap = generation_bounds::apply_responses(
        &mut body,
        generation_policy.output_allowance,
        generation_window,
        estimate_responses_request_real_tokens(
            instructions.as_deref(),
            &input,
            None,
            estimation,
            cal,
        ),
    )?;
    observability::observe_output_allowance(&mut solve_obs, Some(output_cap), true);
    let policy = responses_wire_validation::ResponsesWirePolicy {
        store: crate::responses_wire::STORE_RESPONSE_SERVER_SIDE,
        tools_permitted: false,
        model,
        authoritative_budget: budget_state.actionable_input_budget(),
        calibration: cal,
        estimation,
        spill: spill_store,
        compaction: compaction_store,
    };
    let validated = match responses_wire_validation::validate_responses_request(&body, &policy) {
        Ok(validated) => validated,
        Err(e) => {
            let error = match summary_rejection.take() {
                Some(reason) => anyhow::Error::new(e).context(reason.to_string()),
                None => anyhow::Error::new(e),
            };
            tracing::warn!(
                error = %error,
                "Responses cap-exit summary validation failed; returning captured progress"
            );
            let text = finalize_final_text(
                cap_exit_fallback(
                    current_tool_round_limit,
                    cap_accumulated,
                    repeat_calls.total_failures(),
                    progress.as_deref(),
                ),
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
            return Ok((text, false, accumulated_usage, hallucination_count));
        }
    };
    // Shared retrying dispatch (R5): the tools-disabled final summary retries
    // transient transport failures exactly like every round, so a 500 / timeout /
    // reset on the LAST request no longer discards the turn after all tool rounds
    // were spent.
    let summary_estimate =
        estimate_responses_request_tokens(instructions.as_deref(), &input, None, estimation);
    let source = responses_source_messages(instructions.as_deref(), &input);
    let (json, attempt) = match dispatch_responses_json(
        &client,
        &responses_url,
        api_key,
        &validated,
        &retry,
        color,
        smart_harness.map(|h| (h, source.as_slice())),
        attempts,
    )
    .await
    {
        Ok(dispatched) => dispatched,
        Err(error) => {
            if crate::retry::classify(&error) == crate::retry::Retryability::ContextExceeded {
                context_recovery::terminal_optional(
                    &mut solve_obs,
                    compress_state,
                    cal,
                    current_tool_round_limit,
                    cw_retries + 1,
                    summary_estimate,
                )?;
            }
            tracing::warn!(
                error = %error,
                "Responses cap-exit summary dispatch failed; returning captured progress"
            );
            let mut reply = cap_exit_fallback(
                current_tool_round_limit,
                cap_accumulated,
                repeat_calls.total_failures(),
                progress.as_deref(),
            );
            generation_bounds::append_notice(&mut reply, &error);
            let text = finalize_final_text(
                reply,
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
            return Ok((text, false, accumulated_usage, hallucination_count));
        }
    };
    // Fail closed on provider output: unusable text never becomes the model's
    // answer. At this already-reached cap, however, the deterministic progress
    // handoff is still a successful paused turn so the interactive caller can
    // persist it and retain the continuation link.
    let decoded = crate::responses_wire::decode_response(&json);
    complete_responses_attempt(attempt.as_ref(), &json, &decoded);
    if generation_bounds::output_limited(&json) {
        let usage = crate::responses_wire::decode_usage(&json["usage"]);
        accumulated_usage = merge_round_usage(accumulated_usage, usage);
        let text = finalize_final_text(
            generation_bounds::output_limit_notice(
                generation_bounds::partial_responses_text(&json),
                usage,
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
        return Ok((text, false, accumulated_usage, hallucination_count));
    }
    let decoded = match decoded {
        Ok(d) => d,
        Err(crate::responses_wire::ResponseDecodeError::Refused { message, usage }) => {
            accumulated_usage = merge_round_usage(accumulated_usage, usage);
            let text = cap_exit_progress_handoff(
                current_tool_round_limit,
                cap_accumulated,
                &message,
                false,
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
            if let Some(slot) = &mut end_reason {
                **slot = Some(cap_reason);
            }
            return Ok((text, false, accumulated_usage, hallucination_count));
        }
        Err(error) => {
            tracing::warn!(
                error = %error,
                "Responses cap-exit summary decode failed; returning captured progress"
            );
            let text = finalize_final_text(
                cap_exit_fallback(
                    current_tool_round_limit,
                    cap_accumulated,
                    repeat_calls.total_failures(),
                    progress.as_deref(),
                ),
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
            return Ok((text, false, accumulated_usage, hallucination_count));
        }
    };
    accumulated_usage = merge_round_usage(accumulated_usage, decoded.usage);
    let text = cap_exit_model_reply(
        current_tool_round_limit,
        cap_accumulated,
        &decoded.text,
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
    if let Some(slot) = &mut end_reason {
        **slot = Some(cap_reason);
    }
    Ok((text, false, accumulated_usage, hallucination_count))
}
