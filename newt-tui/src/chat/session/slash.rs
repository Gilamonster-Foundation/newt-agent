//! Route an operator command exactly once, preserving aliases and the original spelling.
use super::*;

impl Session<'_> {
    pub(super) fn slash_command(
        &mut self,
        task: &str,
        pane_intent: newt_core::operating_mode::PaneIntent,
        operator: bool,
        herd_owner: Option<newt_core::agentic::flock::Owner>,
        herd_enabled: bool,
    ) -> anyhow::Result<Step> {
        // Per-command help, intercepted before ANY command runs so
        // every command answers `--help`/`-h`/`help` (and `/help
        // <cmd>`) uniformly — even the ones handled inline below.
        // A bare `/help` falls through to the full command list.
        let typed = slash_parts(task);
        if let Some(message) = crate::approve::unavailable(typed.0, self.ui.in_herdr) {
            print_newt(&message, self.ui.color, self.ui.verbose);
            return Ok(Step::Prompt);
        }
        if let Some(topic) = help_request(task) {
            print_command_help(
                &topic,
                self.ui.color,
                self.ui.verbose,
                markdown_enabled(&self.env.cfg, self.ui.color),
            );
            println!();
            return Ok(Step::Prompt);
        }
        if crate::workspace_settings::requested(task) {
            self.manage_workspaces();
            self.ui.surface.save_history();
            println!();
            return Ok(Step::Prompt);
        }
        // #2009 PR3: `/status <topic>` is the canonical name for
        // eight reads that used to be eight top-level verbs.
        // Rewriting the line HERE — before any arm sees it, and
        // after the `--help` intercept above so `/status models
        // --help` still reaches the help for `/models` — means the
        // topic and the retired verb run the same code, because
        // they ARE the same line by the time anything matches on
        // it. A second renderer per topic is the sprawl this cut
        // exists to remove.
        if let Some(pointer) = crate::status_topics::retired_typed_read(task) {
            print_newt(&pointer, self.ui.color, self.ui.verbose);
            println!();
            return Ok(Step::Prompt);
        }
        // #3571: `/settings permissions allow` and `… decisions
        // reopen` are line doors onto the `/allow` and `/undo-lock`
        // arms below, rewritten here for the same reason.
        let routed = crate::status_topics::settings_door(task)
            .map(crate::status_topics::Route::Topic)
            .unwrap_or_else(|| crate::status_topics::route(task));
        let task = match routed {
            crate::status_topics::Route::Topic(rewritten) => std::borrow::Cow::Owned(rewritten),
            crate::status_topics::Route::Unknown(topic) => {
                print_newt(
                    &crate::status_topics::unknown_topic_message(&topic),
                    self.ui.color,
                    self.ui.verbose,
                );
                println!();
                return Ok(Step::Prompt);
            }
            crate::status_topics::Route::Passthrough => std::borrow::Cow::Borrowed(task),
        };
        let task = task.as_ref();
        let command = Command {
            task,
            body: task.trim_start_matches('/'),
        };

        if let Some(step) = self.general(command, operator)? {
            return Ok(step);
        }
        if let Some(step) = self.diagnostics(command)? {
            return Ok(step);
        }
        if let Some(step) = self.grants(command, typed)? {
            return Ok(step);
        }
        if let Some(step) = self.operations(command)? {
            return Ok(step);
        }
        if let Some(step) = self.navigation(command)? {
            return Ok(step);
        }
        if let Some(step) = self.search(command)? {
            return Ok(step);
        }
        if let Some(step) =
            self.context(command, pane_intent, operator, herd_owner, herd_enabled)?
        {
            return Ok(step);
        }
        if let Some(step) = self.conversation(command)? {
            return Ok(step);
        }
        if let Some(step) = self.resume(command)? {
            return Ok(step);
        }
        if let Some(step) = self.plan(command)? {
            return Ok(step);
        }
        if let Some(step) = self.roadmap(command)? {
            return Ok(step);
        }
        if let Some(step) = self.persona(command)? {
            return Ok(step);
        }
        if let Some(step) = self.settings(command)? {
            return Ok(step);
        }
        self.dispatch_command(task)
    }
    fn dispatch_command(&mut self, task: &str) -> anyhow::Result<Step> {
        // A form's questions go through the SAME seam the
        // permission gate uses, so the cockpit dims the mounted
        // chevron, reserves the modal's rows, and stops repainting
        // its clock while the operator answers. Asking on this
        // thread's terminal instead is what left two live prompts
        // painted over each other.
        // #2009 PR4b: `/settings mode <style>` writes the session
        // mode through core, where this loop cannot see the write
        // happen. Choosing a style explicitly must also supersede
        // any stale model-selected one — the consequence the
        // `/mode` arm performs inline — and those states are
        // conversation-scoped and owned HERE.
        //
        // So the value has one writer and its consequence has one
        // named boundary, joined by observing the value rather than
        // by a second setter reaching into this loop's state. This
        // is the same explicit-boundary discipline `/new`, persona
        // rotation and restore already use; it adds a boundary, it
        // does not replace them with an observer.
        let mode_before = newt_core::operating_mode::session_operating_mode();
        let cont = dispatch_slash_with_ask(
            task,
            self.env.workspace,
            self.ui.color,
            self.ui.verbose,
            markdown_enabled(&self.env.cfg, self.ui.color),
            Some(self.ui.ask_surface),
        )?;
        let mode_after = newt_core::operating_mode::session_operating_mode();
        if mode_after != mode_before {
            let mode_after = if mode_after == OperatingMode::DevOps {
                match crate::devops::DevOps::select(
                    &mut self.tools.devops,
                    "",
                    self.ui.interactive,
                    &self.env.session_cwd,
                    &self.history.active_conversation_id,
                ) {
                    Ok(panes) => {
                        print_newt(&panes.status(), self.ui.color, self.ui.verbose);
                        mode_after
                    }
                    Err(e) => {
                        print_newt(&format!("DevOps: {e:#}"), self.ui.color, self.ui.verbose);
                        newt_core::operating_mode::set_session_operating_mode(mode_before);
                        mode_before
                    }
                }
            } else {
                mode_after
            };
            self.preferences.active_operating_mode = mode_after;
            self.preferences.conversation_mode_states.clear();
        }
        self.ui.surface.save_history();
        // Skip config reload and terminal reinit when exiting — unnecessary
        // work that can hang if the terminal is in a degraded state.
        if !cont {
            return Ok(Step::Exit(Exit::Clean));
        }
        // Re-read config after a slash command (config.toml may have changed).
        // This is the ONE intentional refresh — re-resolve `cfg` so the
        // session picks up edits, then derive everything from it.
        // Permissions can only NARROW within a session; a widening
        // request is clamped (restart to widen — see SessionCapability).
        reresolve(&mut self.env.cfg, self.ui.color, self.ui.verbose);
        #[cfg(all(unix, feature = "rich-tui"))]
        (self.ui.configure_frame)(&self.env.cfg);
        self.context.refresh_prompt_override(
            &self.env,
            &self.ui,
            &self.memory.manager,
            &self.history.active_conversation_id,
        );
        // Ephemeral is a session-wide decision (17.7): a config
        // refresh never re-grows a store handle mid-session.
        if !self.history.ephemeral_session {
            self.history.conversation_store =
                Some(conversation_store_for(self.env.workspace, &self.env.cfg)?);
        }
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
        // Re-probe DCGM ONLY when the backend URL actually changed
        // (and only in verbose mode, where the snapshot is shown).
        // `try_connect` is a blocking ~3s network call (issue #412);
        // a `/vi`/`/emacs` toggle never changes the URL. Dropping the
        // old receiver stops the previous background sampler (#414).
        if url_changed {
            self.backend.dgx_rx = if self.ui.verbose {
                dgx_probe::DgxTelemetry::try_connect(&self.backend.inf_url)
                    .map(|d| d.into_sampler(2))
            } else {
                None
            };
        }
        // Review P1#2 (the baseline a later `/persona clear` reverts
        // to) is now maintained by the #1668 drain at the head of the
        // loop, from the operator ACTIONS the commands marked — not by
        // re-reading env after a command whose NAME looks like a
        // backend command. That name test matched a bare `/backends`
        // LISTING too, so under an active persona it absorbed the
        // persona's route into the operator baseline (2026-08-13
        // review, findings 1 and 7); marking at the success sites
        // makes that unrepresentable.
        if self
            .permissions
            .cap
            .reapply(resolve_tui(&self.env.cfg), self.env.workspace)
        {
            print_newt(
                &format!(
                    "permissions can only narrow within a session — restart {agent} to widen",
                    agent = newt_core::build_info::agent_name()
                ),
                self.ui.color,
                self.ui.verbose,
            );
        }
        self.tools.mcp.fs_bindings = self.permissions.cap.fs_bindings.clone();
        // A `/vi` / `/emacs` switch set NEWT_EDIT_MODE; rebuild the
        // surface from fresh config so the next read uses the new
        // mode, then keep is_vi in sync for the next prompt.
        self.ui.surface.reload()?;
        self.ui.is_vi = resolve_edit_mode() == newt_core::EditMode::Vi;
        println!();

        Ok(Step::Prompt)
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:06 EST | Date: 2026-12-27
