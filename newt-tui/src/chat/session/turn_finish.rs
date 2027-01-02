//! Account for the completed provider attempt, including partial turns.
use super::*;

/// Prices, state updates and artifacts all describe the same turn. Pass
/// history only at the point of use so the session can advance its cursor
/// between memory synchronization and the durable save.
pub(super) struct Finish<'a, 'session> {
    pub(super) env: &'a Environment<'session>,
    pub(super) ui: &'a mut Surface<'session>,
    pub(super) backend: &'a mut Backend<'session>,
    pub(super) context: &'a mut Context,
    pub(super) memory: &'a mut SessionMemory,
    pub(super) stores: &'a Stores<'session>,
    pub(super) task: &'a str,
    pub(super) recording: &'a Recording,
    pub(super) elapsed: std::time::Duration,
    pub(super) attempts: newt_core::attempts::UsageTotals,
    pub(super) artifacts: Artifacts<'a>,
    pub(super) limits: &'a AttemptLimits<'a>,
}

impl Finish<'_, '_> {
    pub(super) fn observe_git(
        &self,
        history: &History,
        tools: &Tools,
        turn_caveats: &newt_core::Caveats,
        artifact_head_before_turn: Option<&newt_git::HeadSnapshot>,
    ) -> Option<newt_git::HeadSnapshot> {
        // Snapshot again regardless of the response shape. A tool
        // may have committed before cancellation or a later model
        // error; preserve that transition as unattributed evidence.
        let artifact_head_after_turn =
            git_head_snapshot(tools.session_git_tool.as_ref(), turn_caveats);
        // Core's per-call AttributionEpoch reconciles the same
        // host-confirmed publication counter for embedded and
        // native Git. It consumes earlier contributors even if a
        // compound shell call later fails, while retaining the
        // active model for possible post-commit shell effects.
        // Later tool calls re-record fresh contributions normally.
        //
        // This telemetry drain runs only AFTER the awaited agent
        // run above; never drain concurrently with its per-call
        // before/after observations. Do not clear the ledger here:
        // doing so would erase work after a mid-turn commit. Output
        // text and external/manual HEAD moves are not this signal.
        let new_commits = tools
            .session_git_tool
            .as_ref()
            .map_or(0, |t| t.drain_commit_success());
        if new_commits > 0 && self.ui.verbose {
            print_newt(
                &format!(
                    "committed {new_commits} {title} commit(s) this turn",
                    title = newt_core::build_info::agent_title()
                ),
                self.ui.color,
                self.ui.verbose,
            );
        }
        if let (Some(sink), Some(turn)) =
            (self.artifacts.sink, history.active_prompt_context.as_ref())
        {
            let context =
                newt_core::agentic::ArtifactReadContext::from_turn(turn, self.artifacts.source);
            if let Err(e) = newt_core::agentic::record_observed_head_transition(
                sink,
                context,
                artifact_head_before_turn.and_then(|snapshot| snapshot.head.as_deref()),
                artifact_head_after_turn
                    .as_ref()
                    .and_then(|snapshot| snapshot.head.as_deref()),
                artifact_head_after_turn
                    .as_ref()
                    .and_then(|snapshot| snapshot.branch.as_deref()),
            ) {
                print_newt(
                    &format!("warning: could not record observed git transition: {e}"),
                    self.ui.color,
                    self.ui.verbose,
                );
            }
        }

        artifact_head_after_turn
    }

    pub(super) fn cancelled(&mut self, history: &History, response: &ModelResponse) {
        newt_core::lifecycle::emit(newt_core::lifecycle::LifecycleEvent::TurnCancelled);
        // #2010: one note, whatever the press count — the
        // count was acknowledged at press time through the
        // spinner label, which is where the operator was
        // looking. A flag read only here, to relabel this
        // line, was the "nobody acts on it" the issue named.
        print_newt(
            "⊘ interrupted — back to you",
            self.ui.color,
            self.ui.verbose,
        );
        println!();
        // #1963: every interrupt checkpoint in the four wire
        // loops returns `Ok` with whatever it actually
        // accumulated before noticing `turn_cancel` — real
        // streamed text the operator already saw on screen,
        // real merged usage across every completed round —
        // never an `Err` purely because of cancellation. This
        // branch used to discard `response` unread; read it
        // defensively rather than assume Ok (a genuine `Err`
        // racing the same instant has nothing recoverable).
        let (cancel_reply, cancel_usage, cancel_hallucinations) = interrupted_turn_record(response);

        self.partial(
            history,
            cancel_reply,
            cancel_usage,
            cancel_hallucinations,
            newt_core::TurnEndReason::Cancelled,
        );
    }

