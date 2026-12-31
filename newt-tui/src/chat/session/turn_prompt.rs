//! Resolve the authority and assemble the ephemeral messages for one backend attempt.
use super::*;

pub(super) struct PreparedPrompt {
    pub(super) turn_disposition: newt_core::agentic::PromptDisposition,
    pub(super) plan_before: newt_core::PlanSnapshot,
    pub(super) turn_rewrites_history: bool,
    pub(super) features: newt_core::ContextFeatureSet,
    pub(super) recalled_caveats: newt_core::Caveats,
    pub(super) turn_caveats: newt_core::Caveats,
    pub(super) turn_exposure: newt_core::ExposureSettings,
    pub(super) turn_components: newt_core::prompt_components::ComponentSet,
    pub(super) semantic_cfg: newt_core::SemanticConfig,
    pub(super) semantic_embedder: Option<Arc<dyn newt_core::Embedder>>,
    pub(super) messages: Vec<newt_core::MemMessage>,
}

/// The prompt may update context, navigation, pane discovery and pending
/// notices. It can inspect, but cannot spend or modify, session permissions.
pub(super) struct Assembly<'a, 'session> {
    pub(super) env: &'a Environment<'session>,
    pub(super) ui: &'a Surface<'session>,
    pub(super) backend: &'a Backend<'session>,
    pub(super) permissions: &'a Permissions,
    pub(super) preferences: &'a Preferences,
    pub(super) context: &'a mut Context,
    pub(super) history: &'a mut History,
    pub(super) tools: &'a mut Tools,
    pub(super) indexes: &'a mut Indexes,
    pub(super) memory: &'a SessionMemory,
    pub(super) stores: &'a Stores<'session>,
    pub(super) members: &'a Members,
}

