// ── Anthropic Messages API (`POST /v1/messages`) ───────────────────────────
//
// Extracted verbatim from `mod.rs` (pure code motion). The fourth parallel
// loop: a focused clone of
// `openai_chat_complete_with_prompt_and_artifacts` over Anthropic's native
// wire. The running transcript stays in the internal OpenAI-ish shape (see
// `anthropic_wire`) and is converted at dispatch only, so every shared
// subsystem — compression, nudges, claim check, budgets, repeat-call guard,
// self-verify — is the same loop-policy code as the OpenAI path. Only the
// dispatch/decode seams differ: URL, headers (`x-api-key`, never bearer),
// request body, the `AnthropicRound` decode, and native SSE streaming.

use super::*;
// #4000: imported the same way `capped_accepted_prompt_tokens` is imported
// in `mod.rs` (the loop was extracted from it; PR #3996 pattern).
use crate::agentic::send_budget::probe_toward;

/// Per-turn dispatch context for the Anthropic loop, bundled so
/// [`anthropic_dispatch_round`] keeps a reviewable signature.
pub(crate) struct AnthropicDispatch<'a> {
    pub(crate) smart_harness: Option<&'a smart_harness::SmartHarness>,
    /// Whole-request-timeout client for `stream:false` bodies (a total bound
    /// is correct for a single-shot response — mirrors the OpenAI path).
    pub(crate) client: &'a reqwest::Client,
    /// Idle-read-timeout client for `stream:true` bodies (mirrors the Ollama
    /// path's #643 rationale: a progressing token stream must never be
    /// aborted by a whole-request deadline; only silence times out).
    pub(crate) stream_client: &'a reqwest::Client,
    pub(crate) messages_url: &'a str,
    pub(crate) api_key: Option<&'a str>,
    pub(crate) retry: &'a RetryPolicy,
    pub(crate) color: bool,
    pub(crate) markdown: bool,
    /// Buffer answer deltas until the harness can prepend its observed report.
    pub(crate) defer_answer: bool,
    /// Where a folded reasoning body is retained, so the closing line's
    /// `/spill open <id>` names something real rather than gesturing at it.
    pub(crate) retain: Option<&'a std::sync::Arc<dyn CompletedSpillRenderer>>,
}

