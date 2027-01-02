//! Inspect pending context, tools and member capabilities.
use super::*;

impl Session<'_> {
    pub(super) fn session_limits(
        mode: OperatingMode,
        active_persona: Option<&Persona>,
        cfg: &newt_core::Config,
        recalled: &newt_core::Caveats,
        posture: Option<&ActivePosture>,
        plan_active: bool,
    ) -> newt_core::Caveats {
        operating_mode_caveats(
            cfg.tool_exposure().read_only,
            mode,
            plan_active,
            meet_persona_caveats(effective_caveats(recalled, posture), active_persona),
        )
    }

    pub(super) fn context(
        &mut self,
        command: Command<'_>,
        pane_intent: newt_core::operating_mode::PaneIntent,
        operator: bool,
        herd_owner: Option<newt_core::agentic::flock::Owner>,
        herd_enabled: bool,
    ) -> CommandResult {
        let next_intake = |plan_active: bool| {
            // The task is not known yet, so resolve the style and
            // disposition the way ordinary preparation does for a
            // stand-in action-shaped task: style from the raw
            // intake (a pending Auto selection is peeked, never
            // taken), then the authority clamp.
            let lexicon = self
                .env
                .cfg
                .intake
                .as_ref()
                .map(newt_core::IntakeConfig::to_lexicon)
                .unwrap_or_default();
            let mut intake = newt_core::agentic::PromptIntake::analyze_with(
                "Implement the requested change.",
                &lexicon,
            );
            let auto_selected = (self.preferences.active_operating_mode == OperatingMode::Auto
                && !plan_active
                && intake.disposition() == newt_core::agentic::PromptDisposition::Act)
                .then(|| {
                    self.preferences
                        .conversation_mode_states
                        .auto
                        .pending_for(&self.history.active_conversation_id)
                })
                .flatten();
            let style = effective_operating_mode(
                self.preferences.active_operating_mode,
                &intake,
                plan_active,
                auto_selected,
            );
            apply_operating_mode_to_intake(
                if plan_active {
                    OperatingMode::Plan
                } else {
                    self.preferences.active_operating_mode
                },
                &mut intake,
            );
            attribute_carried_plan_clamp(
                &mut intake,
                self.preferences.active_operating_mode,
                plan_active,
            );
            announce_plan_handoff(
                &mut intake,
                self.members.shepherd_host.as_ref(),
                &self.env.cfg,
                &self.backend.choice,
            );
            (intake, style)
        };
        let session_catalog =
            |project,
             caveats: Option<&newt_core::Caveats>,
             plan_active,
             disposition,
             include_lead: bool,
             smart_harness: Option<&newt_core::agentic::smart_harness::SmartHarness>| {
                // The same derivation the wire loops run, with each
                // presence flag read from the same session state that
                // fills the turn's `ChatCtx`.
                let mut exposure = newt_core::ExposureSettings::from(self.env.cfg.tool_exposure())
                    .with_project(project)
                    .for_operating_mode(self.preferences.active_operating_mode)
                    .with_runbook(
                        self.preferences.active_operating_mode,
                        &self.env.cfg.runbook(),
                    );
                if let Some(caveats) = caveats {
                    exposure = exposure.with_operator_tools(
                        self.env.workspace,
                        caveats,
                        self.backend.run_allowance.is_none(),
                    );
                }
                let features = context_features(
                    &self.env.cfg,
                    context_manager(&self.env.cfg, self.context.context_manager_override),
                    &self.context.context_features_override,
                    self.backend.inf_kind,
                );
                let semantic = crate::turn_system::session_semantic_config(&self.env.cfg);
                let tools = newt_core::agentic::tool_set::preview_tool_set(
                    &newt_core::agentic::tool_set::ToolSetInputs {
                        mcp: &self.tools.mcp,
                        advertise: newt_core::agentic::tool_set::Advertise {
                            save_note: true,
                            recall: self.history.conversation_store.is_some(),
                            memory_fetch: true,
                            git_read_scope: None,
                            scratchpad: features.scratchpad,
                            code_search: features.semantic
                                && semantic_embedder_unavailable_reason(&semantic).is_none(),
                            experiential: features.experiential,
                            scheduled: features.scheduled,
                            devops: self.tools.devops.as_ref().is_some_and(|p| p.enabled()),
                            herdr: self.tools.herdr_panes.is_some(),
                            herding: include_lead && herd_enabled && herd_owner.is_some(),
                            operating_mode: self.preferences.active_operating_mode
                                == OperatingMode::Auto,
                            plan_mode: true,
                            plan_mode_active: plan_active,
                        },
                        command_budget: self.env.command_budget,
                        shell_dialect: self.env.shell_dialect,
                        persona_tools: self
                            .context
                            .active_persona
                            .as_ref()
                            .and_then(|p| p.profile.tools.as_deref()),
                        smart_harness,
                        disposition,
                        exposure: &exposure,
                        exposure_budget_tokens: self.context.last_exposure_budget,
                        estimation: self
                            .env
                            .cfg
                            .context
                            .as_ref()
                            .map(|c| c.estimation)
                            .unwrap_or_default(),
                        openai_compatible: self.backend.inf_kind == newt_core::BackendKind::Openai,
                    },
                    self.tools
                        .smart_config
                        .as_ref()
                        .map(|cfg| &cfg.adjudication),
                );
                (exposure, tools)
            };
        // #3569: durable sub-agents, and `/flock shepherd` (what
        // `/shepherding` was).
        if crate::commands::flock::names_flock(command.body)
            && !crate::commands::flock::names_tui(command.body)
        {
            let capture = || {
                let route =
                    crate::shepherd_run::follow_route(&self.env.cfg, &self.backend.choice, false)?;
                let destination = crate::shepherd_run::destination_id(&self.env.cfg, &route)?;
                let recalled = self
                    .permissions
                    .permission_state
                    .recalled_caveats(
                        self.permissions.cap.caveats(),
                        self.permissions.cap.delegation().map(|d| d.caveats()),
                    )
                    .map_err(|e| e.to_string())?;
                let plan_active = self.preferences.conversation_mode_states.plan.is_active();
                let caveats = Self::session_limits(
                    self.preferences.active_operating_mode,
                    self.context.active_persona.as_ref(),
                    &self.env.cfg,
                    &recalled,
                    newt_policy::posture::active_posture().as_ref(),
                    plan_active,
                );
                let (caveats, project) = self.permissions.session_caveats.for_turn(
                    self.env.workspace,
                    &self.env.cfg,
                    caveats,
                );
                let smart = session_smart_harness(
                    &mut self.tools.smart_sessions,
                    self.tools.smart_config.as_ref(),
                    (&self.history.active_conversation_id, || {
                        self.memory.manager.build_messages("", "").len() > 2
                    }),
                    (self.env.workspace, &caveats),
                    (
                        &self.backend.inf_url,
                        self.backend.inf_kind,
                        self.backend.choice.api,
                    ),
                )
                .map_err(|e| e.to_string())?;
                let (intake, _) = next_intake(plan_active);
                let (_, catalog) = session_catalog(
                    project,
                    None,
                    plan_active,
                    intake.disposition(),
                    false,
                    smart.as_deref(),
                );
                let tools = catalog
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|tool| tool["function"]["name"].as_str())
                    .map(str::to_owned)
                    .collect();
                Ok(newt_core::agentic::flock::MemberAuthority {
                    caveats,
                    tools,
                    route,
                    destination,
                })
            };
            let reply = crate::commands::flock::run(
                command.body,
                self.members.flock.as_deref(),
                self.ui.terminal_owns_turn,
                capture,
            );
            if let Some((name, access)) = &reply.started {
                if let (Some(flock), Some(owner)) = (self.members.flock.as_deref(), herd_owner) {
                    if let Some(id) = flock.id_of(name) {
                        flock.bind_worker(id, owner, access);
                    }
                }
                crate::event_receipt::flock_started(name, access);
            }
            if let Some(words) = &reply.triage {
                if operator {
                    for line in crate::herding::manage(self.members.worker_feedback.as_ref(), words)
                    {
                        print_newt(&line, self.ui.color, self.ui.verbose);
                    }
                }
            }
            if let Some(name) = &reply.review {
                let result = crate::herding::lead(
                    self.members.flock.as_deref(),
                    herd_owner,
                    self.history.active_prompt_context.as_ref(),
                    herd_enabled && !self.preferences.conversation_mode_states.plan.is_active(),
                )
                .ok_or_else(|| "Worker review unavailable in this conversation".to_string())
                .and_then(|lead| {
                    lead.review(name, |r| {
                        crate::herding::review(
                            r,
                            self.ui.ask_surface,
                            self.members.worker_feedback.as_ref(),
                        )
                    })
                });
                print_newt(
                    &result.unwrap_or_else(|s| s),
                    self.ui.color,
                    self.ui.verbose,
                );
            }
            if let Some(name) = &reply.stopped {
                crate::event_receipt::flock_stopped(name);
            }
            for said in &reply.lines {
                print_newt(said, self.ui.color, self.ui.verbose);
            }
            println!();
            return Ok(Some(Step::Prompt));
        }
        if command.body == "context" || command.body.starts_with("context ") {
            // Step 24.8 (#559) / Step 26.1 (#588): the context-manager
            // preset selector + composable feature toggles. Only
            // `standard` / no features are implemented yet; the rest
            // report "not yet available" (#546 / #582–#586). Dispatch
            // is a pure, unit-tested helper.
            let rest = command.body.strip_prefix("context").unwrap_or("").trim();
            let sources = memory_fetch_source(
                None,
                None,
                &self.stores.spill_store,
                &self.stores.compaction_store,
                None,
            );
            if let Some(result) = self.stores.context_recorder.command(
                rest,
                &sources,
                self.ui.surface_is_rich,
                self.ui.surface.as_mut(),
                self.ui.terminal_owns_turn,
            ) {
                match result {
                    Ok(text) if !text.is_empty() => {
                        print_newt(&text, self.ui.color, self.ui.verbose);
                    }
                    Ok(_) => {}
                    Err(error) => print_newt(
                        &format!("Context browser · {error}"),
                        self.ui.color,
                        self.ui.verbose,
                    ),
                }
                self.ui.surface.save_history();
                println!();
                return Ok(Some(Step::Prompt));
            }
            if rest == "stats" {
                // Step 26.2 (#588): the experimentation dashboard —
                // needs runtime state (live gauge + compression
                // counters), so it's handled here, not in the pure
                // dispatch helper.
                let manager = context_manager(&self.env.cfg, self.context.context_manager_override);
                let compaction_policy = compaction_trigger_policy(&self.env.cfg);
                let compaction_policy_source = compaction_trigger_policy_source(&self.env.cfg);
                let features = context_features(
                    &self.env.cfg,
                    manager,
                    &self.context.context_features_override,
                    self.backend.inf_kind,
                );
                // Step 26.3: surface tool_offload's measured impact.
                let impact = features.tool_offload.then(|| {
                    use newt_core::SpillStore;
                    (
                        self.stores.spill_store.unique_objects(),
                        self.stores.spill_store.unique_offloaded_chars(),
                    )
                });
                let scratch_impact = features.scratchpad.then(|| {
                    use newt_core::ScratchpadStore;
                    (
                        self.stores.scratchpad_store.keys_count(),
                        self.stores.scratchpad_store.state_chars(),
                    )
                });
                let sem_impact = features.semantic.then(|| {
                    use newt_core::SemanticIndex;
                    (
                        self.indexes.semantic_index.chunks_indexed(),
                        self.indexes.semantic_index.indexed_chars(),
                    )
                });
                let exp_impact = features.experiential.then(|| {
                    use newt_core::ExperienceStore;
                    (
                        self.stores.experience_store.count(),
                        self.stores.experience_store.total_chars(),
                    )
                });
                let plan_impact = features.scheduled.then(|| {
                    use newt_core::StepLedger;
                    (
                        self.stores.step_ledger.count(),
                        self.stores.step_ledger.done_count(),
                    )
                });
                for line in context_stats_text(
                    self.context.token_gauge,
                    &self.memory.compress_state.counters(),
                    compaction_policy,
                    compaction_policy_source,
                    features,
                    impact,
                    scratch_impact,
                    sem_impact,
                    exp_impact,
                    plan_impact,
                ) {
                    print_newt(&line, self.ui.color, self.ui.verbose);
                }
            } else if rest == "request" {
                // #2959: preview the next request from an OWNED snapshot.
                // Shared borrows only: no sink write, store, queued-style
                // consumption, permission quarantine or inference call is
                // reachable from here.
                let posture = newt_policy::posture::active_posture();
                let preview = self
                    .permissions
                    .permission_state
                    .peek_recalled_caveats(
                        self.permissions.cap.caveats(),
                        self.permissions.cap.delegation().map(|d| d.caveats()),
                    )
                    .map_err(|e| e.to_string())
                    .and_then(|recalled| {
                        let plan_active =
                            self.preferences.conversation_mode_states.plan.is_active();
                        let caveats = Self::session_limits(
                            self.preferences.active_operating_mode,
                            self.context.active_persona.as_ref(),
                            &self.env.cfg,
                            &recalled,
                            posture.as_ref(),
                            plan_active,
                        );
                        let (caveats, project) = self.permissions.session_caveats.for_turn(
                            self.env.workspace,
                            &self.env.cfg,
                            caveats,
                        );
                        let (intake, style) = next_intake(plan_active);
                        let disposition = intake.disposition();
                        let turn_components = self.env.cfg.prompt_components().unwrap_or_default();
                        let ws_state = workspace_state_block(self.env.workspace, &caveats.fs_read);
                        let runtime_ctx = runtime_context_parts(
                            &self.backend.inf_model,
                            &self.backend.inf_url,
                            self.backend.inf_kind,
                            &self.tools.session_identity,
                            disposition,
                        );
                        let mut controls = session_control_prompt(
                            self.preferences.active_operating_mode,
                            style,
                            posture.as_ref(),
                        );
                        if let Some(panes) = &self.tools.devops {
                            panes.append_drive_guidance(&mut controls, pane_intent);
                        }
                        if let Some(held) = self.permissions.approve.attention() {
                            controls.push_str(&held);
                        }
                        let communication_style = self
                            .history
                            .tabs
                            .active()
                            .sidecar
                            .personality
                            .resolve(
                                self.context
                                    .active_persona
                                    .as_ref()
                                    .and_then(|p| p.profile.personality),
                            )
                            .prompt_block();
                        let (exposure, tools) = session_catalog(
                            project,
                            Some(&caveats),
                            plan_active,
                            disposition,
                            true,
                            None,
                        );
                        let preview_sink = newt_core::agentic::request_report::ReportSink::new();
                        let scoped_system = (exposure.project.is_some()
                            && !matches!(self.context.last_override, Ok(Some(_))))
                        .then(|| {
                            crate::assemble_session_prompt(
                                self.env.workspace,
                                &self.memory.manager,
                                self.context.active_persona.as_ref(),
                                &self.history.active_conversation_id,
                                &self.env.cfg,
                                Some(&preview_sink),
                                Some(&exposure),
                            )
                        });
                        let turn = crate::turn_system::assemble_turn_system(
                            &crate::turn_system::TurnSystemParts {
                                ws_state: &ws_state,
                                session_cwd: &self.env.session_cwd,
                                runtime: &runtime_ctx,
                                components: &turn_components,
                                system: scoped_system.as_deref().unwrap_or(&self.context.system),
                                session_controls: &controls,
                                communication_style: &communication_style,
                                is_clarification_answer: false,
                                decision_notes: "",
                            },
                        );
                        // Session annotations (identity/provider labels) plus
                        // this turn's; a later label replaces an earlier one,
                        // as `ReportSink::annotate` does.
                        let mut notes = if scoped_system.is_some() {
                            preview_sink.snapshot_notes()
                        } else {
                            self.context.report_sink.snapshot_notes()
                        };
                        for n in turn.notes {
                            notes.retain(|k| k.label != n.label);
                            notes.push(n);
                        }
                        // `card` off sends no second system message.
                        let mut system_texts = vec![turn.text];
                        if turn_components.is_on_id("card") {
                            system_texts.push(
                                newt_core::agentic::request_preview::active_prompt_card_preview(
                                    &exposure, &intake,
                                ),
                            );
                        }
                        newt_core::agentic::request_preview::RequestSnapshot {
                            system_texts,
                            tools: newt_core::agentic::request_preview::wire_tools(
                                self.backend.inf_kind,
                                self.backend.choice.api,
                                &tools,
                            ),
                            notes,
                            omitted: "the per-turn head blocks (working memory, \
                        code evidence, experience, plan); the harness's \
                        observed-report system text. SmartHarness checks \
                        the conversation when sending. The active-prompt card uses placeholder \
                        prompt addresses and a stand-in action-shaped task, \
                        and the tool budget is the last turn's. Anthropic and \
                        Responses join system messages on the wire; they are \
                        listed separately here."
                                .to_string(),
                        }
                        .report()
                        .map_err(|e| e.to_string())
                    });
                match preview {
                    Ok(report) => {
                        print_newt(
                            "next request (preview; nothing sent):",
                            self.ui.color,
                            self.ui.verbose,
                        );
                        for line in report.to_markdown().lines() {
                            print_newt(line, self.ui.color, self.ui.verbose);
                        }
                    }
                    Err(e) => print_newt(&format!("error: {e}"), self.ui.color, self.ui.verbose),
                }
            } else if rest == "show" {
                // Build the outbound message set fresh and render a
                // compact per-message breakdown so the operator can
                // see exactly what fills the window right now.
                let msgs = self.memory.manager.build_messages("", "");
                let mut total = 0usize;
                print_newt(
                    "context contents (freshly built):",
                    self.ui.color,
                    self.ui.verbose,
                );
                for (i, m) in msgs.iter().enumerate() {
                    let chars = m.content.chars().count();
                    total += chars;
                    let preview: String = m.content.chars().take(60).collect::<String>();
                    let preview = preview.replace('\n', " ");
                    print_newt(
                        &format!(
                            "  [{i:>2}] {:<9} {chars:>7} chars  {preview}",
                            m.role.as_str()
                        ),
                        self.ui.color,
                        self.ui.verbose,
                    );
                }
                print_newt(
                    &format!(
                        "  total: {} messages, {total} chars (~{} tokens)",
                        msgs.len(),
                        total / 4
                    ),
                    self.ui.color,
                    self.ui.verbose,
                );
            } else {
                let result = handle_context_command(
                    rest,
                    &self.env.cfg,
                    self.context.context_manager_override,
                    &self.context.context_features_override,
                    self.backend.inf_kind,
                );
                for line in &result.lines {
                    print_newt(line, self.ui.color, self.ui.verbose);
                }
                if let Some(m) = result.set_manager {
                    self.context.context_manager_override = Some(m);
                }
                if let Some((f, on)) = result.set_feature {
                    self.context.context_features_override.set(f, Some(on));
                }
                if let Some(sz) = result.set_budget {
                    self.context.context_size_override = if sz == 0 { None } else { Some(sz) };
                }
                if let Some(policy) = result.set_compaction_trigger_policy {
                    // Through the SAME writer `/settings
                    // compaction` uses (#2009 PR7), so the verb and
                    // the field cannot set different policies.
                    match policy {
                        CompactionTriggerPolicyOverride::Set(policy) => {
                            newt_core::process_env::set_var(
                                "NEWT_COMPACTION_TRIGGER",
                                policy.keyword(),
                            );
                        }
                        CompactionTriggerPolicyOverride::Reset => {
                            newt_core::process_env::remove_var("NEWT_COMPACTION_TRIGGER");
                        }
                    }
                }
            }
            self.ui.surface.save_history();
            println!();
            return Ok(Some(Step::Prompt));
        }
        if let Some(fact) = command.body.strip_prefix("remember ") {
            // Route the fact through MemoryManager::add_note —
            // the first note-capable provider (NoteStore) wins.
            match self.memory.manager.add_note(fact) {
                Ok(()) => {
                    // #2085 PR-E2: journal the append, not the
                    // note. The size crosses; the operator's words
                    // do not.
                    crate::event_receipt::note_appended(fact.len());
                    print_newt(&format!("Noted: {fact}"), self.ui.color, self.ui.verbose);
                }
                Err(e) => print_newt(&format!("error: {e}"), self.ui.color, self.ui.verbose),
            }
            println!();
            return Ok(Some(Step::Prompt));
        }

        Ok(None)
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 22:54 EST | Date: 2026-12-27
