//! Open the model picker and backend settings, including redirects.
use super::*;

impl Session<'_> {
    pub(super) fn model_panels(
        &mut self,
        panel_tokens: &[&str],
        walked_to_backends: bool,
    ) -> CommandResult {
        // #1667: bare `/backend` (and `/backends`, its alias) IS the
        // backend panel on a rich interactive terminal — one surface
        // to choose, edit, add, and remove backends. With arguments,
        // piped, or on the lean build, both commands fall through to
        // dispatch_slash unchanged: the text list, the named switch,
        // and the kind toggle keep working exactly as before.
        // Bare `/model` and `/models` on a rich TTY open the PICKER —
        // arrow to a model, Enter to switch, Esc to leave. The
        // list was already printed; what was missing was any way
        // to act on it, so the answer to "which model?" was a
        // second command and an exact spelling.
        //
        // With arguments, piped, or on the lean build this falls
        // through to `dispatch_slash` unchanged: `/model <name>`
        // switches, `/models capabilities` prints the matrix, and
        // the plain list still serves the headless tier that
        // `plain_scroller_tui.md` protects.

        if models_panel::requested(panel_tokens)
            && std::io::IsTerminal::is_terminal(&std::io::stdout())
        {
            let cfg_now = self.env.cfg.clone();
            if let Ok(panel_choice) = crate::resolve_backend_choice(&cfg_now) {
                let measured = cfg_now
                    .footprint_backend(&panel_choice.url)
                    .and_then(|backend| {
                        let Some(command) = backend.and_then(|b| b.footprint.as_deref()) else {
                            return Ok(None);
                        };
                        let recalled = self
                            .permissions
                            .permission_state
                            .recalled_caveats(
                                self.permissions.cap.caveats(),
                                self.permissions.cap.delegation().map(|d| d.caveats()),
                            )
                            .map_err(|e| format!("Provider grants unavailable: {e}"))?;
                        let grants = Self::session_limits(
                            self.preferences.active_operating_mode,
                            self.context.active_persona.as_ref(),
                            &cfg_now,
                            &recalled,
                            newt_policy::posture::active_posture().as_ref(),
                            self.preferences.conversation_mode_states.plan.is_active(),
                        );
                        Ok(Some((command, grants)))
                    })
                    .unwrap_or_else(|reason| {
                        print_newt(
                            &format!("{reason} — using rough sizes"),
                            self.ui.color,
                            self.ui.verbose,
                        );
                        None
                    });
                let provider = measured.as_ref().map(|(command, grants)| {
                    (*command, std::path::Path::new(self.env.workspace), grants)
                });
                let panel_window = self
                    .ui
                    .surface
                    .open_panel(PanelMode::Inline(models_panel::panel_height()));
                match models_panel::choose(&panel_choice, panel_window, provider) {
                    Err(e) => {
                        print_newt(
                            &format!("models panel error: {e}"),
                            self.ui.color,
                            self.ui.verbose,
                        );
                    }
                    Ok(None) => {}
                    Ok(Some(pick)) => {
                        crate::commands::model::apply_scoped_model(
                            &pick.name,
                            pick.scope,
                            Some(&panel_choice),
                            self.ui.color,
                            self.ui.verbose,
                        );
                        // This panel returns before the normal
                        // post-slash refresh. Repoint the live
                        // session as well as the saved choice.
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
                }
            }
            self.ui.surface.save_history();
            println!();
            return Ok(Some(Step::Prompt));
        }

        if (walked_to_backends || matches!(panel_tokens, ["backend"] | ["backends"]))
            && std::io::IsTerminal::is_terminal(&std::io::stdout())
        {
            use backend_panel::BackendSelection;
            // Rows on the real terminal when a cockpit is mounted;
            // `None` on every other surface, which keeps the
            // panel's own stdout path. Held for the panel's whole
            // life — dropping it is what releases the rows and
            // repaints the chat block.
            let panel_window = self
                .ui
                .surface
                .open_panel(PanelMode::Inline(backend_panel::PANEL_HEIGHT));
            let close = match backend_chooser::choose(&self.env.cfg, panel_window) {
                Ok(close) => close,
                // A mid-panel terminal failure still hands back the
                // file operations that already committed, so they
                // are reported and cfg is re-resolved (review §5/§12).
                Err(e) => {
                    print_newt(
                        &format!("backend panel error: {}", e.error),
                        self.ui.color,
                        self.ui.verbose,
                    );
                    e.close
                }
            };
            // Commit: report the file operations that already
            // happened in-loop, apply the chooser pick through the
            // SAME path the slash forms use, then replicate the
            // loop's post-command refresh below. A cancelled no-op
            // visit prints nothing — browse-and-leave is as quiet
            // as never opening the panel (#1665 discipline).
            for note in &close.changes {
                print_newt(note, self.ui.color, self.ui.verbose);
            }
            let mut files_changed = !close.changes.is_empty();
            let mut applied = false;
            if let Some(sel) = &close.apply {
                match sel {
                    BackendSelection::Named(name) => {
                        // EXACTLY `/backends <name>`: NEWT_PROVIDER,
                        // stale NEWT_DGX_MODEL cleared, #545 persist
                        // unless ephemeral — one shared path.
                        applied = commands::model::apply_backend_choice(
                            name,
                            self.ui.color,
                            self.ui.verbose,
                        );
                        // The remove-active / remove-default
                        // transaction: the new selection is applied
                        // FIRST (env + settings), then the old
                        // drop-in is deleted — and because `name` is
                        // the backend that just became the session's,
                        // it is also the repoint target for
                        // config.toml's `default_backend`, so the
                        // durable pointer can never be left dangling
                        // (review §2/§7/§11). A failed delete after a
                        // successful switch leaves a valid (just
                        // untidy) state, reported visibly.
                        if applied {
                            if let Some(old) = &close.remove_after_apply {
                                match newt_core::Config::user_config_path()
                                    .ok_or_else(|| anyhow::anyhow!("no user config directory"))
                                    .and_then(|p| {
                                        setup::remove_panel_backend(&p, old, Some(name.as_str()))
                                    }) {
                                    Ok(notes) => {
                                        files_changed = true;
                                        print_newt(
                                            &format!("removed backend '{old}'"),
                                            self.ui.color,
                                            self.ui.verbose,
                                        );
                                        for note in notes {
                                            print_newt(&note, self.ui.color, self.ui.verbose);
                                        }
                                    }
                                    Err(e) => print_newt(
                                        &format!("could not remove backend '{old}': {e:#}"),
                                        self.ui.color,
                                        self.ui.verbose,
                                    ),
                                }
                            }
                        }
                    }
                    BackendSelection::Kind(kind) => {
                        // EXACTLY `/backend <kind>`: session-only
                        // NEWT_BACKEND toggle — same shared path.
                        commands::model::apply_backend_kind(
                            kind,
                            "",
                            self.ui.color,
                            self.ui.verbose,
                        );
                        applied = true;
                    }
                }
            }
            if applied || files_changed {
                // The panel path `continue`s BEFORE the loop's
                // post-command refresh, so do here what the slash
                // path gets there: re-resolve cfg and repoint the
                // session. A backend switch CAN change the URL, so
                // mirror the real post-dispatch DGX handling too —
                // re-probe telemetry only when the URL changed
                // (verbose-only; dropping the old receiver stops
                // the previous background sampler, #412/#414).
                reresolve(&mut self.env.cfg, self.ui.color, self.ui.verbose);
                let url_changed = refresh_backend(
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
                if url_changed {
                    self.backend.dgx_rx = if self.ui.verbose {
                        dgx_probe::DgxTelemetry::try_connect(&self.backend.inf_url)
                            .map(|d| d.into_sampler(2))
                    } else {
                        None
                    };
                }
            }
            // Successful panel picks run through the same helpers as
            // slash commands and mark their exact preference axes.
            // The next loop iteration drains those actions into the
            // conversation pin and operator baseline. Merely browsing
            // or cancelling the panel marks nothing.
            self.ui.surface.save_history();
            println!();
            return Ok(Some(Step::Prompt));
        }

        Ok(None)
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:06 EST | Date: 2026-12-27
