//! Persona and loadout commands.
use super::*;

impl Session<'_> {
    pub(super) fn persona(&mut self, command: Command<'_>) -> CommandResult {
        let task = command.task;
        if command.body == "persona" || command.body.starts_with("persona ") {
            // `handle_persona_command` rotates `active_conversation_id`
            // itself for the cases that start a new conversation
            // (clear / set without --keep-context), so the per-session
            // plan path follows (issue #220).
            let persona_name_before = self.context.active_persona.as_ref().map(|p| p.name.clone());
            let conversation_id_before = self.history.active_conversation_id.clone();
            let mut reset_ctx = ConversationResetContext {
                cfg: &self.env.cfg,
                memory: &mut self.memory.manager,
                system: &mut self.context.system,
                conversation_id: &mut self.history.active_conversation_id,
                mode_states: &self.preferences.conversation_mode_states,
                sink: Some(&*self.context.report_sink),
            };
            match handle_persona_command(
                task,
                self.env.workspace,
                &self.context.persona_store,
                &mut self.context.active_persona,
                &mut reset_ctx,
            ) {
                Ok(msg) => print_newt(&msg, self.ui.color, self.ui.verbose),
                Err(e) => print_newt(&format!("error: {e}"), self.ui.color, self.ui.verbose),
            }
            if self.history.active_conversation_id != conversation_id_before {
                self.history.active_prompt_context = None;
                self.history.pending_clarification = None;
                self.history.interrupted_objective = None;
                self.stores.ephemeral_artifact_store = session_artifact_store(
                    self.history.ephemeral_session,
                    &self.history.active_conversation_id,
                )?;
                // #1668 review-2 finding 1: `/persona clear` and
                // `/persona set <name>` (without --keep-context)
                // ROTATE the conversation id, which makes them
                // conversation switches every bit as much as
                // `/new` — and therefore subject to the same rule:
                // reset the projected preference cells to the
                // invocation baseline, and drop actions marked for
                // the OUTGOING conversation so they cannot land on
                // the incoming row. Without this the outgoing
                // conversation's pinned dials stayed installed and
                // silently outranked the incoming persona's own
                // declared cognition/initiative (the CLI layer sits
                // above the persona layer in `effective_*`).
                //
                // The freshly-minted conversation has no stored
                // pin, so this is the reset half only — the same
                // call the `/new` family makes above, deliberately
                // reusing that seam rather than open-coding a
                // second reset that could drift from it.
                let url_changed = restore_preference_pin(ConversationPreferenceSwitch {
                    store: self.history.conversation_store.as_ref(),
                    conversation_id: &self.history.active_conversation_id,
                    baseline: &self.preferences.preference_baseline,
                    persona: self.context.active_persona.as_ref(),
                    pending: &mut self.preferences.pending_preference_actions,
                    base_provider: &mut self.preferences.base_provider,
                    base_model: &mut self.preferences.base_model,
                    cfg: &self.env.cfg,
                    choice: &mut self.backend.choice,
                    inf_url: &mut self.backend.inf_url,
                    inf_model: &mut self.backend.inf_model,
                    inf_kind: &mut self.backend.inf_kind,
                    inf_key: &mut self.backend.inf_key,
                    inf_context_window: &mut self.backend.inf_context_window,
                    color: self.ui.color,
                    verbose: self.ui.verbose,
                });
                self.history.tabs.active_mut().pin_degraded = url_changed.degraded.clone();
                let url_changed = url_changed.url_changed;
                if url_changed && self.ui.verbose {
                    self.backend.dgx_rx =
                        dgx_probe::DgxTelemetry::try_connect(&self.backend.inf_url)
                            .map(|d| d.into_sampler(2));
                }
            }
            // FR-4 (#1041): only warn when this command actually
            // activated a (possibly new) persona — not on every
            // `/persona show`/`list` re-check of an unchanged one.
            if self.context.active_persona.as_ref().map(|p| &p.name) != persona_name_before.as_ref()
            {
                warn_on_missing_bound_skills(
                    self.context.active_persona.as_ref(),
                    &self.env.cfg,
                    self.ui.color,
                    self.ui.verbose,
                );
                // Persona backend auto-route: repoint the session's
                // wire target to the new persona's `backend:` (if any),
                // exactly as `/backends <name>` would; a persona with no
                // backend (or a cleared one) reverts to the baseline.
                let url_changed = apply_persona_backend(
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
                if url_changed && self.ui.verbose {
                    self.backend.dgx_rx =
                        dgx_probe::DgxTelemetry::try_connect(&self.backend.inf_url)
                            .map(|d| d.into_sampler(2));
                }
            }
            self.ui.surface.save_history();
            println!();
            return Ok(Some(Step::Prompt));
        }
        if command.body == "loadout" || command.body.starts_with("loadout ") {
            // The audit companion to `/config`: show the active loadout's
            // declared axes vs what actually resolved this session. Needs
            // live session state (resolved model/endpoint, active profile,
            // persona), so it lives here rather than in `dispatch_slash`.
            let arg = command.body.strip_prefix("loadout").unwrap_or("").trim();
            if arg.is_empty() || arg == "show" {
                let loadout_name = std::env::var("NEWT_LOADOUT").ok().filter(|s| !s.is_empty());
                let loadout = loadout_name
                    .as_deref()
                    .and_then(|n| self.env.cfg.loadouts.get(n));
                // Recompute the profile pick (pure) for its provenance.
                let profile_env = std::env::var("NEWT_PROFILE").ok();
                let bundle_env = std::env::var("NEWT_BUNDLE").ok();
                let pick = self
                    .env
                    .cfg
                    .pick_active_profile(
                        profile_env.as_deref(),
                        bundle_env.as_deref(),
                        self.backend
                            .choice
                            .capabilities
                            .family_for_route(
                                &self.backend.choice.route_destination(),
                                self.backend.choice.principal(),
                            )
                            .map(str::to_string)
                            .as_deref(),
                    )
                    .ok()
                    .flatten();
                let view = LoadoutView {
                    name: loadout_name.as_deref(),
                    loadout,
                    inf_url: &self.backend.inf_url,
                    inf_model: &self.backend.inf_model,
                    profile_pick: pick.as_ref(),
                    persona: self
                        .context
                        .active_persona
                        .as_ref()
                        .map(|p| p.name.as_str()),
                };
                print_newt(&view.render(), self.ui.color, self.ui.verbose);
            } else {
                print_newt(
                    &format!("unknown /loadout subcommand '{arg}' — try /loadout show"),
                    self.ui.color,
                    self.ui.verbose,
                );
            }
            self.ui.surface.save_history();
            println!();
            return Ok(Some(Step::Prompt));
        }

        Ok(None)
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:06 EST | Date: 2026-12-27