/// One `/v1/messages` dispatch → one decoded [`anthropic_wire::AnthropicRound`].
///
/// `stream:false`: the whole exchange (send + status + JSON body) sits in the
/// retry envelope exactly like the OpenAI path's dispatch, then
/// [`anthropic_wire::parse_messages_reply`] decodes it.
///
/// `stream:true`: only send()+status-check sit in the retry envelope; the SSE
/// body is consumed OUTSIDE it (a re-sent body after visible output would
/// re-print). Unless `defer_answer` is set, text deltas print live (spinner teardown before the first
/// visible char, the `▸  ` prefix, the markdown block writer when markdown is
/// on); thinking deltas go to the spinner detail. A mid-stream failure follows the #640 policy: with no
/// visible output the round is re-issued under the retry budget; with partial
/// visible output the partial answer is kept with a notice.
///
/// Returns `Ok(None)` when the user interrupted before the round produced a
/// result (Esc / Ctrl-C) — the caller ends the turn with an empty reply. The
/// returned bool is true iff visible answer text was printed live via SSE.
pub(crate) async fn anthropic_dispatch_round(
    d: &AnthropicDispatch<'_>,
    body: &serde_json::Value,
    messages: &[serde_json::Value],
    stream: bool,
    cancel: Option<&std::sync::atomic::AtomicBool>,
    attempts: Option<attempt_capture::AttemptScope<'_>>,
) -> anyhow::Result<Option<(anthropic_wire::AnthropicRound, bool)>> {
    if !stream {
        let result = cancellable(
            cancel,
            with_backoff_notify_error(
                d.retry,
                || async {
                    let req = anthropic_wire::headers(d.client.post(d.messages_url), d.api_key);
                    let req = match d.smart_harness {
                        Some(harness) => req
                            .header(reqwest::header::CONTENT_TYPE, "application/json")
                            .body(harness.prepare_with_messages(body, "anthropic", messages)?),
                        None => req.json(body),
                    };
                    // W0 (#1511): classify while the error is TYPED — mirrors
                    // the OpenAI path's dispatch site.
                    let (resp, attempt) =
                        attempt_capture::send(attempts, "primary", req, "request failed").await?;
                    let json = smart_harness::response(resp, d.smart_harness, "inference endpoint")
                        .await?;
                    Ok((json, attempt))
                },
                |attempt, delay, error| {
                    print_retry_indicator(attempt, d.retry.max_retries, delay, error, d.color);
                },
            ),
        )
        .await;
        return match result {
            None => Ok(None),
            Some(Ok((json, attempt))) => {
                let round = anthropic_wire::parse_messages_reply(&json);
                attempt_capture::complete(attempt.as_ref(), round.usage);
                Ok(Some((round, false)))
            }
            Some(Err(e)) => Err(e),
        };
    }

    // Mid-body failures happen OUTSIDE the send/status retry envelope (which
    // cannot see them), so the no-visible-output re-issues below are bounded
    // by the same policy's retry budget with its own delays.
    let mut stream_retries: u32 = 0;
    loop {
        let resp = match cancellable(
            cancel,
            with_backoff_notify_error(
                d.retry,
                || async {
                    let req =
                        anthropic_wire::headers(d.stream_client.post(d.messages_url), d.api_key)
                            .json(body);
                    let (resp, attempt) =
                        attempt_capture::send(attempts, "primary", req, "stream request failed")
                            .await?;
                    if !resp.status().is_success() {
                        let status = resp.status();
                        let response_status = crate::retry::response_status(&resp);
                        let (bytes, read_error) = crate::retry::read_response_bytes(resp).await;
                        let text = String::from_utf8_lossy(&bytes);
                        let read_diagnostic = read_error
                            .map(|error| format!("; response body read failed: {error}"))
                            .unwrap_or_default();
                        return Err(observability::DispatchError::http_status(format!(
                            "inference endpoint {status}: {text}{read_diagnostic}"
                        ))
                        .with_status(response_status)
                        .into());
                    }
                    Ok((resp, attempt))
                },
                |attempt, delay, error| {
                    print_retry_indicator(attempt, d.retry.max_retries, delay, error, d.color);
                },
            ),
        )
        .await
        {
            None => return Ok(None),
            Some(r) => r?,
        };
        let (resp, attempt) = resp;

        // The ONE spinner (`newt_core::tty`), gated on a colour terminal with
        // thinking shown; the accumulated round text stays RAW (it is
        // persisted and re-sent), display styling never enters it.
        let mut spinner = crate::tty::Spinner::start_with_caps(
            legacy_caps(d.color && thinking_stream_enabled()),
            "thinking…",
            crate::tty::Sink::Stdout,
            d.color,
        );
        let cols = display::term_cols();
        let mut md = (d.markdown && !d.defer_answer).then(|| {
            MarkdownStreamWriter::new(
                io::stdout(),
                RenderOpts {
                    color: true,
                    cols: display::reply_cols(cols),
                },
            )
        });
        let mut acc = anthropic_wire::SseAccumulator::new();
        // The same bounded reasoning block the other two wires commit. Anthropic
        // streams thinking as its own SSE action rather than inline `<think>`,
        // but the operator-facing question — "how much of this do I want in my
        // scrollback" — is identical, so it gets the identical answer.
        let anth_budget =
            if display::with_migration_notices(thinking_mode) == crate::ThinkingMode::Fold {
                display::spill_lines()
            } else {
                0
            };
        let mut anth_reason = ReasoningTrickle::default();
        let mut started = false;
        let mut transport_break: Option<String> = None;
        let mut interrupted = false;
        // The bytes of a character that has only half arrived. See `decode_chunk`.
        let mut carry: Vec<u8> = Vec::new();
        let mut resp = resp;
        while !acc.is_done() {
            match cancellable(cancel, resp.chunk()).await {
                // Interrupted: stop reading and keep what already streamed.
                None => {
                    interrupted = true;
                    break;
                }
                Some(Ok(Some(chunk))) => {
                    // Two rolling buffers: `decode_chunk` carries half a
                    // CHARACTER to the next chunk, and the accumulator carries
                    // half a `data:` LINE, since both straddle chunk boundaries.
                    let actions = acc.feed(&decode_chunk(&mut carry, &chunk));
                    if actions.is_empty() {
                        // Half of a line, or an event with nothing to show:
                        // the model at work.
                        live_progress::heard();
                    }
                    for action in actions {
                        match action {
                            anthropic_wire::StreamAction::TextDelta(t) => {
                                live_progress::received(live_progress::Part::Reply, &t);
                                if d.defer_answer {
                                    if let Some(sp) = spinner.take() {
                                        anth_reason.close(
                                            sp.elapsed(),
                                            d.retain.map(std::sync::Arc::as_ref),
                                            d.color,
                                        );
                                    }
                                    continue;
                                }
                                if !started {
                                    // The answer is starting — close the
                                    // reasoning block while the spinner's clock
                                    // is still readable, then tear it down.
                                    if let Some(sp) = spinner.as_ref() {
                                        anth_reason.close(
                                            sp.elapsed(),
                                            d.retain.map(std::sync::Arc::as_ref),
                                            d.color,
                                        );
                                    }
                                    drop(spinner.take());
                                    if d.color {
                                        execute!(
                                            io::stdout(),
                                            SetForegroundColor(NEWT_ORANGE_CT),
                                            Print(display::REPLY_MARKER),
                                            ResetColor,
                                        )
                                        .ok();
                                    } else {
                                        print!("{}", display::REPLY_MARKER);
                                    }
                                    started = true;
                                }
                                if let Some(w) = md.as_mut() {
                                    w.push(&t).ok();
                                } else {
                                    print!("{t}");
                                    io::stdout().flush().ok();
                                }
                            }
                            anthropic_wire::StreamAction::ThinkingDelta(t) => {
                                live_progress::received(live_progress::Part::Reasoning, &t);
                                if let Some(sp) = spinner.as_ref() {
                                    anth_reason.feed(sp, &t, anth_budget);
                                }
                            }
                            anthropic_wire::StreamAction::CallDelta(t) => {
                                live_progress::received(live_progress::Part::Call, &t);
                            }
                        }
                    }
                }
                Some(Ok(None)) => break,
                Some(Err(e)) => {
                    transport_break = Some(format!("stream request failed: {e}"));
                    break;
                }
            }
        }
        drop(spinner.take());
        if let Some(w) = md.as_mut() {
            w.finish().ok();
        }
        if started && md.is_none() {
            println!();
        }
        let done = acc.is_done();
        let round = acc.finish();

        // #640 mid-stream-break policy (mirrors the Ollama path): a stream
        // `error` event or a transport break after visible output keeps the
        // partial text with a notice; before any visible output it converts
        // to the retryable error shape and this round is re-issued.
        let break_error = round.error.clone().or(transport_break);
        // #2313: an interrupt is cancelled; otherwise ok only for a stream that
        // reached `message_stop` with no error, and a cut stream or an error
        // event is failed. Reported usage attaches either way.
        attempt_capture::finish(
            attempt.as_ref(),
            if interrupted {
                crate::attempts::AttemptState::Cancelled
            } else if done && break_error.is_none() {
                crate::attempts::AttemptState::Ok
            } else {
                crate::attempts::AttemptState::Failed
            },
            round.usage,
        );
        if let Some(err) = break_error {
            let shaped: anyhow::Error = observability::DispatchError::http_status(format!(
                "inference endpoint 529: mid-stream error: {err}"
            ))
            .into();
            // A server capacity rejection belongs to the outer projection
            // owner, even if text preceded it. Never replay this body unchanged.
            if crate::retry::classify(&shaped) != crate::retry::Retryability::Retry {
                return Err(shaped);
            }
            if round.text.is_empty() {
                if stream_retries >= d.retry.max_retries {
                    return Err(shaped);
                }
                stream_retries += 1;
                let delay = d.retry.delay_for(stream_retries);
                print_retry_indicator(stream_retries, d.retry.max_retries, delay, &shaped, d.color);
                tokio::time::sleep(delay).await;
                continue;
            }
            print_harness_notice(
                &format!("stream broke mid-response ({err}) — keeping the partial answer"),
                d.color,
            );
            return Ok(Some((round, started)));
        }
        return Ok(Some((round, started)));
    }
}