    pub(super) fn failed(&mut self, history: &History, error: &str) {
        if history.interrupted_objective.is_some() {
            let billing = newt_core::provider_preset::billing_refusal(
                &newt_core::provider_preset::resolve_presets(),
                &self.backend.inf_url,
                error,
            );
            print_newt(
                &failed_turn_footer(error, billing.as_ref()),
                self.ui.color,
                self.ui.verbose,
            );
        }
        // #1963: `turn_tool_events`/`turn_phantom_reaches`
        // still hold whatever earlier rounds actually did
        // before this failure — real ledgers, not
        // re-derived. Usage is NOT recoverable here: unlike
        // a cancel, a genuine `Err` carries no accumulated-
        // usage channel back to this caller, so `None`
        // (stored as NULL) is the honest value — never a
        // fabricated zero (it would poison the tuner,
        // #1967).

        self.partial(history, "", None, 0, newt_core::TurnEndReason::Failed);
    }

    fn partial(
        &mut self,
        history: &History,
        reply: &str,
        usage: Option<newt_core::TokenUsage>,
        hallucinations: u32,
        reason: newt_core::TurnEndReason,
    ) {
        let pricing = self.env.cfg.pricing.clone().unwrap_or_default();
        persist_incomplete_turn(
            history.conversation_store.as_ref(),
            &history.active_conversation_id,
            self.context.active_persona.as_ref(),
            self.task,
            reply,
            &self.recording.tool_events,
            &self.recording.phantom_reaches,
            usage,
            self.attempts,
            hallucinations,
            reason,
            self.elapsed,
            &self.backend.inf_model,
            self.backend.inf_kind,
            &self.backend.inf_url,
            &pricing,
            &mut self.memory.manager,
            &self.stores.scratchpad_store,
            self.stores.step_ledger,
            self.artifacts.sink,
            history.active_prompt_context.as_ref(),
            self.artifacts.source,
            Some(self.limits.tool_round_limit),
            &self.env.rt,
            self.ui.color,
            self.ui.verbose,
        );
    }

    pub(super) fn metrics(
        &self,
        usage: Option<newt_core::TokenUsage>,
        hallucinations: u32,
    ) -> newt_core::TurnMetrics {
        // Single TurnMetrics used for both memory sync and display.
        let pricing = self.env.cfg.pricing.clone().unwrap_or_default();
        newt_core::TurnMetrics {
            elapsed_ms: self.elapsed.as_millis() as u64,
            usage,
            attempts: Some(self.attempts),
            cost_usd: pricing.estimate_attempts_cost(
                &self.backend.inf_model,
                newt_core::owned_hosts::inference_is_local(
                    self.backend.inf_kind == newt_core::BackendKind::Embedded,
                    Some(&self.backend.inf_url),
                ),
                &self.attempts,
            ),
            model_id: self.backend.inf_model.clone(),
            endpoint: self.backend.inf_url.clone(),
            hallucinations,
            end_reason: self.recording.end_reason,
        }
    }

    pub(super) fn sync(
        &mut self,
        history: &History,
        reply: &str,
        metrics: &newt_core::TurnMetrics,
    ) {
        let memory_task = active_operator_task(history.active_prompt_context.as_ref(), self.task);
        tokio::task::block_in_place(|| {
            self.env
                .rt
                .block_on(self.memory.manager.sync_all_with_active_task(
                    self.task,
                    reply,
                    metrics,
                    memory_task,
                ));
        });
    }

    pub(super) fn save(
        &mut self,
        history: &History,
        watch: &mut newt_core::loop_watch::RepeatedFailureWatch,
        reply: &str,
        metrics: &newt_core::TurnMetrics,
        artifact_head_after_turn: Option<&newt_git::HeadSnapshot>,
        head_before_turn: Option<&str>,
    ) {
        // #713: snapshot the live scratchpad <state> so
        // resume can re-hydrate it (working memory, not
        // chained). `entries()` is a trait method.

        history.commit(
            self.ui,
            self.stores,
            &mut self.memory.manager,
            watch,
            CompletedTurn {
                task: self.task,
                reply,
                turn_tool_events: &self.recording.tool_events,
                turn_phantom_reaches: &self.recording.phantom_reaches,
                active_persona: self.context.active_persona.as_ref(),
                metrics,
                tool_round_limit: self.limits.tool_round_limit,
                artifact_source: self.artifacts.source,
                artifact_sink: self.artifacts.sink,
            },
        );

        // #1062 auto-capture: if this bound conversation's
        // turn produced a commit, attribute it to the bound
        // Plan's next Task so /roadmap eval|drive close it
        // from git truth — no manual /roadmap task … commit.
        if let Some(store) = history.conversation_store.as_ref() {
            if let Some(note) = autocapture_commit_after_turn(
                store,
                &history.active_roadmap_id,
                &history.active_conversation_id,
                artifact_head_after_turn,
                head_before_turn,
            ) {
                print_newt(&note, self.ui.color, self.ui.verbose);
            }
        }
        print_metrics(metrics, self.ui.color);
    }

