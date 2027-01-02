//! Run one admitted turn. A retry or a wake returns control to the session.
use super::*;
use super::{
    commit::CompletedTurn,
    reply::{Reply, ReplyDisplay},
};

#[path = "turn_dispatch.rs"]
mod dispatch;
#[path = "turn_finish.rs"]
mod finish;
#[path = "turn_prompt.rs"]
mod prompt;
#[path = "turn_review.rs"]
mod review;
#[path = "turn_services.rs"]
mod services;

use super::limits::AttemptLimits;
use prompt::PreparedPrompt;
use services::{Artifacts, Observations, Recording, Request, Routed};
type ModelResponse = anyhow::Result<(String, bool, Option<newt_core::TokenUsage>, u32)>;

impl Session<'_> {
    pub(super) fn run_turn(&mut self, turn: Turn) -> anyhow::Result<Step> {
        let task = turn.task.as_str();
        let turn_posture = &turn.turn_posture;
        // Pin before deriving ANY cognition value for this accepted
        // turn. Context/retrieval setup may block while another tab
        // changes a dial; wire intent and nested readers must keep
        // the same capture. This guard drops on every later exit.
        let _turn_binding =
            crate::session_worker::bind_turn(self.history.tabs.active().session_id());
        let cognition = newt_core::cognition::effective_cognition();

        // Tool events, phantom reaches and termination evidence belong
        // to the admitted turn, including every provider fallback.
        let mut recording = Recording::default();
        // #2313: one attempt ledger per turn; its totals price the turn.
        self.stores
            .context_recorder
            .bind(&self.history.active_conversation_id);
        let turn_attempts = std::sync::Mutex::new(self.stores.context_recorder.ledger());
        let t0 = std::time::Instant::now();
        let mut handoff = FailedRound::default();
        let mut fallback = self.backend.turn_fallback(
            &self.env.cfg,
            self.tools.smart_config.is_some(),
            &self.preferences,
            &self.history,
        );
        let mut before_first_attempt = None;
        let mut turn_secrets =
            newt_core::ocap::session_disclosure_filter(self.backend.inf_key.as_deref());
        // Shared with the terminal thread under the cockpit, which
        // trips them from Ctrl-C; the session reads them exactly as
        // it always did.
        let turn_cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let turn_exit = std::sync::atomic::AtomicBool::new(false);
        // Paired with `turn_ended` right after the blocking call
        // below. A `?` between them ends the session, which ends
        // the terminal's turn state with it, so no guard is needed.
        self.ui.surface.turn_started(turn_cancel.clone());
        'dispatch: loop {
            let turn_api = self.backend.choice.api;
            let turn_capabilities = self.backend.choice.capability_decision();

            // Pre-turn hardware snapshot: read the latest value the
            // background sampler published (instant, never blocks). None
            // unless verbose + a reachable DCGM (issue #414).
            let hw_before = self.backend.dgx_rx.as_ref().map(|rx| rx.borrow().clone());
            if self.ui.verbose {
                if let Some(ref snap) = hw_before {
                    if snap.has_data() {
                        print_newt(
                            &format!("hw: {}", snap.summary()),
                            self.ui.color,
                            self.ui.verbose,
                        );
                    }
                }
            }

            // #3804. The presenter owns an activity row as soon as
            // it accepts input. A second partial line here would
            // become the prefix of the next warning in history.
            let activity = print_thinking(self.ui.color && !self.ui.terminal_owns_turn);
            newt_core::lifecycle::emit(newt_core::lifecycle::LifecycleEvent::Thinking);

            let limits = self.backend.resolve_limits(
                &self.env,
                &self.ui,
                &mut self.context,
                &mut self.memory,
            );

            let prompt = prompt::Assembly {
                env: &self.env,
                ui: &self.ui,
                backend: &self.backend,
                permissions: &self.permissions,
                preferences: &self.preferences,
                context: &mut self.context,
                history: &mut self.history,
                tools: &mut self.tools,
                indexes: &mut self.indexes,
                memory: &self.memory,
                stores: &self.stores,
                members: &self.members,
            }
            .prepare(&turn)?;
            let turn_caveats = &prompt.turn_caveats;
            let sources = services::Sources::for_turn(
                self.history.conversation_store.as_ref(),
                &self.history.active_conversation_id,
                &self.stores,
                &self.env,
            );
            let prompt_source = sources.prompt();
            let artifacts = sources.artifacts();
            let memory_source = memory_fetch_source(
                sources.notes.as_ref(),
                self.history.conversation_store.as_ref(),
                &self.stores.spill_store,
                &self.stores.compaction_store,
                Some(prompt_source),
            );
            // Compression summarizer (Step 18.4, #247): rebuilt per
            // turn so a mid-session `/backend` or model switch takes
            // effect immediately.
            // The same effective context cap the main loop sends — the
            // summary request must not be silently truncated at Ollama's
            // default window (F5).
            // #4010: a message the operator queues ends this turn's summary.
            let loop_summarizer = self.tools.smart_config.is_none().then(|| {
                yielding_to_steering(
                    build_session_summarizer(
                        &self.memory.sum_cfg,
                        &self.env.cfg,
                        &self.backend.inf_url,
                        &self.backend.inf_model,
                        self.backend.inf_kind,
                        &self.backend.inf_key,
                        limits.window.num_ctx,
                        self.ui.color,
                        self.backend.run_allowance.clone(),
                    ),
                    self.members.steering.clone(),
                    newt_core::tty::LineCaps::detect(),
                    self.ui.color,
                )
            });
            // Persona tools guide catalog order. They neither remove
            // schemas nor grant or deny execution authority.
            let persona_tools = self
                .context
                .active_persona
                .as_ref()
                .and_then(|p| p.profile.tools.as_deref());
            // #3645: hold changed pinned `read` tools for this turn.
            let (runbook, hold_notes) = runbook_for_turn(
                self.env.cfg.runbook(),
                self.preferences.active_operating_mode,
                || self.tools.mcp.tool_digests(),
                &mut self.preferences.runbook_hold_notes,
            );
            for note in &hold_notes {
                newt_core::agentic::print_harness_notice(note, self.ui.color);
            }
            // Cognition always rides the Responses wire and may also
            // project to Chat Completions when the endpoint explicitly
            // advertises that extension. Otherwise say so once — never
            // silently accept and ignore a live dial.
            if cognition.is_some() && !self.preferences.cognition_scope_noted {
                let responses = self.backend.choice.kind == newt_core::BackendKind::Openai
                    && turn_api == newt_core::OpenAiApi::Responses;
                let capable_chat = self.backend.choice.kind == newt_core::BackendKind::Openai
                    && turn_capabilities.chat_completions().cognition == Some(true);
                if !responses && !capable_chat {
                    print_newt(
                        "note: the active backend does not advertise cognition wire controls; the semantic selection is retained.",
                        self.ui.color,
                        self.ui.verbose,
                    );
                    self.preferences.cognition_scope_noted = true;
                }
            }
            // Explicit operating modes, model Plan, and any posture
            // clamp remain ceilings when the gate replays old grants
            // or admits new ones. An inferred style adds no ceiling.
            let preset_clamp = operating_mode_permission_clamp(
                self.env.cfg.tool_exposure().read_only,
                self.preferences.active_operating_mode,
                self.preferences.conversation_mode_states.plan.is_active(),
                turn_posture
                    .as_ref()
                    .and_then(ActivePosture::permission_clamp)
                    .cloned(),
            );
            // #774 (P0): the exec FLOOR threaded to the bypass is the
            // operator's `[tui.permissions]` exec clamp — a NON-OPTIONAL
            // floor enforced even with no active `/posture`.
            // `turn_caveats.exec` is the base clamp already met with the
            // posture preset (meet-only), so `/posture` only tightens
            // it when a permission floor is actually configured.
            let exec_floor = exec_floor_from(&turn_caveats.exec, preset_clamp.is_some());
            // Build the gate whenever the session has a usable TTY — NOT
            // only when authorization prompting is on. `ask_question`
            // (request_user_input) needs a present operator; permission
            // prompting is a separate policy carried as
            // `authorization_prompts_enabled`. A truly headless session
            // (non-interactive) still gets `None` and the honest headless
            // response.
            self.permissions.permission_state.mcp_net_prompt_default = self
                .env
                .cfg
                .tui
                .as_ref()
                .map(|tui| tui.permissions.mcp_net_prompt_default);
            self.permissions.permission_state.prompt_default = self
                .env
                .cfg
                .tui
                .as_ref()
                .and_then(|tui| tui.permissions.prompt_default);
            let mut permission_gate = self.ui.interactive.then(|| PromptPermissionGate {
                pending_command_retries: Default::default(),
                // C1: ask the UI thread, never this one.
                ask_surface: Some(self.ui.ask_surface),
                #[cfg(feature = "rich-tui")]
                open_panel: self
                    .ui
                    .terminal_owns_turn
                    .then_some(self.ui.open_permission_panel),
                danger: self.permissions.permission_state.danger_table(),
                state: &mut self.permissions.permission_state,
                base: turn_caveats.clone(),
                key_path: self.permissions.key_path.clone(),
                conversation_id: self.history.active_conversation_id.clone(),
                log_path: self.permissions.permission_log_path.clone(),
                denials_path: self.permissions.permission_denials_path.clone(),
                config_path: self.permissions.permission_config_path.clone(),
                preset_clamp: preset_clamp.clone(),
                delegation: self.permissions.cap.delegation(),
                color: self.ui.color,
                verbose: self.ui.verbose,
                authorization_prompts_enabled: self.permissions.prompt_permissions_enabled,
                web_decision_timeout: crate::permissions::WEB_DECISION_TIMEOUT,
                cancel: Some(&*turn_cancel),
                exit: Some(&turn_exit),
                ask_human: prompt_permission_choice
                    as fn(
                        &newt_core::tty::PromptWindow,
                        &newt_core::interaction_surface::SurfaceInteraction,
                    ) -> PromptChoice,
            });

            let observations = Observations::new();
            // Profile technique: retry (R2 action arm) — when the profile
            // enables `retry`, lend the loop a per-turn write ledger so the
            // file-write tools record newt's OWN writes; the post-turn gate
            // then reverts exactly those files (and only those — a file newt
            // did not write is never touched).
            let retry_ledger = self
                .backend
                .active_profile
                .as_ref()
                .filter(|p| p.enables("retry"))
                .map(|_| std::cell::RefCell::new(newt_core::verify_gate::WriteLedger::new()));
            // Under the cockpit the terminal thread owns the keyboard
            // for the whole session: no cbreak, no watcher here.
            let interruptible = io::stdin().is_terminal()
                && io::stdout().is_terminal()
                && !self.ui.terminal_owns_turn;
            // Prompt artifacts observe repository identity for every
            // inference turn, independent of roadmap binding. This is
            // a read-only before/after fact, not an authorship claim.
            let artifact_head_before_turn = before_first_attempt
                .get_or_insert_with(|| {
                    git_head_snapshot(self.tools.session_git_tool.as_ref(), turn_caveats)
                })
                .clone();
            // #1062 auto-capture: snapshot HEAD before the turn so the
            // after-turn hook can tell whether the model committed. Only
            // when a roadmap is active (a possibly-bound turn) — otherwise
            // skip the git read entirely.
            let head_before_turn = self
                .history
                .active_roadmap_id
                .as_ref()
                .and_then(|_| git_head_short(artifact_head_before_turn.as_ref()));

            let spill = self.ui.turn_spill(&self.env, &self.stores);
            let request = Request {
                turn: &turn,
                prompt: &prompt,
                limits: &limits,
                turn_api,
                turn_capabilities: &turn_capabilities,
                cognition,
                observations: &observations,
                recording: &mut recording,
                turn_attempts: &turn_attempts,
                handoff: fallback.chain.enabled().then_some(&mut handoff),
                turn_cancel: &turn_cancel,
                turn_secrets: &mut turn_secrets,
                interruptible,
                spill: &spill,
                permission_gate: permission_gate.as_mut(),
                exec_floor: exec_floor.as_ref(),
                retry_ledger: retry_ledger.as_ref(),
                recall_source: sources
                    .recall
                    .as_ref()
                    .map(|source| source as &dyn newt_core::RecallSource),
                memory_source: &memory_source,
                prompt_source: Some(prompt_source),
                artifacts,
                summarizer: loop_summarizer.as_deref(),
                persona_tools,
                runbook: &runbook,
            };
            let mut dispatch = dispatch::Dispatch {
                env: &self.env,
                ui: &mut self.ui,
                backend: &mut self.backend,
                cap: &self.permissions.cap,
                preferences: &self.preferences,
                context: &self.context,
                history: &self.history,
                tools: &mut self.tools,
                indexes: &mut self.indexes,
                memory: &mut self.memory,
                stores: &self.stores,
                members: &self.members,
            };
            let Some(routed) = dispatch.send(request) else {
                return Ok(Step::Prompt);
            };
            let response = routed.response;
            let response = match response {
                Err(error)
                    if handoff.can_resume()
                        && !turn_cancel.load(std::sync::atomic::Ordering::Relaxed)
                        && !turn_exit.load(std::sync::atomic::Ordering::Relaxed) =>
                {
                    match fallback.select(
                        error,
                        &self.backend.choice,
                        &mut self.backend.sovereign_route_pinned,
                        &newt_core::provider_preset::resolve_presets(),
                        |name| {
                            fallback_choice(&self.env.cfg, name, |b| {
                                try_adopt_backend_choice(b, None)
                            })
                        },
                        |line| print_newt(&line, self.ui.color, self.ui.verbose),
                    ) {
                        Ok(next) => {
                            FallbackSession::switch(
                                &mut self.backend.fallback_session,
                                &self.history.active_conversation_id,
                                &mut self.backend.choice,
                                next,
                                fallback.chain.reset_at,
                            );
                            publish_backend_route(
                                &self.backend.choice,
                                &mut self.backend.inf_url,
                                &mut self.backend.inf_model,
                                &mut self.backend.inf_kind,
                                &mut self.backend.inf_key,
                                &mut self.backend.inf_context_window,
                            );
                            continue 'dispatch;
                        }
                        Err(error) => Err(error),
                    }
                }
                other => other,
            };
            self.ui.surface.turn_ended();
            let elapsed = t0.elapsed();
            let turn_attempt_totals = turn_attempts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .totals();
            drop(activity);

            let mut finish = finish::Finish {
                env: &self.env,
                ui: &mut self.ui,
                backend: &mut self.backend,
                context: &mut self.context,
                memory: &mut self.memory,
                stores: &self.stores,
                task,
                recording: &recording,
                elapsed,
                attempts: turn_attempt_totals,
                artifacts,
                limits: &limits,
            };
            let artifact_head_after_turn = finish.observe_git(
                &self.history,
                &self.tools,
                turn_caveats,
                artifact_head_before_turn.as_ref(),
            );
            if turn_exit.load(std::sync::atomic::Ordering::Relaxed) {
                return Ok(Step::Exit(Exit::Clean));
            } else if turn_cancel.load(std::sync::atomic::Ordering::Relaxed) {
                finish.cancelled(&self.history, &response);
            } else {
                newt_core::lifecycle::emit(if response.is_ok() {
                    newt_core::lifecycle::LifecycleEvent::TurnCompleted
                } else {
                    newt_core::lifecycle::LifecycleEvent::TurnFailed { reason: None }
                });
                match response {
                    Ok((reply, was_streamed, usage, hallucinations)) => {
                        let mut review = review::Review {
                            ui: finish.ui,
                            env: finish.env,
                            backend: finish.backend,
                            history: &self.history,
                            context: finish.context,
                            preferences: &mut self.preferences,
                            plans: &mut self.plans,
                            members: &self.members,
                            stores: finish.stores,
                        };
                        let paused = review.present(
                            &turn,
                            &prompt,
                            &recording,
                            &reply,
                            was_streamed,
                            permission_gate.as_mut(),
                        );
                        review.verify(retry_ledger.as_ref(), artifacts);
                        let metrics = finish.metrics(usage, hallucinations);
                        // Iteration #2: keep a RoundCap-interrupted
                        // objective linkable for the next bare nudge.
                        self.history.interrupted_objective = paused
                            .then(|| self.history.active_prompt_context.clone())
                            .flatten();

                        finish.sync(&self.history, &reply, &metrics);
                        // 19.4: this conversation now has extractable
                        // content — count it for the close-time gate.
                        self.history.turns_this_conversation += 1;

                        finish.save(
                            &self.history,
                            &mut self.plans.repeated_failures,
                            &reply,
                            &metrics,
                            artifact_head_after_turn.as_ref(),
                            head_before_turn.as_deref(),
                        );
                        finish.report(&metrics, routed.smart_harness.as_deref());
                        finish.tune(
                            usage,
                            &observations,
                            turn_api,
                            &turn_capabilities,
                            cognition,
                        );
                        #[cfg(feature = "rich-tui")]
                        self.offer_access_review(turn.model_input_origin.is_operator());
                    }
                    Err(e) => {
                        let error = format!("{e:#}");
                        print_newt(&format!("error: {e}"), finish.ui.color, finish.ui.verbose);
                        // #2334: a failed turn did not finish its
                        // objective; keep it resumable, and say how.
                        self.history.interrupted_objective =
                            self.history.active_prompt_context.clone();

                        finish.failed(&self.history, &error);
                    }
                }
            }
            break;
        }
        println!();

        Ok(Step::Prompt)
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:06 EST | Date: 2026-12-27