/// Final tools-disabled completion for the Anthropic (`/v1/messages`) path.
///
/// `messages` is the already-trimmed list (caller uses `trim_for_summary`).
/// `accumulated` carries usage from the preceding tool-call rounds. Mirrors
/// [`final_summary_openai`]: cap-exit nudge appended, same preflight, and
/// `stream:false` with NO tools advertised so the model cannot emit tool_use.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn final_summary_anthropic(
    client: &reqwest::Client,
    messages_url: &str,
    model: &str,
    api_key: Option<&str>,
    mut messages: Vec<serde_json::Value>,
    generation_policy: generation_policy::GenerationPolicy,
    cap: &CapExit,
    attempts: Option<attempt_capture::AttemptScope<'_>>,
    sink: Option<&request_report::ReportSink>,
) -> anyhow::Result<(FinalReply, bool, Option<crate::TokenUsage>)> {
    cap.push_nudge(&mut messages);
    let (system, wire_messages) = anthropic_wire::anthropic_wire_messages(&messages)?;
    if !cap.fits(&wire_messages, model) {
        return Ok(cap.fallback());
    }
    // #2937: capture summary send (no tools field — None distinguishes from []).
    if let Some(s) = sink {
        let sys_arr: Vec<&str> = system.as_deref().into_iter().collect();
        s.observe_request(&sys_arr, None)?;
    }
    // Omit `tools` => the model cannot emit tool_use blocks (mirrors the
    // OpenAI path's tools-disabled summary).
    let body = anthropic_wire::build_messages_body(
        model,
        generation_policy
            .output_allowance
            .unwrap_or_else(anthropic_wire::default_max_tokens),
        system.as_deref(),
        &wire_messages,
        None,
        false,
    );
    cap.finish(
        messages_url,
        attempts,
        || async { Ok(anthropic_wire::headers(client.post(messages_url), api_key).json(&body)) },
        "inference endpoint",
        estimate_value_tokens(&body, cap.estimation),
        |json| {
            // This wire separates thinking natively; text needs no split_reasoning.
            let reply = anthropic_wire::parse_messages_reply(&json);
            (reply.text, reply.usage)
        },
    )
    .await
}

/// #2907 P2 4: overall budget for the lazy output-ceiling probe — a
/// metadata probe, not a generation. The inference client it borrows
/// carries the generation timeout (120 s by default); without its own
/// short deadline a stalled /v1/models wedged the recovery turn for that
/// whole timeout, after the turn was already interrupted. Generous for up
/// to [`backend_probe`]'s five paginated GETs on a slow proxy, a fraction
/// of any generation budget.
pub(crate) const METADATA_PROBE_DEADLINE: std::time::Duration = std::time::Duration::from_secs(5);