    pub(super) fn report(
        &self,
        metrics: &newt_core::TurnMetrics,
        turn_smart_harness: Option<&newt_core::agentic::smart_harness::SmartHarness>,
    ) {
        if let Some(harness) = turn_smart_harness {
            match harness.head() {
                Ok(head) => {
                    print_newt(&format!("frame: {head}"), self.ui.color, self.ui.verbose);
                }
                Err(error) => {
                    print_newt(&format!("frame: {error}"), self.ui.color, self.ui.verbose);
                }
            }
        }
        // Append to usage log and enforce rotation policy.
        if let Some(log) =
            newt_core::Config::user_config_path().map(|p| p.with_file_name("usage.jsonl"))
        {
            let policy = self.env.cfg.logs.as_ref().cloned().unwrap_or_default();
            metrics.append_to_log_with_policy(&log, &policy);
        }
    }

    pub(super) fn tune(
        &mut self,
        usage: Option<newt_core::TokenUsage>,
        observations: &Observations,
        turn_api: newt_core::OpenAiApi,
        turn_capabilities: &newt_core::model_card::CapabilityDecision,
        cognition: Option<newt_core::role_profile::Cognition>,
    ) {
        let limits = self.limits;
        // Turn-level tuning accounting (Phase 20,
        // docs/design/model-self-tuning.md §3): success
        // is gated on the turn having produced at least
        // one quality-gated Accepted observation. The old
        // `reply.is_empty()` keying was wrong twice over:
        // every loop failure path returns non-empty
        // placeholder text, so failed turns ratcheted
        // confidence via record_success, and the overflow
        // branch was dead code — overflow is now recorded
        // at detection by the observation hook, with the
        // truthful per-round number.
        if let Some(input_tokens) = usage.map(|u| u.input_tokens) {
            if turn_tuning_ratchet_is_trustworthy(
                observations.saw_accepted.get(),
                input_tokens,
                limits.window.num_ctx,
            ) {
                let entry = self
                    .backend
                    .cap_cache
                    .entry(self.backend.cap_id.clone())
                    .or_default();
                let dirty = entry.record_success(input_tokens, &observations.today);
                if dirty {
                    probe::save_cache(&self.backend.cap_cache);
                }
            }
            // Step 24.6 (#559): refresh the context-budget
            // gauge for the next header. Read observation state
            // again here: a numbered hard 400 may have replaced
            // the full window and cached caps during this turn.
            // Then use core's send-budget resolver so the visible
            // number includes the same cognition output reserve as
            // preflight, compaction, and context_remaining.
            let observed = self.backend.cap_cache.get(&self.backend.cap_id);
            let (gauge_max_ok, gauge_safe) = match self.context.context_size_override {
                Some(n) => (Some(n), Some(n)),
                None => (
                    observed
                        .and_then(|entry| entry.max_ok_input)
                        .or(limits.window.max_ok_input),
                    observed
                        .and_then(|entry| entry.safe_context)
                        .or(limits.window.safe_context),
                ),
            };
            let gauge_budget = context_gauge_budget(
                self.backend.inf_kind,
                turn_api,
                limits.window.num_ctx,
                observations.recovered_context_window.get(),
                limits.input_ceiling_pct,
                cognition,
                limits.model_tune.and_then(|t| t.output_allowance),
                turn_capabilities.chat_completions(),
                turn_capabilities.reasoning_replay_scope(),
                gauge_max_ok,
                gauge_safe,
            );
            if let Some(budget) = gauge_budget {
                // #2466: the gauge denominator is only
                // a real WINDOW when the server or a
                // hard-400 recovery declared one — a
                // budget resolved purely from the
                // learned ratchet (`gauge_max_ok`/
                // `gauge_safe`) is not a window and
                // must render as `used/?`.
                let window_known = limits.window.num_ctx.is_some()
                    || observations.recovered_context_window.get().is_some();
                self.context.token_gauge = Some((input_tokens, window_known.then_some(budget)));
            }
        }
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:06 EST | Date: 2026-12-27