impl Assembly<'_, '_> {
    pub(super) fn prepare(&mut self, turn: &Turn) -> anyhow::Result<PreparedPrompt> {
        let prompt_intake = &turn.prompt_intake;
        let task = turn.task.as_str();
        let turn_posture = &turn.turn_posture;
        let turn_operating_mode = turn.turn_operating_mode;
        let is_clarification_answer = turn.is_clarification_answer;
        let pane_intent = turn.pane_intent;
        // Build message list from memory manager. A fresh runtime
        // block is prepended to the (frozen) system prompt EACH turn
        // so the model can actually see its own name, the harness,
        // the backend, and the current time — env-vars the agent
        // would otherwise hallucinate (issue: model confabulated an
        // identity for commit attribution). build_messages only uses
        // the system string to fill message[0], so per-turn variation
        // is safe.
        // Step 26.3/26.4: resolve the per-turn feature set once (used
        // for the <state> injection here and the ChatCtx fields below).
        let turn_disposition = prompt_intake.disposition();
        self.preferences
            .conversation_mode_states
            .plan
            .begin_turn(turn_disposition);
        #[cfg(all(unix, feature = "rich-tui"))]
        self.preferences
            .conversation_mode_states
            .plan
            .begin_plan_display(turn_disposition);
        // Plan-before-act: what the ledger held before this turn,
        // so the turn-end hook can tell a plan set now from one
        // carried over.
        let plan_before = newt_core::StepLedger::snapshot(self.stores.step_ledger);
        let turn_manager = context_manager(&self.env.cfg, self.context.context_manager_override);
        let turn_features = context_features(
            &self.env.cfg,
            turn_manager,
            &self.context.context_features_override,
            self.backend.inf_kind,
        );
        // Step 24.8 (#559): the selected preset's rewrite policy. This
        // is what makes `/context manager append-only` mean something —
        // without it the selector would confirm a setting the loop
        // never reads.
        let turn_rewrites_history = turn_manager.rewrites_history();
        let scratchpad_on = turn_features.scratchpad;
        let semantic_on = turn_features.semantic;
        if crate::settings_form::shepherding() != newt_core::config::ShepherdSetting::On {
            self.tools.herdr_panes = None;
        } else if self.tools.herdr_panes.is_none() {
            self.tools.herdr_panes =
                crate::herdr_panes::Panes::open(|k| std::env::var(k).ok(), true);
        }
        let mut session_controls = session_control_prompt(
            self.preferences.active_operating_mode,
            turn_operating_mode,
            turn_posture.as_ref(),
        );
        if let Some(panes) = &self.tools.herdr_panes {
            session_controls.push_str(&panes.note());
        }
        if let Some(panes) = &self.tools.devops {
            panes.append_drive_guidance(&mut session_controls, pane_intent);
        }
        if let Some(held) = self.permissions.approve.attention() {
            session_controls.push_str(&held);
        }
        // Resolve the turn's authority before automatic Git metadata,
        // not only before tool dispatch. The same value is the gate
        // base and the ChatCtx authority later in this turn.
        let recalled_caveats = self.permissions.permission_state.recalled_caveats(
            self.permissions.cap.caveats(),
            self.permissions.cap.delegation().map(|d| d.caveats()),
        )?;
        let turn_caveats = operating_mode_caveats(
            self.env.cfg.tool_exposure().read_only,
            self.preferences.active_operating_mode,
            self.preferences.conversation_mode_states.plan.is_active(),
            meet_persona_caveats(
                effective_caveats(&recalled_caveats, turn_posture.as_ref()),
                self.context.active_persona.as_ref(),
            ),
        );
        let (turn_caveats, turn_project) = self.permissions.session_caveats.for_turn(
            self.env.workspace,
            &self.env.cfg,
            turn_caveats,
        );
        // #2937: name each piece so the request report can attribute it (TUI preview: #2959).
        self.context.refresh_prompt_override(
            self.env,
            self.ui,
            &self.memory.manager,
            &self.history.active_conversation_id,
        );
        let turn_components = self.env.cfg.prompt_components().unwrap_or_default();
        let mut ws_state = workspace_state_block(self.env.workspace, &turn_caveats.fs_read);
        if let Some(note) = environment_change_note(
            std::mem::take(&mut self.history.operator_commands_untold),
            std::mem::take(&mut self.history.resumed_untold),
        ) {
            ws_state.push_str("\n\n");
            ws_state.push_str(&note);
        }
        let runtime_ctx = runtime_context_parts(
            &self.backend.inf_model,
            &self.backend.inf_url,
            self.backend.inf_kind,
            &self.tools.session_identity,
            turn_disposition,
        );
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
        // Resolve current tab overrides against the current persona
        // on every accepted turn. Never bake style into the frozen
        // system/history: switching or clearing a persona must not
        // leave an old block behind. Unspecified style adds no bytes.
        // A project preset applies to the generated guidance and the wire
        // catalog together. Leave a verbatim operator prompt untouched.
        let turn_exposure = newt_core::ExposureSettings::from(self.env.cfg.tool_exposure())
            .with_project(turn_project)
            .for_operating_mode(self.preferences.active_operating_mode);
        let scoped_system = (turn_exposure.project.is_some()
            && !matches!(self.context.last_override, Ok(Some(_))))
        .then(|| {
            crate::assemble_session_prompt(
                self.env.workspace,
                &self.memory.manager,
                self.context.active_persona.as_ref(),
                &self.history.active_conversation_id,
                &self.env.cfg,
                Some(&self.context.report_sink),
                Some(&turn_exposure),
            )
        });
        let assembled =
            crate::turn_system::assemble_turn_system(&crate::turn_system::TurnSystemParts {
                ws_state: &ws_state,
                session_cwd: &self.env.session_cwd,
                runtime: &runtime_ctx,
                components: &turn_components,
                system: scoped_system.as_deref().unwrap_or(&self.context.system),
                session_controls: &session_controls,
                communication_style: &communication_style,
                is_clarification_answer,
                decision_notes: &prompt_intake.decision_notes(),
            });
        for n in &assembled.notes {
            self.context
                .report_sink
                .annotate(&n.label, &n.source, &n.text);
        }
        let mut turn_system = assembled.text;
        // Step 26.4 / 27.4: the working-memory head (usage hints, then
        // the <state> block) rides the ephemeral message[0] and is NEVER
        // persisted to the log. Shared with the headless driver (#2314).
        if let Some(head) = newt_core::agentic::working_memory_head(
            scratchpad_on
                .then_some(&self.stores.scratchpad_store as &dyn newt_core::ScratchpadStore),
            turn_features.scheduled,
        ) {
            self.context.report_sink.annotate(
                "working-memory head",
                "newt_core::agentic::working_memory_head",
                &head,
            );
            turn_system = format!("{head}\n\n{turn_system}");
        }

        let (semantic_cfg, semantic_embedder) =
            self.semantic_context(task, semantic_on, &turn_caveats, &mut turn_system);
        // Step 26.6a (#585): inject the <experience> block (relevant
        // past lessons for this task) at the turn head — ephemeral
        // message[0], never persisted (like <state> / <code_evidence>).
        let experiential_on = turn_features.experiential;
        if experiential_on {
            if let Some(block) = newt_core::experience_block(
                &self.stores.experience_store,
                task,
                newt_core::EXPERIENCE_TOP_K,
            ) {
                self.context.report_sink.annotate(
                    "experience",
                    "newt_core::experience_block",
                    &block,
                );
                turn_system = format!("{block}\n\n{turn_system}");
            }
        }
        // Step 26.6b (#586): inject the compiled <plan> checklist at the
        // turn head as labelled advisory data, not system policy.
        let scheduled_on = turn_features.scheduled;
        let mut plan = scheduled_on
            .then(|| newt_core::plan_block(self.stores.step_ledger))
            .flatten();
        if let (Some(plan), Some(host)) = (&mut plan, &self.members.shepherd_host) {
            if newt_core::config::shepherd_setting(&self.env.cfg).hands_plans_to_members()
                && crate::shepherd_run::seated_on(&self.env.cfg, &self.backend.choice).is_ok()
            {
                if let Some(guidance) = plan_check_notices(
                    &newt_core::StepLedger::snapshot(self.stores.step_ledger),
                    host.default_check().as_deref(),
                    None,
                    false,
                    false,
                )
                .1
                {
                    plan.push('\n');
                    plan.push_str(&guidance);
                }
            }
        }
        // #2938: the operator's file is the whole system message;
        // nothing the session assembled rides along.
        let turn_system = crate::system_prompt_edit::turn_system_text(
            self.context
                .last_override
                .as_ref()
                .ok()
                .and_then(Option::as_ref)
                .map(|o| o.text.as_str()),
            || turn_system,
        );
        let messages = messages_with_plan(
            self.memory.manager.build_messages(&turn_system, task),
            plan.as_deref(),
        );

        Ok(PreparedPrompt {
            turn_disposition,
            plan_before,
            turn_rewrites_history,
            features: turn_features,
            recalled_caveats,
            turn_caveats,
            turn_exposure,
            turn_components,
            semantic_cfg,
            semantic_embedder,
            messages,
        })
    }