pub(crate) async fn anthropic_chat_complete_with_prompt_and_artifacts(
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
        // Like the OpenAI-compatible path, this loop streams natively —
        // the caller-resolved markdown decision drives the live writer.
        markdown,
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
        // Resolved into a local generation policy like the OpenAI path; only
        // the output cap projects onto this wire today (see below).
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
        output_ceiling,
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
        // Anthropic streams reasoning in its own wire fields, not as a lone
        // leading `</think>` closer, so this loop never starts the filter
        // inside a reasoning block. Bound and ignored rather than dropped
        // from the pattern, so adding a field to ChatCtx keeps failing here
        // until someone decides what it means for this wire.
        emits_leading_reasoning: _,
    } = ctx;
    // Any completed viewport this turn paints must not outlive the turn's
    // bookkeeping: on EVERY exit (return, `?`, cancel, panic) the guard
    // discards it — without terminal writes — so a stale rewind can never
    // replay over a later turn's prompt.
    let _completed_spill_guard = CompletedSpillDismissGuard(&completed_spill_renderer);
    // See the Ollama path: a non-Act turn is allowed bounded reads but never
    // execution-pressure nudges. (Mirrors the OpenAI path.)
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
    let generation_policy = generation_policy::GenerationPolicy::resolve(
        cognition,
        output_allowance,
        chat_completions_capability,
        reasoning_replay_scope,
    );
    let reasoning_replay_scope = generation_policy.reasoning_replay_scope;
    // Wire projection: the OpenAI path injects the resolved policy via
    // `apply_to_chat_completions_body`; this wire takes only the REQUIRED
    // `max_tokens` today. The request-shaping fields below are deliberately
    // unused — the thinking/effort (and sampling) mapping onto /v1/messages
    // is a declared follow-up — bound to `_` so the gap stays visible. (The
    // output cap, replay scope, and continuation opt-in are read off
    // `generation_policy` where the OpenAI path reads them.)
    let generation_policy::GenerationPolicy {
        thinking: _,
        reasoning_effort: _,
        temperature: _,
        top_p: _,
        parallel_tool_calls: _,
        chat_template_kwargs: _,
        max_output_tokens: _,
        output_allowance: _,
        reasoning_replay_scope: _,
        one_bounded_reasoning_continuation: _,
    } = generation_policy;
    // #2312 tiers: explicit allowance > cognition table > wire default
    // (`NEWT_ANTHROPIC_MAX_TOKENS`, else 8192). `max_tokens` is REQUIRED on this
    // wire, so the resolved allowance is always a declared field here.
    // Known discrepancy (pre-existing, unchanged): with no allowance the local
    // ceiling below reserves nothing while the wire default is sent.
    let max_tokens = generation_policy
        .output_allowance
        .unwrap_or_else(anthropic_wire::default_max_tokens);
    observability::observe_output_allowance(&mut solve_obs, Some(max_tokens), true);
    // Streaming valve: default ON; `NEWT_ANTHROPIC_STREAM=off` disables SSE.
    // Read once per loop invocation so a mid-turn flip cannot tear a round.
    let streaming_enabled = smart_harness.is_none()
        && !std::env::var("NEWT_ANTHROPIC_STREAM")
            .is_ok_and(|v| v.trim().eq_ignore_ascii_case("off"));
    // Headless callers may pass no session state (mirrors the OpenAI path).
    let mut local_compress_state = CompressState::new();
    let compress_state = match compress_state {
        Some(s) => s,
        None => &mut local_compress_state,
    };
    let client = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(connect_timeout_secs))
        .timeout(std::time::Duration::from_secs(inference_timeout_secs))
        .build()?;
    // See the Ollama path's #643 rationale: the streaming client uses an IDLE
    // `read_timeout` (caps the gap between chunks, resets on every token) so
    // a slow-but-progressing stream is never aborted mid-flight.
    let stream_client = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(connect_timeout_secs))
        .read_timeout(std::time::Duration::from_secs(inference_timeout_secs))
        .build()?;
    let messages_url = anthropic_wire::messages_url(url);
    let retry = tui_retry_policy(url);
    let dispatcher = AnthropicDispatch {
        defer_answer: true,
        smart_harness,
        client: &client,
        stream_client: &stream_client,
        messages_url: &messages_url,
        api_key,
        retry: &retry,
        color,
        markdown,
        retain: completed_spill_renderer.as_ref(),
    };
    // Tool advertisement gating — mirrors the OpenAI path.
    let advertise_save_note = note_sink.is_some();
    let advertise_recall = recall_source.is_some();
    let advertise_memory_fetch = memory_source.is_some();
    let advertise_scratchpad = scratchpad_store.is_some() && scratchpad;
    let advertise_code_search = code_search.is_some();
    let advertise_experiential = experience_store.is_some();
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

    // In-band memory nudge (Step 19.3) — mirrors the OpenAI path.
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
    // At most one reasoning-only length-stop continuation per user turn
    // (mirrors the OpenAI path; the length stop is `max_tokens` here).
    let mut reasoning_continuation_attempted = false;
    let mut reasoning_overflow_signal_index: Option<usize> = None;
    // `pause_turn` re-dispatches the same history at most once per turn.
    let mut pause_turn_retried = false;
    // Consecutive context-window recoveries (parse limit → trim → retry).
    let mut cw_retries: u32 = 0;
    let mut output_recovery = output_limit_recovery::Recovery::default();
    // #2874 C1: this endpoint+model's probed output ceiling, probed lazily
    // (one /v1/models round trip per turn, only once a reply has capped).
    // Outer `None` = not yet probed; inner `None` = probed, nothing declared.
    let mut probed_ceiling: Option<Option<u32>> = None;
    // No-tools recovery (mirrors the OpenAI path): real Anthropic never
    // rejects `tools`, but façades might; drop tools and retry, notice once.
    let mut tools_supported = true;
    let mut tools_unsupported_notified = false;
    // Pre-send token budget gate — mirrors the OpenAI path (`num_ctx` is not
    // sent on this wire, but an operator-declared local window still caps
    // Newt's input budget). #2341: reserve exactly the `max_tokens` sent.
    let mut effective_input_ceiling =
        num_ctx_input_ceiling(num_ctx, input_ceiling_pct, Some(max_tokens));
    let mut send_budget: Option<usize> =
        initial_send_budget(max_ok_input, safe_context, effective_input_ceiling);
    let mut send_budget_authoritative = safe_context.is_some() || effective_input_ceiling.is_some();
    // #4000: the working budget before a refusal that named no window. Accepted
    // rounds step `send_budget` back toward it.
    let mut budget_before_inferred_refusal: Option<usize> = None;
    // Tool schemas ride along in every request body; count them once (18.1).
    let (mut tools, hidden_tools) = tool_set::derive_tool_set(&tool_set::ToolSetInputs {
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
        openai_compatible: false,
    });
    // The Anthropic tool catalog, converted from the exposed catalog
    // (`input_schema` copied wholesale, no `function` nesting), and again only
    // when a hidden tool is promoted.
    let mut tools_anthropic = anthropic_wire::tools_to_anthropic(&tools);
    let mut tool_tokens = estimate_value_tokens(&tools, estimation);
    // Phase 20 §2.3: per-turn calibration ratio + real-token schema overhead
    // (mirrors the OpenAI path).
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

    // #867 Part A: observed-paths ledger (mirrors the OpenAI path).
    let mut observed_paths = claim_check::ObservedPaths::default();
    let mut observed_resolver = claim_check::workspace_resolver(workspace);

    // Narrate-then-stop rescue counter (mirrors the OpenAI path).
    let mut narration_nudges: usize = 0;
    let mut readonly_completion_retried = false;
    // Self-verify gate (#23) — mirrors the OpenAI path.
    let mut self_verify_nudges: usize = 0;
    let mut verification_nudges: usize = 0;
    const SELF_VERIFY_CAP: usize = 2;
    // Pending-plan final-answer gate counter (mirrors the OpenAI path).
    let mut pending_plan_nudges: usize = 0;
    // Unverified stale-file blocker rescue counter (mirrors the OpenAI path).
    let mut stale_file_nudges: usize = 0;
    let mut unverified_exec_blocker_nudges: usize = 0;
    let mut run_command_denial_observed = false;
    // #2628: see the primary loop declaration above for the invariant.
    let mut pending_rerun: Option<tools::PendingRerun> = None;
    let mut capability_evidence = capability_check::Evidence::default();
    let mut probe_correction_used = false;
    let mut suspicious_empty_retries = 0;
    let nudge_classifier = crate::NudgeClassifier::load_default();
    // #1152/#1162: same intent gate as the primary loop.
    let action_turn = action_nudges && crate::classifiers::user_turn_invites_action(active_task);
    let exec_grounding_turn = action_nudges && prompt_disposition == PromptDisposition::Act;
    let workflow_steerer = crate::WorkflowSteerer::load_default();
    let mut workflow_runtime = WorkflowRuntimeState {
        initiative: crate::initiative::effective_initiative(),
        no_progress,
        ..Default::default()
    };
    // See the OpenAI path: a matching workflow's grace-horizon override.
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
            crate::BackendKind::Anthropic,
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
                Some(max_tokens),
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
        // #2331: a call to an authorized tool whose schema was off the wire
        // promoted it; its schema rides every request from here on.
        if hidden_tools.append_promoted(&mut tools) {
            tools_anthropic = anthropic_wire::tools_to_anthropic(&tools);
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
        // Interrupt checkpoint (Esc / Ctrl-C) — mirrors the OpenAI path.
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

        // Conditional plan re-seat (#630 b) — mirrors the OpenAI path.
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
            // Initiative action-forcing — mirrors the OpenAI path.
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

        // Context compression (Step 18.4, #247) — mirrors the OpenAI path:
        // the shared prune → boundary → redacted summary → marker pipeline
        // serves the mid-loop trigger and the pre-send budget guard.
        {
            let advertised_tools = tools_supported.then_some(&tools);
            let (_, wire_messages) = anthropic_wire::anthropic_wire_messages(&messages)?;
            let current = full_message_request_pressure_tokens(
                prompt_tracker.current(&messages, advertised_tools, cal, estimation),
                &wire_messages,
                advertised_tools,
                cal,
                estimation,
            );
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
                let pipeline_budget = if trigger.hard_budget {
                    calibrate_down(trigger.budget, cal)
                } else {
                    trigger.budget
                };
                let token_fired = mid_loop_trim_tokens.is_some_and(|t| t > 0 && current > t);
                let compression = context_recovery::before_dispatch(
                    CompressRequest {
                        messages: &messages,
                        budget: pipeline_budget,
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
                            anthropic_wire::anthropic_wire_messages(candidate).is_ok_and(
                                |(_, wire)| {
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
                                },
                            )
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

        // #1528: inner recovery loop — a cw-400 (or a tools-unsupported
        // error) retries THIS logical round IN PLACE (mirrors the OpenAI
        // path); a `pause_turn` stop re-dispatches the same history once.
        let (model_reply, printed_live, round_est_raw): (
            anthropic_wire::AnthropicRound,
            bool,
            usize,
        ) = loop {
            // Convert the internal transcript to the Anthropic wire at
            // dispatch only: leading system run → top-level `system`,
            // assistant `tool_calls` → `tool_use` blocks, `role:"tool"` runs
            // → ONE user message of `tool_result` blocks.
            if let Some(harness) = smart_harness {
                harness.record_messages(&messages)?;
            }
            let (system, wire_messages) = anthropic_wire::anthropic_wire_messages(&messages)?;

            // Mirror the OpenAI full-request gate.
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

            // Phase 20 §2.2: chars/4 estimate of exactly the request about to
            // be dispatched — mirrors the OpenAI path.
            let round_est_raw = estimate_request_tokens(
                &wire_messages,
                tools_supported.then_some(&tools),
                estimation,
            );

            let use_tools = tools_supported && !tools_anthropic.is_empty();
            let body = anthropic_wire::build_messages_body(
                model,
                output_recovery
                    .allowance(Some(max_tokens))
                    .unwrap_or(max_tokens),
                system.as_deref(),
                &wire_messages,
                use_tools.then_some(tools_anthropic.as_slice()),
                streaming_enabled,
            );
            // #2937: capture per-round final body after tools gate.
            if let Some(sink) = report_sink {
                // Annotate active card before the join loses the message boundary.
                for msg in &messages {
                    if let Some(content) = msg["content"].as_str() {
                        if content.starts_with(prompt_read::ACTIVE_PROMPT_PREFIX) {
                            sink.annotate("card", "agentic::prompt_read", content);
                            break;
                        }
                    }
                }
                let sys_arr: Vec<&str> = system.as_deref().into_iter().collect();
                let send_tools: Option<&[serde_json::Value]> = if use_tools {
                    Some(&tools_anthropic)
                } else {
                    None
                };
                sink.observe_request(&sys_arr, send_tools)?;
                if sink.take_show_flag() {
                    if let Some(r) = sink.last_report() {
                        crate::tty::Terminal::emit_line(crate::tty::Sink::Stdout, |w| {
                            use std::io::Write;
                            writeln!(w, "{}", r.to_markdown())
                        });
                    }
                }
            }
            let dispatch = anthropic_dispatch_round(
                &dispatcher,
                &body,
                &messages,
                streaming_enabled,
                cancel,
                attempts,
            )
            .await;
            match dispatch {
                // Interrupted mid-dispatch: same contract as the round-
                // boundary checkpoint (mirrors the Ollama raced probe).
                Ok(None) => {
                    return Ok((
                        smart_harness::cancelled(smart_harness, &mut end_reason)?,
                        false,
                        accumulated_usage,
                        hallucination_count,
                    ))
                }
                Ok(Some((reply, printed))) => {
                    // A completed generation (including pause_turn) ends the
                    // rejection streak; tightened input limits remain in force.
                    cw_retries = 0;
                    // `pause_turn`: the server paused a long turn; re-dispatch
                    // the SAME history once — bounded so a façade that always
                    // pauses cannot spin the loop.
                    if reply.stop_reason.as_deref() == Some("pause_turn") && !pause_turn_retried {
                        pause_turn_retried = true;
                        // #2313: the paused reply generated tokens the turn pays for.
                        accumulated_usage = merge_round_usage(accumulated_usage, reply.usage);
                        if debug {
                            print_debug("pause_turn — re-dispatching the same history once", color);
                        }
                        continue;
                    }
                    break (reply, printed, round_est_raw);
                }
                Err(e) => {
                    // No-tools recovery (mirrors the OpenAI path): drop tools,
                    // notice once, and re-dispatch the same round.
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
                    // Graceful context-window overflow recovery (mirrors the
                    // OpenAI path): Anthropic's "prompt is too long: N tokens
                    // > M maximum" 400 is parsed by the same shared hook;
                    // numberless overflows fall back to deriving a tightened
                    // cap from the current send budget.
                    let overflow = cw_overflow::is_context_overflow(&e.to_string());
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
                                    Some(max_tokens),
                                    effective_input_ceiling,
                                )
                            })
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
                                emit_context_window_400(&mut on_round_usage, context_window);
                            }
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
                            send_budget_authoritative = true;
                            let compression = context_recovery::compress(
                                CompressRequest {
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
                                        anthropic_wire::anthropic_wire_messages(candidate)
                                            .is_ok_and(|(_, wire)| {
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
                                &messages,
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
        let round_usage = model_reply.usage;
        // The model that actually answered this round, so commit credit names it
        // (a router such as `openrouter/auto` serves a different one).
        let round_model =
            attribution::served_or_requested(model_reply.model.as_deref(), model).to_owned();
        if let Some(tool) = git_tool {
            tool.note_served_model(&round_model);
        }
        if let Some(u) = round_usage {
            compress_state
                .calibration
                .observe(Some(u.input_tokens), round_est_raw);
            cal = compress_state.calibration.ratio(estimate_ratio);
            tool_tokens_real = calibrate_up(tool_tokens, cal);
            prompt_tracker.record(u.input_tokens, messages.len());
        }
        accumulated_usage = merge_round_usage(accumulated_usage, round_usage);

        // Phase 20 §2.2: no silent head-truncation mode on this wire either —
        // oversize requests get a parseable 400 (mirrors the OpenAI path).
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

        if model_reply.stop_reason.as_deref() == Some("max_tokens") {
            // Mirrors the OpenAI path's `reasoning_overflow_signature`, with the
            // condition adapted to this wire's length stop: `max_tokens` with no
            // visible text but non-empty thinking and no executable call. It is
            // checked here, before the terminal return, so it is reachable.
            let reasoning_text = {
                let t = model_reply.thinking.trim();
                (!t.is_empty()).then_some(t)
            };
            let reasoning_overflow = model_reply.text.is_empty()
                && reasoning_text.is_some()
                && model_reply.tool_uses.is_empty()
                && !model_reply.unfinished_tool_use;
            if reasoning_overflow {
                let has_round_budget = workflow_runtime.has_next_round(
                    round,
                    current_tool_round_limit,
                    workflow_grace_rounds,
                );
                let can_continue = generation_policy.allows_reasoning_continuation(
                    reasoning_continuation_attempted,
                    has_round_budget,
                );

                let resolving_existing_continuation =
                    reasoning_continuation_attempted && reasoning_overflow_signal_index.is_some();
                if !resolving_existing_continuation {
                    if let Some(obs) = solve_obs.as_deref_mut() {
                        let index = obs.behavior_signals.len();
                        obs.behavior_signals.push(
                            observability::BehaviorSignal::ReasoningOverflow {
                                round,
                                reasoning_overflow_detected: true,
                                continuation_attempted: can_continue,
                                continuation_succeeded: false,
                                finish_reason: "max_tokens".into(),
                                reasoning_tokens_estimate: estimation.tokens_for_chars(
                                    reasoning_text
                                        .map(|reasoning| reasoning.chars().count())
                                        .unwrap_or(0),
                                ),
                            },
                        );
                        reasoning_overflow_signal_index = Some(index);
                    }
                }

                if can_continue {
                    print_newt(
                        "reasoning reached the output limit before an answer — continuing once",
                        color,
                        false,
                    );
                    // Thinking replay onto this wire is a follow-up; the bounded
                    // continuation replays the (empty) visible text only, which
                    // the wire conversion drops — the re-dispatch is the same
                    // history plus one more attempt (mirrors the OpenAI path's
                    // structure).
                    messages.push(serde_json::json!({
                        "role": "assistant",
                        "content": model_reply.text.clone(),
                    }));
                    reasoning_continuation_attempted = true;
                    continue 'round_loop;
                }

                let reason = if resolving_existing_continuation {
                    "the bounded continuation also reached the output limit"
                } else if reasoning_continuation_attempted {
                    "the turn already used its bounded continuation"
                } else if !generation_policy.one_bounded_reasoning_continuation {
                    "the endpoint does not advertise bounded continuation"
                } else if reasoning_replay_scope == crate::model_card::ReasoningReplayScope::Never {
                    "the endpoint does not allow current-turn reasoning replay"
                } else {
                    "the turn has no remaining round budget"
                };
                print_newt(
                    &format!("reasoning overflow detected — {reason}"),
                    color,
                    false,
                );
            }
            // #2874 C1: the retry ceiling is the model's declared maximum —
            // card `output_ceiling_tokens` > probed `/v1/models` `max_tokens`
            // > the wire default doubled — clamped to the room the capped
            // reply's actual input leaves in the window (a raised cap is sent
            // WITHOUT admission, so the window is the only bound on it).
            // The probe is lazy: at most one probe per turn, only once a
            // reply has capped (the probe itself can paginate up to five
            // /v1/models requests). Non-streaming keeps the default*2 floor —
            // a large non-streamed `max_tokens` risks HTTP timeouts (§1.6
            // item 3), so the probed ceiling is not applied there; a KNOWN
            // card ceiling below that floor still bounds it (#2907 P2 2).
            let default_retry_ceiling = anthropic_wire::default_max_tokens().saturating_mul(2);
            let reply_input = model_reply.usage.map(|usage| usage.input_tokens);
            let declared_ceiling = if streaming_enabled {
                match output_ceiling {
                    Some(card) => Some(card),
                    None => {
                        if probed_ceiling.is_none() {
                            // #2907 P2 4: a metadata probe, not a generation.
                            // The whole optional probe is bounded by the
                            // turn's cancellation wrapper AND a short overall
                            // deadline — never the inference client's
                            // generation timeout. Cancelled or timed out
                            // means UNKNOWN limits, cached like any other
                            // probe failure — never a failed turn.
                            probed_ceiling = Some(
                                cancellable(
                                    cancel,
                                    tokio::time::timeout(
                                        METADATA_PROBE_DEADLINE,
                                        crate::backend_probe::api_for(
                                            crate::BackendKind::Anthropic,
                                        )
                                        .limits(&client, url, model, api_key),
                                    ),
                                )
                                .await
                                .and_then(|bounded| bounded.ok())
                                .and_then(|limits| limits.output_ceiling),
                            );
                        }
                        probed_ceiling.flatten()
                    }
                }
            } else {
                // The smaller of the declared maximum and the conservative
                // fallback: a provider enforcing the declared ceiling would
                // reject a default*2 retry above it.
                output_ceiling.map(|card| card.min(default_retry_ceiling))
            };
            if output_recovery.retry(
                !model_reply.tool_uses.is_empty() || model_reply.unfinished_tool_use,
                &model_reply.text,
                Some(max_tokens),
                output_limit_recovery::window_clamp(
                    declared_ceiling.unwrap_or(default_retry_ceiling),
                    safe_context,
                    reply_input,
                ),
                &mut messages,
                smart_harness,
            )? {
                continue;
            }
            let text = finalize_final_text(
                generation_bounds::output_limit_notice(
                    output_recovery.stitch(model_reply.text),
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

        // `refusal` stop semantics (this wire only): NOT a tool round, NOT an
        // error. The streamed/parsed text — if any — IS the answer; an empty
        // refusal gets an honest placeholder. No rescue nudges: nudging a
        // refusal toward action would fight the provider's decline.
        if model_reply.stop_reason.as_deref() == Some("refusal") {
            if !model_reply.text.is_empty() {
                emit_accepted(
                    &mut on_round_usage,
                    round_usage,
                    truncation_suspect,
                    round_est_raw,
                );
            }
            if let Some(slot) = &mut end_reason {
                **slot = Some(crate::TurnEndReason::Completed);
            }
            let streamed = printed_live && !model_reply.text.is_empty();
            if model_reply.text.is_empty() {
                let out =
                    FinalReply::harness("the model declined this request (refusal)".to_string());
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
                return Ok((out, streamed, accumulated_usage, hallucination_count));
            }
            // #1964: this normal (non-cap) finish gets the same claim check
            // + disclosure gate as a cap-exit summary.
            let out = finalize_final_text(
                model_reply.text.clone(),
                workspace,
                &caveats.fs_read,
                &capability_evidence,
                disclosure,
                &turn_claims,
                &verification,
            );
            // Finalization can append evidence warnings or redact content;
            // the live stream did not display that finalized answer.
            let streamed = streamed && out == model_reply.text;
            return Ok((out, streamed, accumulated_usage, hallucination_count));
        }

        // This wire separates thinking natively — `text` arrives clean, so
        // the OpenAI path's `split_reasoning` has no work to do here.
        // Adjudicate, nudge and return the whole continued answer (#2874).
        let oa_content = output_recovery.stitch(model_reply.text.clone());
        let separate_reasoning = {
            let t = model_reply.thinking.trim();
            (!t.is_empty()).then_some(t)
        };
        if debug && separate_reasoning.is_some() {
            let n = separate_reasoning.map(str::len).unwrap_or(0);
            print_debug(
                &format!("reasoning ({n} chars) surfaced to the trace, not the answer"),
                color,
            );
        }
        let native_calls = (!model_reply.tool_uses.is_empty()).then_some(&model_reply.tool_uses);
        // Recover tool calls emitted as content instead of native tool_use —
        // mirrors the OpenAI path: real Anthropic emits native blocks, but a
        // weak model behind a façade can drop content-emitted calls too.
        let mut recovered = if native_calls.is_none() {
            tool_recovery::recover_tool_calls(&oa_content)
        } else {
            tool_recovery::Recovery::default()
        };
        let recovered_identities = tool_recovery::assign_ids(
            &mut recovered,
            attempt_ledger.and_then(|l| l.lock().ok().and_then(|l| l.latest_primary())),
        );
        let tool_calls: Option<&Vec<serde_json::Value>> = match native_calls {
            Some(t) => Some(t),
            _ if !recovered.calls.is_empty() => Some(&recovered.calls),
            _ => None,
        };
        let has_tools = tool_calls.map(|tc| !tc.is_empty()).unwrap_or(false);
        // `stop_reason` plays the OpenAI `finish_reason` role from here on.
        let finish_reason = model_reply.stop_reason.as_deref();
        if let Some(obs) = solve_obs.as_deref_mut() {
            obs.behavior_signals
                .push(observability::BehaviorSignal::ChatCompletionFinish {
                    round,
                    finish_reason: finish_reason.map(str::to_string),
                });
        }
        // Resolve the pending telemetry record on the first response after a
        // continuation (mirrors the OpenAI path). An overflow stop never gets
        // here: it is a `max_tokens` stop, handled above.
        if reasoning_continuation_attempted {
            if has_tools || !oa_content.is_empty() {
                if let (Some(obs), Some(index)) =
                    (solve_obs.as_deref_mut(), reasoning_overflow_signal_index)
                {
                    if let Some(signal) = obs.behavior_signals.get_mut(index) {
                        signal.mark_continuation_succeeded();
                    }
                }
            }
            reasoning_overflow_signal_index = None;
        }

        // W0 (#1511): served-model + parse-status observation — mirrors the
        // OpenAI path.
        if let Some(obs) = solve_obs.as_deref_mut() {
            if let Some(m) = model_reply.model.as_deref().filter(|m| !m.is_empty()) {
                obs.served_model = Some(m.to_string());
            }
            let native = native_calls.is_some();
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

            // Format-hallucination tracker (mirrors the OpenAI path).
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
            // Narrate-then-stop rescue and its siblings — mirror the OpenAI
            // path. A superseded streamed round re-prints on the next round
            // (accepted UX; no re-print suppression).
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
            // Self-verify gate (#23) — mirrors the OpenAI path.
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
            // The streamed flag is true iff THIS round's SSE already printed
            // the accepted text live (so the TUI doesn't re-print).
            let streamed = printed_live && !content.is_empty();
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
                return Ok((out, streamed, accumulated_usage, hallucination_count));
            }
            // #1964: this normal (non-cap) finish gets the same claim check
            // + disclosure gate as a cap-exit summary.
            let out = finalize_final_text(
                content,
                workspace,
                &caveats.fs_read,
                &capability_evidence,
                disclosure,
                &turn_claims,
                &verification,
            );
            let streamed = streamed && out == oa_content;
            return Ok((out, streamed, accumulated_usage, hallucination_count));
        }

        // Record the assistant turn, then VALIDATE the whole batch before
        // emitting acceptance or running any call (#1528 B4 — mirrors the
        // OpenAI path). The replay stays in the INTERNAL shape: the executed
        // tool_calls (native or recovered) ride on the assistant turn so
        // `anthropic_wire_messages` re-derives tool_use blocks (ids replayed
        // verbatim) on the next dispatch — that's the round trip.
        messages.push(serde_json::json!({
            "role": "assistant",
            "content": oa_content,
            "tool_calls": tool_calls.unwrap(),
        }));
        let mut round_modified_workspace = false;
        let mut round_progress = false;
        let mut round_succeeded = false;
        let tcs = tool_calls.unwrap();
        // Phase 1 (invariant #3, BATCH level) — mirrors the OpenAI path. The
        // decoded `tool_uses` are already the internal shape (arguments as
        // objects), so the same extractor and batch validation apply; the
        // flat `name`/`input` fallback covers content-recovered calls.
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
                // A missing/blank/duplicate id: a tool result cannot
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
                // ids are valid + unique → echo a correctly keyed rejection
                // per call and re-dispatch so the model can retry.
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
        // #1528 B4 — mirrors the OpenAI path: a FULLY-VALIDATED batch is
        // usable output; emit the accepted-prompt observation before the
        // first tool side effect.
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
                printed_live,
                completed_spill_renderer.as_deref(),
                color,
            );
        }
        // Phase 2: every call is valid — execute in order (empty when rejected).
        for (call_index, (tc, vc)) in tcs.iter().zip(validated.iter().flatten()).enumerate() {
            let id = vc.call_id.as_str();
            let name = vc.name.as_str();
            let mut args = vc.args.clone();
            announce_tool_activity(name);
            // Per-tool head: any frame from the PREVIOUS tool in this batch
            // comes down before this iteration's first writer (the debug /
            // trace echoes below print BEFORE the wired `call()` erase).
            dismiss_completed_spill(&completed_spill_renderer);
            if debug && tc["function"].is_null() {
                print_debug(
                    &format!(
                        "tool call in flat native format inside the executed batch \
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
            // write tool runs (mirrors the OpenAI path).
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
            // #727: intercept the read-only budget self-read (mirrors the
            // OpenAI path — `num_ctx` never rides this wire either).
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
                        read_room: anthropic_wire::anthropic_wire_messages(&messages)
                            .ok()
                            .and_then(|(_, wire)| {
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
                        // Reborrow + re-coerce — see the OpenAI path.
                        note_sink: note_sink
                            .as_deref_mut()
                            .map(|s| &mut *s as &mut dyn NoteSink),
                        recall_source,
                        memory_source,
                        prompt_context: Some(prompt_context),
                        artifact_context,
                        artifact_sink,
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
            // 17.6 + 27.3 — mirrors the OpenAI path.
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
            // #867 Part A: ledger verified paths (mirrors the OpenAI path).
            observed_paths.record(&result, &mut observed_resolver);
            let result =
                tools::output_budget::fit_turn_result(name, result, reply_room, spill_store);
            // The tool result stays `role:"tool"` in the internal shape;
            // `anthropic_wire_messages` folds each consecutive run into ONE
            // user message of tool_result blocks (`tool_use_id` = this id)
            // on the next dispatch.
            smart_harness::push_tool_return(
                &mut messages,
                serde_json::json!({
                    "role": "tool",
                    "tool_call_id": id,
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
    // tools-disabled completion (mirrors the OpenAI path).
    let protected_head = protected_prompt_head_len(&messages, prompt_read::ACTIVE_PROMPT_PREFIX);
    let replay_protected_tail_len =
        compress::protected_reasoning_tail_len(&messages, reasoning_replay_scope);
    let trimmed = trim_for_summary(&messages, protected_head, 6.max(replay_protected_tail_len));
    // Step 27.5: salvage progress + failed-call count (mirrors the OpenAI path).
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
    let result = final_summary_anthropic(
        &client,
        &messages_url,
        model,
        api_key,
        trimmed,
        generation_policy,
        &cap,
        attempts,
        report_sink,
    )
    .await;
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

// ── OpenAI Responses API (`POST /v1/responses`) ────────────────────────────
//
// The newer OpenAI surface. Models like `gpt-5-codex` are served ONLY here and
// 404 on `/v1/chat/completions`. The request/response shapes differ (input vs
// messages, instructions vs system message, a flatter tool schema, `output[]`
// items vs `choices`, `input_tokens`/`output_tokens` usage), so this is a
// parallel — deliberately leaner — loop. Selected per backend via
