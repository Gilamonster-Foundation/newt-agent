//! Inspect or edit the active psyche.
use super::*;

impl Session<'_> {
    pub(super) fn psyche(&mut self, panel_tokens: &[&str]) -> CommandResult {
        // TWO routes open this panel, and the receipt records which
        // one the operator typed — so the route is captured here,
        // where the distinction still exists, rather than guessed
        // inside the panel.
        let psyche_route = match panel_tokens {
            ["psyche", "edit"] => Some("/psyche edit"),
            ["psyche"]
                if cfg!(feature = "rich-tui")
                    && std::io::IsTerminal::is_terminal(&std::io::stdout()) =>
            {
                Some("/psyche")
            }
            _ => None,
        };
        let wants_psyche_panel = psyche_route.is_some();
        if wants_psyche_panel {
            // The harness config panel (#14): a transient overlay for
            // the psyche operator dials. It applies dials through the
            // same globals the slash commands do (picked up next turn,
            // no re-resolve); persona select + save come back for us to
            // act on, since the session owns that state. Rich-tui only —
            // the lean build has no ratatui surface, so it points at the
            // text /psyche + per-dial commands instead.
            #[cfg(feature = "rich-tui")]
            {
                use config_panel::{PanelOutcome, PersonaAction, PersonaChoice};
                // review-3 §3: hand the panel each persona's declarations
                // so it can PROJECT the selected persona's effective
                // posture, plus the config/family initiative base.
                let personas = PersonaChoice::for_panel(
                    self.context
                        .persona_store
                        .list()
                        .map(|v| {
                            v.into_iter()
                                .filter_map(|s| self.context.persona_store.load(&s.name).ok())
                                .collect()
                        })
                        .unwrap_or_default(),
                    self.context.active_persona.as_ref(),
                );
                // review-3 §3: the projection fallback for a persona that
                // declares no backend is the operator BASELINE — what
                // apply_persona_backend reverts to — NOT the outgoing
                // persona's current backend.
                let backend = self.preferences.base_provider.clone();
                let current_persona = self.context.active_persona.as_ref().map(|p| p.name.clone());
                let base_initiative = newt_core::initiative::base_initiative();
                let initiative_from_family =
                    newt_core::initiative::model_default_initiative().is_some();
                // review-3 §1: the ONLY filesystem I/O, injected so a failed
                // write keeps the panel open and mutates nothing. Report the
                // store's NORMALIZED (on-disk) name so the confirmation
                // matches the written file.
                let persist = |name: &str, content: &str, overwrite: bool| match self
                    .context
                    .persona_store
                    .save(name, content, overwrite)
                {
                    Ok(path) => config_panel::SaveResult::Saved {
                        name: path
                            .file_stem()
                            .map(|s| s.to_string_lossy().into_owned())
                            .unwrap_or_else(|| name.to_string()),
                    },
                    Err(PersonaSaveError::Exists) => config_panel::SaveResult::Exists {
                        name: name.to_string(),
                    },
                    Err(PersonaSaveError::InvalidName(m)) => {
                        config_panel::SaveResult::InvalidName(m)
                    }
                    Err(PersonaSaveError::Io(e)) => config_panel::SaveResult::Failed(e),
                };
                // #1666: the model spinner's option list — fetched
                // HERE (the panel stays network-free) via the same
                // seam /models uses, tagged with cached conformance
                // symbols. An unreachable backend → None → the row
                // renders but won't dial.
                let panel_choice = resolve_backend_choice(&self.env.cfg).ok();
                let served_models = commands::model::served_choices(&self.env.cfg);
                // Rows on the real terminal under a cockpit, `None`
                // elsewhere — like every other panel (#2489).
                let panel_window = if std::io::IsTerminal::is_terminal(&std::io::stdout()) {
                    self.ui
                        .surface
                        .open_panel(PanelMode::Inline(config_panel::PANEL_HEIGHT))
                } else {
                    None
                };
                let outcome = run_psyche_panel(
                    config_panel::PanelSeed {
                        via: psyche_route.unwrap_or("/psyche"),
                        personas,
                        current_persona,
                        backend,
                        base_initiative,
                        initiative_from_family,
                        personality: self.history.tabs.active().sidecar.personality,
                        models: served_models,
                        current_model: panel_choice
                            .as_ref()
                            .map(|pc| pc.display_model().to_string())
                            .unwrap_or_default(),
                    },
                    persist,
                    panel_window,
                    self.ui.color,
                    self.ui.verbose,
                );
                // Commit (review-3 §1/§2): the file (if any) was persisted
                // inside the panel; dials were applied inside run() on an
                // explicit apply. Here we report the save, apply the persona
                // action, reroute the backend, route the model pick through
                // the /model path, then report the committed posture from
                // FRESH runtime state (never the working copy).
                let (persona_action, saved_name, chosen_model, personality_edits, applied) =
                    match outcome {
                        PanelOutcome::Cancelled => (None, None, None, vec![], false),
                        PanelOutcome::Saved { name } => (None, Some(name), None, vec![], false),
                        PanelOutcome::Applied {
                            persona,
                            model,
                            personality,
                        } => (Some(persona), None, model, personality, true),
                        PanelOutcome::SavedAndApplied {
                            name,
                            persona,
                            model,
                            personality,
                        } => (Some(persona), Some(name), model, personality, true),
                    };
                if let Some(name) = &saved_name {
                    print_newt(
                        &format!("saved persona '{name}'"),
                        self.ui.color,
                        self.ui.verbose,
                    );
                }
                // #1665: a cancelled / no-op visit prints nothing —
                // bare /psyche opens the panel, so browse-and-leave
                // must be as quiet as never having opened it. (A
                // lone :w still reports its save above.)
                if applied {
                    if let Some(action) = persona_action {
                        let persona_command = match action {
                            PersonaAction::Keep => None,
                            PersonaAction::Clear => Some("persona clear".to_string()),
                            PersonaAction::Switch(name) => {
                                Some(format!("persona set {name} --keep-context"))
                            }
                        };
                        if let Some(cmd) = persona_command {
                            // #1668 review-2 finding 3: the panel
                            // has ALREADY marked its dirty dials
                            // (PanelState::apply) for the
                            // conversation the operator was in
                            // when they pressed Enter. `persona
                            // clear` rotates the conversation id,
                            // so draining at the loop top would
                            // write those dials onto the WRONG
                            // (incoming) row. Settle them against
                            // the outgoing conversation first —
                            // the action belongs to where it was
                            // taken.
                            if let Err(warning) = persist_preference_actions(
                                self.history.conversation_store.as_ref(),
                                &self.history.active_conversation_id,
                                &mut self.preferences.pending_preference_actions,
                                &mut self.preferences.base_provider,
                                &mut self.preferences.base_model,
                            ) {
                                print_newt(
                                    &format!("warning: {warning}"),
                                    self.ui.color,
                                    self.ui.verbose,
                                );
                            }
                            let conversation_id_before =
                                self.history.active_conversation_id.clone();
                            let mut reset_ctx = ConversationResetContext {
                                cfg: &self.env.cfg,
                                memory: &mut self.memory.manager,
                                system: &mut self.context.system,
                                conversation_id: &mut self.history.active_conversation_id,
                                mode_states: &self.preferences.conversation_mode_states,
                                sink: Some(&*self.context.report_sink),
                            };
                            let msg = match handle_persona_command(
                                &cmd,
                                self.env.workspace,
                                &self.context.persona_store,
                                &mut self.context.active_persona,
                                &mut reset_ctx,
                            ) {
                                Ok(msg) => msg,
                                Err(e) => {
                                    print_newt(
                                        &format!("error: {e}"),
                                        self.ui.color,
                                        self.ui.verbose,
                                    );
                                    self.ui.surface.save_history();
                                    println!();
                                    return Ok(Some(Step::Prompt)); // no style apply/receipt for a failed selection
                                }
                            };
                            if self.history.active_conversation_id != conversation_id_before {
                                self.history.interrupted_objective = None;
                            }
                            print_newt(&msg, self.ui.color, self.ui.verbose);
                            let _ = apply_persona_backend(
                                self.context.active_persona.as_ref(),
                                &self.preferences.base_provider,
                                &self.preferences.base_model,
                                &self.env.cfg,
                                &mut self.backend.choice,
                                &mut self.backend.inf_url,
                                &mut self.backend.inf_model,
                                &mut self.backend.inf_kind,
                                &mut self.backend.inf_key,
                                &mut self.backend.inf_context_window,
                                self.ui.color,
                                self.ui.verbose,
                            );
                        }
                    }
                    // A persona clear starts a new conversation. Reset
                    // the tab before applying only the explicitly edited
                    // axes; do not resurrect its old untouched overrides.
                    self.history
                        .tabs
                        .active_mut()
                        .hold_conversation(&self.history.active_conversation_id);
                    if !personality_edits.is_empty() {
                        let current = &mut self.history.tabs.active_mut().sidecar.personality;
                        let mut next = *current;
                        for (kind, level) in personality_edits {
                            next.set(kind, level);
                        }
                        let message = crate::settings_form::apply_personality(
                            current,
                            next,
                            psyche_route.unwrap_or("/psyche"),
                        );
                        print_newt(&message, self.ui.color, self.ui.verbose);
                    }
                    // #1666: the model pick goes through the /model
                    // path — same #1122 served-validation gate, same
                    // #545 persistence rules, same Ollama warmup.
                    // AFTER the persona reroute deliberately: a visit
                    // that switched persona (new backend) AND picked
                    // a model validates the pick against the NEW
                    // backend — served → applies; not served → the
                    // gate refuses with its usual message.
                    if let Some(model) = &chosen_model {
                        commands::model::apply_model_choice(model, self.ui.color, self.ui.verbose);
                        // The panel path `continue`s BEFORE the loop's
                        // post-command refresh, so do here what the
                        // /model slash path gets there: repoint the
                        // session at the (possibly) new model. The
                        // URL cannot change on a model pick, so the
                        // DGX re-probe is deliberately skipped.
                        //
                        // #1668: the operator baseline is NOT
                        // re-derived from env here. `apply_model_choice`
                        // already marked the model axis past its
                        // validation gate, and the loop's single drain
                        // owns the baseline — re-reading env would
                        // rebuild the (provider, model) pair from two
                        // independently-mutated sources and could pair
                        // the operator's provider with a persona
                        // backend's model.
                        reresolve(&mut self.env.cfg, self.ui.color, self.ui.verbose);
                        let _ = refresh_backend(
                            &self.env.cfg,
                            &mut self.backend.choice,
                            &mut self.backend.inf_url,
                            &mut self.backend.inf_model,
                            &mut self.backend.inf_kind,
                            &mut self.backend.inf_key,
                            &mut self.backend.inf_context_window,
                            self.ui.color,
                            self.ui.verbose,
                        );
                        repick_active_profile(
                            &self.env.cfg,
                            &self.backend.choice,
                            &mut self.backend.active_profile,
                            self.ui.color,
                            self.ui.verbose,
                        );
                    }
                    // Recompute + report from FRESH runtime state (§2).
                    // #1139: one resolved snapshot is the single source
                    // for this apply line — the same render `/psyche` and
                    // `solve` read, not a re-derivation of each dial here.
                    let snap = newt_core::RuntimeSettingsSnapshot::resolve(
                        &self.env.cfg,
                        self.context
                            .active_persona
                            .as_ref()
                            .map(|p| p.name.as_str()),
                        self.context
                            .active_persona
                            .as_ref()
                            .and_then(|p| p.profile.backend.as_deref()),
                    );
                    let configured_rounds = self
                        .env
                        .cfg
                        .find_model_tuning(&self.backend.inf_model)
                        .and_then(|t| t.max_tool_rounds)
                        .unwrap_or_else(|| max_tool_rounds(&self.env.cfg));
                    let summary = psyche_apply_summary(
                        &snap.summary(),
                        configured_rounds,
                        newt_core::tenacity::cli_tenacity(),
                        newt_core::tenacity::session_tool_rounds(),
                    );
                    print_newt(&summary, self.ui.color, self.ui.verbose);
                }
            }
            #[cfg(not(feature = "rich-tui"))]
            print_newt(
                "the psyche panel needs the rich TUI build with an interactive \
         terminal — use /psyche status for the text view, or /psyche \
         cognition / tenacity / initiative <level> to change the dials.",
                self.ui.color,
                self.ui.verbose,
            );
            self.ui.surface.save_history();
            println!();
            return Ok(Some(Step::Prompt));
        }

        Ok(None)
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:06 EST | Date: 2026-12-27