    fn semantic_context(
        &mut self,
        task: &str,
        semantic_on: bool,
        turn_caveats: &newt_core::Caveats,
        turn_system: &mut String,
    ) -> (
        newt_core::SemanticConfig,
        Option<Arc<dyn newt_core::Embedder>>,
    ) {
        // Step 26.5.4 (#582): semantic RAG — index the repo's code once
        // (lazily, on the first active turn), then inject a
        // <code_evidence> block at the turn head (also ephemeral, never
        // persisted). An absent embedding model degrades to a no-op.
        // Step 26.5: build the embedder once when semantic is on — it
        // serves the turn-head indexing/injection (26.5.4) AND the
        // code_search tool's ChatCtx searcher (26.5.5), so it must
        // outlive the ChatCtx below.
        let mut semantic_cfg = self
            .env
            .cfg
            .context
            .as_ref()
            .map(|c| c.semantic.clone())
            .unwrap_or_default();
        // #1279: with no explicit embedding_model_path, adopt the
        // pulled default model (`newt models pull-embed`) if present,
        // so on-host semantic retrieval works with zero config. The
        // fs presence check lives here; the precedence is pure.
        semantic_cfg.embedding_model_path = effective_embedding_model_path(
            semantic_cfg.embedding_model_path.take(),
            newt_inference::palette::embed_model_dir_if_present(),
        );
        // #720: the embedder is a `Box<dyn Embedder>` so it can be
        // EITHER the HTTP `EmbeddingsClient` OR the in-process candle
        // embedder (when `embeddings_api = "embedded"`) — the latter
        // computes embeddings locally so retrieval never touches the
        // DGX chat model's VRAM. The selection is a pure helper.
        let semantic_embedder: Option<std::sync::Arc<dyn newt_core::Embedder>> = if semantic_on {
            if semantic_embedder_unavailable_reason(&semantic_cfg).is_some() {
                None
            } else {
                Some(std::sync::Arc::from(build_semantic_embedder(
                    &semantic_cfg,
                    &self.backend.inf_url,
                    self.backend.inf_kind,
                    self.backend.inf_key.as_deref(),
                )))
            }
        } else {
            None
        };
        // Iteration #4: surface a finished background embed once.
        if let Some(n) = poll_semantic_indexing(&self.env.rt, &mut self.indexes.semantic_warmup) {
            if n == 0 {
                print_harness_notice(&semantic_zero_index_hint(&semantic_cfg), self.ui.color);
            } else {
                print_newt(
                    &format!("semantic: indexed {n} code chunks (background)"),
                    self.ui.color,
                    self.ui.verbose,
                );
            }
        }
        if let Some(embedder) = semantic_embedder.as_ref() {
            if !self.indexes.semantic_indexed {
                // Attempt indexing ONCE per session (reset on /new),
                // whether or not it yields chunks — so a missing
                // embedding model doesn't re-walk + re-embed every turn.
                self.indexes.semantic_indexed = true;
                // Use the harness-owned source registry rather than a
                // second rs/py list: prompt steering, exact inventory,
                // semantic retrieval, and structural navigation now
                // agree on what "code" means. Gather caps still bound
                // the embedding work. #1387 keeps the manifest so
                // completeness / index_id are honest.
                let source_extensions =
                    resolved_source_extensions(self.env.workspace, &self.env.cfg);
                let (files, manifest) = newt_core::gather_with_manifest(
                    self.env.workspace,
                    &source_extensions,
                    newt_core::GatherCaps::default(),
                );
                let (git_head, dirty) =
                    lightweight_git_meta(self.env.workspace, &turn_caveats.fs_read);
                self.indexes.index_status.generation =
                    self.indexes.index_status.generation.saturating_add(1);
                self.indexes.index_status.manifest = Some(manifest);
                self.indexes.index_status.git_head = git_head;
                self.indexes.index_status.dirty = dirty;
                if !files.is_empty() {
                    print_newt(
                        &format!(
                            "embedding {} files for semantic retrieval in the \
                         background — retrieval rides the lexical floor \
                         until it finishes",
                            files.len()
                        ),
                        self.ui.color,
                        self.ui.verbose,
                    );
                    self.indexes.semantic_warmup = Some(spawn_semantic_indexing(
                        &self.env.rt,
                        files,
                        std::sync::Arc::clone(embedder),
                        std::sync::Arc::clone(&self.indexes.semantic_index),
                        semantic_cfg.on_embed_failure,
                    ));
                }
            }
            if let Some(result) = tokio::task::block_in_place(|| {
                self.env.rt.block_on(newt_core::retrieve_ranked(
                    task,
                    embedder.as_ref(),
                    self.indexes.semantic_index.as_ref(),
                    semantic_cfg.top_k,
                    Some(&self.indexes.retrieval_steer),
                    Some(&self.indexes.index_status),
                ))
            }) {
                if let Some(block) = newt_core::render_code_evidence(&result) {
                    self.indexes.nav_session.turn_counter =
                        self.indexes.nav_session.turn_counter.saturating_add(1);
                    let pins: Vec<_> = self
                        .indexes
                        .retrieval_steer
                        .pinned
                        .iter()
                        .map(|h| h.loc_key())
                        .collect();
                    let ctx_hash = newt_core::hash_context(block.as_bytes());
                    self.indexes.nav_session.ledger.record_semantic(
                        self.indexes.nav_session.turn_counter,
                        task,
                        &result,
                        &pins,
                        &self.indexes.retrieval_steer.excluded_paths,
                        &ctx_hash,
                    );
                    self.indexes.nav_session.last_semantic = Some(result);
                    self.context.report_sink.annotate(
                        "code evidence",
                        "newt_core::render_code_evidence",
                        &block,
                    );
                    *turn_system = format!("{block}\n\n{turn_system}");
                }
            }
        }

        (semantic_cfg, semantic_embedder)
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 22:54 EST | Date: 2026-12-27
