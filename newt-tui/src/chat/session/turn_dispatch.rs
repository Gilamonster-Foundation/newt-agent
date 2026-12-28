//! Bind the live tools and dispatch one prepared request on its selected backend.
use super::*;

pub(super) struct Dispatch<'a, 'session> {
    pub(super) env: &'a Environment<'session>,
    pub(super) ui: &'a mut Surface<'session>,
    pub(super) backend: &'a mut Backend<'session>,
    pub(super) cap: &'a SessionCapability,
    pub(super) preferences: &'a Preferences,
    pub(super) context: &'a Context,
    pub(super) history: &'a History,
    pub(super) tools: &'a mut Tools,
    pub(super) indexes: &'a mut Indexes,
    pub(super) memory: &'a mut SessionMemory,
    pub(super) stores: &'a Stores<'session>,
    pub(super) members: &'a Members,
}

impl Dispatch<'_, '_> {
    pub(super) fn send(&mut self, request: Request<'_, '_>) -> Option<Routed> {
        let turn = request.turn;
        let prompt = request.prompt;
        let limits = request.limits;
        let turn_capabilities = request.turn_capabilities;
        let turn_api = request.turn_api;
        let pane_intent = turn.pane_intent;
        let turn_caveats = &prompt.turn_caveats;
        let messages = &prompt.messages;
        // The save_note sink borrows the manager for this call
        // only; `/remember` and `save_note` share its NoteStore
        // (one write path, one scan, one cap). Step 19.3, #248.
        let mut note_sink = ManagerNoteSink {
            memory: &mut self.memory.manager,
        };
        let mut on_obs = request.observations.observer(
            &mut self.backend.cap_cache,
            &self.backend.cap_id,
            &mut self.backend.recovered_context_windows,
            &mut self.backend.inf_context_window,
            limits.input_ceiling_pct,
        );
        #[cfg(feature = "live-spill")]
        let live_spill = &request.spill.live;
        #[cfg(feature = "live-spill")]
        let spill_input = live_spill
            .as_deref()
            .map(|spill| spill as &dyn crate::SpillInput);
        #[cfg(not(feature = "live-spill"))]
        let spill_input: Option<&dyn crate::SpillInput> = None;
        // The core sees this collaborator only in human-selected
        // Auto. It is bound to this conversation and any model
        // selection takes effect on a later outer turn.
        let turn_auto_mode_control = self
            .preferences
            .conversation_mode_states
            .auto
            .bind(&self.history.active_conversation_id);
        // #2424: bound to this conversation so its draft persists
        // to THIS conversation's plan.md, not a shared/global one.
        let turn_plan_draft_sink = self.preferences.conversation_mode_states.plan_draft.bind(
            &self.history.active_conversation_id,
            plan_objective(self.history.active_prompt_context.as_ref()),
            &persist_plan_to_disk,
        );
        let local_panes = self.tools.devops.as_mut().filter(|p| {
            p.enabled()
                && turn.model_input_origin.is_operator()
                && self.preferences.active_operating_mode == OperatingMode::DevOps
        });
        let pane_active = local_panes.is_some();
        let pane_pi_enabled = local_panes.as_ref().is_some_and(|p| p.pi_enabled);
        let local_panes = std::sync::Mutex::new(local_panes);
        let drive_pane = |args: &serde_json::Value| {
            let mut guard = local_panes
                .lock()
                .map_err(|_| "DevOps pane unavailable".to_owned())?;
            let pane = guard.as_deref_mut().ok_or("No operator pane")?;
            if self.env.cfg.tool_exposure().read_only
                && args["action"] != "read"
                && args["action"] != "pi_read"
            {
                return Err("Read-only tool profile".into());
            }
            pane.call(pane_intent, args, self.ui.ask_surface)
                .map_err(|e| format!("{e:#}"))
        };
        let devops_pane = pane_active.then_some(&drive_pane as &newt_core::agentic::DevOpsPane<'_>);
        let herdr_state = std::sync::Mutex::new(
            self.tools
                .herdr_panes
                .as_mut()
                .filter(|_| turn.model_input_origin.is_operator()),
        );
        let herdr_call = |args: &serde_json::Value| {
            let mut guard = herdr_state
                .lock()
                .map_err(|_| "Herdr panes unavailable".to_owned())?;
            let panes = guard.as_deref_mut().ok_or("No Herdr panes")?;
            panes
                .call(
                    args,
                    self.env.cfg.tool_exposure().read_only,
                    self.ui.ask_surface,
                )
                .map_err(|e| format!("{e:#}"))
        };
        let herdr_panes_tool = herdr_state
            .lock()
            .is_ok_and(|g| g.is_some())
            .then_some(&herdr_call as &newt_core::agentic::DevOpsPane<'_>);
        let lead = crate::herding::lead(
            self.members.flock.as_deref(),
            turn.herd_owner,
            self.history.active_prompt_context.as_ref(),
            turn.herd_enabled,
        );
        let herd_call = |args: &serde_json::Value| {
            lead.as_ref().ok_or("Herding unavailable")?.call(args, |r| {
                crate::herding::review(
                    r,
                    self.ui.ask_surface,
                    self.members.worker_feedback.as_ref(),
                )
            })
        };
        let herding = lead
            .is_some()
            .then_some(&herd_call as &newt_core::agentic::flock::HerdTool<'_>);
        let operating_mode_control = (self.preferences.active_operating_mode
            == OperatingMode::Auto)
            .then_some(&turn_auto_mode_control as &dyn newt_core::agentic::OperatingModeControl);
        // Session disclosure filter: register the live provider secret
        // so a tool result or summary echoing it is value-redacted
        // before it reaches the model. Outlives the ChatCtx below.
        if let Some(key) = self.backend.inf_key.as_ref() {
            request.turn_secrets.register(key.clone());
        }
        let session_disclosure = request.turn_secrets.clone();
        // Also install it on this thread so the memory / observation /
        // compaction / spill paths (via `redact_secrets`) value-filter
        // against the same secret. The turn runs on this thread
        // (`block_in_place` + current-thread `block_on`), so the TLS is
        // visible throughout.
        let _disclosure_guard =
            newt_core::ocap::scoped_session_disclosure(session_disclosure.clone());
        let turn_smart_harness = match session_smart_harness(
            &mut self.tools.smart_sessions,
            self.tools.smart_config.as_ref(),
            (&self.history.active_conversation_id, || messages.len() > 2),
            (self.env.workspace, turn_caveats),
            (&self.backend.inf_url, self.backend.inf_kind, turn_api),
        ) {
            Ok(harness) => harness,
            Err(error) => {
                print_newt(
                    &format!("smart harness: {error}"),
                    self.ui.color,
                    self.ui.verbose,
                );
                self.ui.surface.turn_ended();
                return None;
            }
        };
        #[cfg(feature = "live-spill")]
        let live_output = live_spill
            .as_ref()
            .map(|spill| spill.clone() as std::sync::Arc<dyn newt_core::LiveOutput>);
        #[cfg(not(feature = "live-spill"))]
        let live_output = None;
        let response = with_live_spill_watch(
            request.interruptible,
            request.turn_cancel,
            request.spill.mouse_tier,
            spill_input,
            || {
                // #1285: build the model-free where_is index once per session
                // (the gather is a capped, cheap structural walk — no model,
                // no network). The typed-verdict lookup then rides this turn.
                finish_nav_warmup(
                    &self.env.rt,
                    &mut self.indexes.nav_warmup,
                    &mut self.indexes.where_is_index,
                    &mut self.indexes.nav_session,
                );
                // Iteration #3: while the warm-up is still building, do NOT
                // rebuild inline either — this turn rides the regex floor.
                if self.indexes.nav_warmup.is_none()
                    && (self.indexes.where_is_index.is_none()
                        || self.indexes.nav_session.usage.is_none())
                {
                    ensure_nav_indexes(
                        self.env.workspace,
                        &self.env.cfg,
                        &mut self.indexes.where_is_index,
                        &mut self.indexes.nav_session,
                        &self.indexes.index_status,
                        newt_core::config::context_index_enabled(&self.env.cfg),
                        live_output.clone(),
                    );
                }
                tokio::task::block_in_place(|| {
                    let turn = chat_complete_routed(
                        ChatCtx {
                            shell_dialect: self.env.shell_dialect,
                            command_budget: self.env.command_budget,
                            // #2313 b3: the session-scoped allowance
                            // constructed above, shared with the
                            // summarizer.
                            run_allowance: self.backend.run_allowance.as_deref(),
                            verify_outcomes: newt_core::agentic::verify_outcomes_requested(),
                            round_cap_hit: Some(&mut request.recording.round_cap_hit),
                            smart_harness: turn_smart_harness.as_deref(),
                            rewrites_history: prompt.turn_rewrites_history,
                            url: &self.backend.inf_url,
                            model: &self.backend.inf_model,
                            kind: self.backend.inf_kind,
                            api_key: self.backend.inf_key.as_deref(),
                            messages,
                            task: &turn.task,
                            workspace: self.env.workspace,
                            // Preserve root read routing; only a distinct operator cwd
                            // changes the default for commands in this turn.
                            default_command_cwd: (self.env.session_cwd
                                != std::path::Path::new(self.env.workspace))
                            .then_some(self.env.session_cwd.as_path()),
                            worktree_session: Some(&self.env.worktree_session),
                            color: self.ui.color,
                            // Step 25.4 (#568): `[tui].markdown` ∧
                            // `/markdown` override ∧ color.
                            markdown: markdown_enabled(&self.env.cfg, self.ui.color),
                            // Step 26.3 (#584): offload oversized tool
                            // results to the session spill store.
                            tool_offload: prompt.features.tool_offload,
                            spill_store: Some(
                                &self.stores.spill_store as &dyn newt_core::SpillStore,
                            ),
                            disclosure: Some(&session_disclosure),
                            compaction_store: Some(
                                &self.stores.compaction_store as &dyn newt_core::SpillStore,
                            ),
                            // Step 26.4 (#583): scratchpad state.
                            scratchpad: prompt.features.scratchpad,
                            scratchpad_store: Some(
                                &self.stores.scratchpad_store as &dyn newt_core::ScratchpadStore,
                            ),
                            // Step 26.5.5 (#582): the code_search tool's
                            // searcher — Some only when semantic is on.
                            code_search: prompt.semantic_embedder.as_deref().map(|e| {
                                newt_core::CodeSearch {
                                    embedder: e,
                                    index: self.indexes.semantic_index.as_ref(),
                                    top_k: prompt.semantic_cfg.top_k,
                                    steer: Some(&self.indexes.retrieval_steer),
                                    status: Some(&self.indexes.index_status),
                                }
                            }),
                            // #1285: the exact typed-verdict symbol
                            // lookup — Some once the model-free index
                            // is built (first turn), degrading honestly.
                            where_is: self.indexes.where_is_index.as_ref(),
                            nav: Some(newt_core::NavToolCtx {
                                workspace: self.env.workspace,
                                where_is: self.indexes.where_is_index.as_ref(),
                                usage: self.indexes.nav_session.usage.as_ref(),
                                graph: self.indexes.nav_session.graph.as_ref(),
                                project: self.indexes.nav_session.project.as_ref(),
                                files: Some(self.indexes.nav_session.files.as_slice()),
                                status: Some(&self.indexes.index_status),
                            }),
                            // #TEC Pass 1: resolve the tool-exposure
                            // controller policy from `[tool_exposure]`.
                            // Default `full` = identity (unchanged
                            // advertised catalog); `auto`/`minimal`
                            // size the schema set to the live budget.
                            exposure: newt_core::ExposureSettings {
                                // #2938: a system prompt file is the
                                // whole system message.
                                pane_intent,
                                pane_pi_enabled,
                                verbatim_system: matches!(self.context.last_override, Ok(Some(_))),
                                // `[prompt] components`: `card` off (config load
                                // checked its tools are hidden).
                                omit_card: !prompt.turn_components.is_on_id("card"),
                                ..prompt
                                    .turn_exposure
                                    .clone()
                                    .with_runbook(
                                        self.preferences.active_operating_mode,
                                        request.runbook,
                                    )
                                    .with_operator_tools(
                                        self.env.workspace,
                                        turn_caveats,
                                        self.backend.run_allowance.is_none(),
                                    )
                            },
                            // Step 26.6a (#585): the experiential store
                            // for record/recall — Some only when on.
                            experience_store: prompt.features.experiential.then_some(
                                &self.stores.experience_store as &dyn newt_core::ExperienceStore,
                            ),
                            // Step 26.6b (#586): the plan ledger for
                            // update_plan — Some only when on.
                            step_ledger: prompt
                                .features
                                .scheduled
                                .then_some(self.stores.step_ledger as &dyn newt_core::StepLedger),
                            // #307: the clamped effective caveats (base ∩
                            // preset). Identical to `cap.caveats()` when no
                            // posture is active.
                            caveats: turn_caveats,
                            persona_tools: request.persona_tools,
                            cognition: request.cognition,
                            chat_completions_capability: turn_capabilities.chat_completions(),
                            responses_capability: turn_capabilities.responses(),
                            openai_api: turn_api,
                            output_allowance: limits.model_tune.and_then(|t| t.output_allowance),
                            overflow_retry: limits
                                .model_tune
                                .and_then(|t| t.overflow_retry)
                                .unwrap_or_default(),
                            attempt_ledger: Some(request.turn_attempts),
                            reasoning_replay_scope: turn_capabilities.reasoning_replay_scope(),
                            emits_leading_reasoning: turn_capabilities.emits_leading_reasoning(),
                            max_tool_rounds: limits.tool_round_limit.rounds,
                            narration_nudge_cap: limits.narration_nudge_cap,
                            // #1162: the /nudge dial — env set by the
                            // /nudge command; off = no action-pressure.
                            action_nudges: !limits.nudges_off,
                            prompt_disposition: prompt.turn_disposition,
                            prompt_intake: Some(&turn.prompt_intake),
                            no_progress: self.backend.choice.no_progress,
                            workflow_grace_rounds: limits.workflow_grace_rounds,
                            tool_output_lines: tool_output_lines(&self.env.cfg),
                            debug: debug_mode(&self.env.cfg),
                            trace: trace_mode(&self.env.cfg),
                            num_ctx: limits.window.num_ctx,
                            connect_timeout_secs: connect_timeout_secs(&self.env.cfg),
                            inference_timeout_secs: inference_timeout_secs(&self.env.cfg),
                            mid_loop_trim_threshold: limits.mid_loop_trim,
                            compaction_trigger_policy: limits.compaction_trigger_policy,
                            mid_loop_trim_tokens: limits.mid_loop_trim_tokens,
                            max_ok_input: limits.window.max_ok_input,
                            build_check_cmd: build_check_cmd(&self.env.cfg),
                            safe_context: limits.window.safe_context,
                            // #2907 P2 3: the resolved card's
                            // `output_ceiling_tokens` rides the
                            // SAME per-turn capability decision
                            // as every other card layer; the
                            // loop-side seam is complete and
                            // tested in newt-core.
                            output_ceiling: turn_capabilities.output_ceiling(),
                            // The TUI recovers hard context-window 400s by
                            // parsing the endpoint's real limit and persisting
                            // it to model-capabilities.json (the probe cache
                            // stays TUI-side). See issue #223.
                            recover_cw_400: Some(recover_context_window_400),
                            note_sink: Some(&mut note_sink),
                            note_nudge: Some(&mut self.memory.note_nudge),
                            // Recall over past conversations (Step 17.5).
                            recall_source: request.recall_source,
                            // The session spill/compaction reader stays
                            // available in both memory disclosure modes.
                            memory_source: Some(request.memory_source),
                            // Summarize-don't-discard (Step 18.4, #247).
                            summarizer: request.summarizer,
                            compress_state: Some(&mut self.memory.compress_state),
                            tool_events: Some(&mut request.recording.tool_events),
                            phantom_reaches: Some(&mut request.recording.phantom_reaches),
                            end_reason: Some(&mut request.recording.end_reason),
                            // W0 (#1511): the solve contract is a
                            // headless-lane artifact — the TUI
                            // session records nothing here.
                            solve_obs: None,
                            // #263: present only when prompting is on —
                            // the loop blocks on the prompt like a long
                            // tool call; None keeps denials verbatim.
                            permission_gate: request
                                .permission_gate
                                .map(|g| g as &mut dyn newt_policy::PermissionGate),
                            // Phase 20: per-round capability evidence +
                            // the learned estimate calibration.
                            on_round_usage: Some(&mut on_obs),
                            estimate_ratio: limits.estimate_ratio,
                            estimation: self
                                .env
                                .cfg
                                .context
                                .as_ref()
                                .map(|c| c.estimation)
                                .unwrap_or_default(),
                            summary_input_cap_floor_chars: self
                                .env
                                .cfg
                                .context
                                .as_ref()
                                .map(|c| c.summary_input_cap_floor_chars)
                                .unwrap_or(8_192),
                            input_ceiling_pct: limits.input_ceiling_pct,
                            low_budget_pct: self
                                .env
                                .cfg
                                .context
                                .as_ref()
                                .map(|c| c.low_budget_pct)
                                .unwrap_or(15)
                                .clamp(1, 50),
                            // #307: the active preset's exec floor — the
                            // ceiling the --disable-ocap bypass cannot
                            // cross. None when no posture is active.
                            exec_floor: request.exec_floor,
                            // retry technique: the per-turn write ledger (Some
                            // only under a `retry` profile). The write tools
                            // record into it; the post-turn gate reverts from it.
                            write_ledger: request.retry_ledger,
                            attribution: Some(&self.tools.attribution_ledger),
                            // Esc-to-interrupt flag, tripped by the watcher.
                            cancel: Some(request.turn_cancel),
                            live_output,
                            // #1640: Rich TUI completed spill renderer for interactive
                            // completed tool output viewport. Only on Rich TUI + live-spill.
                            #[cfg(all(feature = "rich-tui", feature = "live-spill"))]
                            completed_spill_renderer: if self.ui.surface_is_rich {
                                // The live renderer when there is one; the bare
                                // ARCHIVE when there is not. Under the cockpit
                                // `live_spill` is deliberately None — the presenter
                                // drops the cursor motion a viewport paints with —
                                // and that used to take retention down with it, so
                                // no id was minted and history could not be
                                // reopened at all. Retention does not need a
                                // screen.
                                Some(
                                    live_spill
                                        .as_ref()
                                        .map(|spill| {
                                            spill.clone()
                                                as std::sync::Arc<
                                                    dyn newt_core::agentic::CompletedSpillRenderer,
                                                >
                                        })
                                        .unwrap_or_else(|| {
                                            self.stores.completed_spills.clone()
                                                as std::sync::Arc<
                                                    dyn newt_core::agentic::CompletedSpillRenderer,
                                                >
                                        }),
                                )
                            } else {
                                None
                            },
                            #[cfg(not(all(feature = "rich-tui", feature = "live-spill")))]
                            completed_spill_renderer: None,
                            // PR4 (#461): the embedded git tool, now
                            // always advertised (carries `init` for a
                            // not-yet-a-repo workspace).
                            git_tool: self
                                .tools
                                .session_git_tool
                                .as_ref()
                                .map(|g| g as &dyn newt_core::agentic::GitTool),
                            devops_pane,
                            herdr_panes: herdr_panes_tool,
                            herding,
                            operating_mode_control,
                            plan_mode_control: Some(
                                &self.preferences.conversation_mode_states.plan
                                    as &dyn newt_core::agentic::PlanModeControl,
                            ),
                            plan_draft_sink: Some(
                                &turn_plan_draft_sink as &dyn newt_core::agentic::PlanDraftSink,
                            ),
                            // #3772: empty unless the surface
                            // reads keys mid-turn (the cockpit).
                            steering: Some(&*self.members.steering),
                            report_sink: Some(&*self.context.report_sink),
                            reader_source: Some(&newt_core::commit_review::HostReaders),
                        },
                        self.history.active_prompt_context.as_ref(),
                        request.prompt_source,
                        request.artifacts.source,
                        request.artifacts.sink,
                        &mut self.tools.mcp,
                        request.handoff,
                    );
                    self.env.rt.block_on(self.cap.fs_bindings.scope(turn))
                })
            },
        );

        Some(Routed {
            response,
            smart_harness: turn_smart_harness,
            _disclosure_guard,
            _session_disclosure: session_disclosure,
        })
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 22:54 EST | Date: 2026-12-27
