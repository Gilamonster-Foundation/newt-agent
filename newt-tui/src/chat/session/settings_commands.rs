//! Resolve the settings panel and follow its selected destination.
use super::*;

impl Session<'_> {
    pub(super) fn settings(&mut self, command: Command<'_>) -> CommandResult {
        // #1665: bare `/psyche` IS the panel now (`psyche edit` stays
        // as a muscle-memory alias). The panel needs a rich-tui TTY;
        // otherwise bare `/psyche` falls through to dispatch_slash,
        // which renders the text status view — so piped, headless,
        // and lean sessions keep a working `/psyche` with zero noise.
        // Token-wise match (review v2 on #1665): `/psyche  edit`
        // with doubled spaces is still the alias, while
        // `/psyche edit extra` is NOT (it falls through to the
        // dispatch usage error rather than silently dropping the
        // extra argument).
        // (Shared by the psyche panel gate here and the backend
        // panel gate below, #1667.)
        let panel_tokens: Vec<&str> = command.body.split_whitespace().collect();
        #[cfg(feature = "rich-tui")]
        macro_rules! manage_caveats {
            () => {{
                let window = self.ui.surface.open_panel(
                    PanelMode::Inline(crate::tools_panel::height()),
                );
                let status = match self.permissions.session_caveats.edit(window) {
                    Ok(true) => self.permissions.session_caveats.describe(
                        self.env.workspace, &self.env.cfg,
                    ),
                    Ok(false) => "Caveats unchanged.".to_owned(),
                    Err(error) => format!(
                        "Caveats unavailable ({error}). Use /settings caveats developer or review."
                    ),
                };
                print_newt(&status, self.ui.color, self.ui.verbose);
            }};
        }
        if let ["settings", "caveats", rest @ ..] = panel_tokens.as_slice() {
            #[cfg(feature = "rich-tui")]
            if rest.is_empty() && std::io::IsTerminal::is_terminal(&std::io::stdout()) {
                manage_caveats!();
                self.ui.surface.save_history();
                println!();
                return Ok(Some(Step::Prompt));
            }
            match self.permissions.session_caveats.change(rest) {
                Ok(()) => print_newt(
                    &self
                        .permissions
                        .session_caveats
                        .describe(self.env.workspace, &self.env.cfg),
                    self.ui.color,
                    self.ui.verbose,
                ),
                Err(reason) => print_newt(reason, self.ui.color, self.ui.verbose),
            }
            self.ui.surface.save_history();
            println!();
            return Ok(Some(Step::Prompt));
        }
        // #2938: `/settings system-prompt edit` needs the terminal
        // (the editor) and the live system prompt, so it is the
        // session's, ahead of the typed form (which refuses it).
        if panel_tokens.as_slice() == ["settings", "system-prompt", "edit"] {
            use crate::system_prompt_edit::{self as spe, Outcome};
            let target = self
                .env
                .cfg
                .system_prompt_file()
                .or_else(spe::default_target);
            let Some(target) = target else {
                print_newt(
                    "no config directory to keep a system prompt in; set [prompt] file",
                    self.ui.color,
                    self.ui.verbose,
                );
                return Ok(Some(Step::Prompt));
            };
            let mut io = spe::RealIo::new(|cmd: &str| {
                self.ui
                    .surface
                    .run_bang_escape(cmd, self.ui.color, self.ui.verbose)
            });
            match spe::run(&mut io, &target, &self.context.system) {
                Ok(Outcome::Saved) => {
                    let path = target.display().to_string();
                    let _ = crate::settings_form::apply_and_record(
                        crate::settings_form::Field::SystemPrompt,
                        &path,
                        "/settings system-prompt edit",
                    );
                    self.context.refresh_prompt_override(
                        &self.env,
                        &self.ui,
                        &self.memory.manager,
                        &self.history.active_conversation_id,
                    );
                    let keep = if self
                        .env
                        .cfg
                        .prompt
                        .as_ref()
                        .is_some_and(|p| p.file.is_some())
                    {
                        String::new()
                    } else {
                        format!(" (add [prompt] file = \"{path}\" to keep it next session)")
                    };
                    print_newt(&format!("system prompt saved to {path}: the next request sends exactly this file{keep}"), self.ui.color, self.ui.verbose);
                }
                Ok(Outcome::Unchanged) => {
                    print_newt(
                        "system prompt unchanged; nothing saved",
                        self.ui.color,
                        self.ui.verbose,
                    );
                }
                Ok(Outcome::Empty) => print_newt(
                    "the editor left nothing; keeping the previous system prompt",
                    self.ui.color,
                    self.ui.verbose,
                ),
                Err(error) => print_newt(
                    &format!("system prompt edit failed: {error:#}"),
                    self.ui.color,
                    self.ui.verbose,
                ),
            }
            println!();
            return Ok(Some(Step::Prompt));
        }
        // Bare `/settings` IS the panel on a rich-tui TTY — the
        // chooser `slash_registry` has classified this family as
        // since #1981, now that #1986/#2020 supply a region to draw
        // in. Everything else keeps the typed form: a deep link
        // (`/settings rounds 40`) is one write with no question to
        // ask, and a piped / headless / lean session has no region,
        // which the plain-scroller rule requires keep working.
        // Set by the settings panel's backend row, and the only
        // reason that arm does not `continue`: the operator walked
        // through a door, so the `/backends` arm below runs as if
        // they had typed it — one commit path, not two.
        #[cfg(feature = "rich-tui")]
        let mut walked_to_backends = false;
        // #2932: the tool checklist. Opened by `/settings tools`
        // directly, or by Enter on the settings panel's `tools`
        // row. It REPORTS a choice; the write goes through
        // `settings_form::apply_and_record` — the one mutation
        // path, receipted — and then `cfg` is re-resolved so the
        // next turn's catalog, prompt and caveats all follow, and
        // the footer is told at once rather than at the next loop
        // head.
        #[cfg(feature = "rich-tui")]
        macro_rules! manage_tools {
            () => {{
                let mut panel = crate::tools_panel::ToolsPanel::new(&self.env.cfg.tool_exposure());
                let choice = crate::tools_panel::run(&mut panel, |draft| {
                    let height = crate::tools_panel::height();
                    // Release the checklist's terminal before opening the picker.
                    {
                        let window = self.ui.surface.open_panel(PanelMode::Inline(height));
                        crate::panel::drive(draft, height, window.as_ref())?;
                    }
                    if draft.caveats_requested {
                        manage_caveats!();
                    }
                    Ok(())
                });
                match choice {
                    Ok(Some(choice)) => {
                        let writes =
                            choice
                                .tools
                                .map(|v| (crate::settings_form::Field::Tools, v))
                                .into_iter()
                                .chain(choice.read_only.map(|v| {
                                    (crate::settings_form::Field::ReadOnly, v.to_string())
                                }));
                        for (field, value) in writes {
                            match crate::settings_form::apply_and_record(
                                field,
                                &value,
                                "/settings tools",
                            ) {
                                Ok(line) | Err(line) => {
                                    print_newt(&line, self.ui.color, self.ui.verbose)
                                }
                            }
                        }
                        reresolve(&mut self.env.cfg, self.ui.color, self.ui.verbose);
                        self.ui.surface.set_tool_policy(
                            self.permissions
                                .session_caveats
                                .label(self.env.cfg.tool_exposure().status_label()),
                        );
                    }
                    Ok(None) if panel.caveats_requested => {}
                    Ok(None) => print_newt("tools: cancelled", self.ui.color, self.ui.verbose),
                    Err(error) => print_newt(
                        &format!(
                            "tools panel unavailable ({error}); \
                     use /settings tools <all|pi|a,b,c>"
                        ),
                        self.ui.color,
                        self.ui.verbose,
                    ),
                }
            }};
        }
        // #3370: the shepherd seat picker. It writes the seat
        // through the receipted settings path itself; a run reads
        // the seat when it starts, and the session's own backend
        // and model are not touched, so nothing here re-resolves.
        #[cfg(feature = "rich-tui")]
        macro_rules! manage_seat {
            ($field:expr) => {{
                for line in crate::seat_picker::run(
                    $field,
                    &self.env.cfg,
                    &self.backend.choice,
                    self.ui.ask_surface,
                    &mut |rows: u16| self.ui.surface.open_panel(PanelMode::Inline(rows)),
                ) {
                    print_newt(&line, self.ui.color, self.ui.verbose);
                }
            }};
        }
        // #2933: the system prompt component checklist. Like the tools
        // panel it REPORTS a choice; each change is one `on|off <id>`
        // through the receipted settings path, then `cfg` is
        // re-resolved and the prompt rebuilt before the next turn.
        #[cfg(feature = "rich-tui")]
        if panel_tokens.as_slice() == ["settings", "system-prompt", "components"]
            && std::io::IsTerminal::is_terminal(&std::io::stdout())
        {
            let window = self
                .ui
                .surface
                .open_panel(PanelMode::Inline(crate::components_panel::height()));
            // A config that does not resolve has no components to show.
            let set = match crate::prompt_components_form::current() {
                Ok(set) => set,
                Err(e) => {
                    print_newt(
                        &format!("components panel unavailable: {e}"),
                        self.ui.color,
                        self.ui.verbose,
                    );
                    return Ok(Some(Step::Prompt));
                }
            };
            let mut panel = crate::components_panel::ComponentsPanel::new(
                &set,
                &crate::prompt_components_form::visible,
            );
            match crate::components_panel::run(&mut panel, window) {
                Ok(Some(choice)) => {
                    for (id, on) in choice {
                        let value = format!("{} {id}", if on { "on" } else { "off" });
                        match crate::settings_form::apply_and_record(
                            crate::settings_form::Field::SystemPrompt,
                            &value,
                            "/settings system-prompt components",
                        ) {
                            Ok(line) | Err(line) => {
                                print_newt(&line, self.ui.color, self.ui.verbose);
                            }
                        }
                    }
                    // The accepted-config path the Tools panel takes, also after
                    // rejected writes: never defaults.
                    reresolve(&mut self.env.cfg, self.ui.color, self.ui.verbose);
                    self.context.refresh_prompt_override(
                        &self.env,
                        &self.ui,
                        &self.memory.manager,
                        &self.history.active_conversation_id,
                    );
                }
                Ok(None) => print_newt("components: cancelled", self.ui.color, self.ui.verbose),
                Err(error) => print_newt(
                    &format!(
                        "components panel unavailable ({error}); \
                 use /settings system-prompt on|off <id>"
                    ),
                    self.ui.color,
                    self.ui.verbose,
                ),
            }
            self.ui.surface.save_history();
            println!();
            return Ok(Some(Step::Prompt));
        }
        #[cfg(feature = "rich-tui")]
        if panel_tokens.as_slice() == ["settings", "tools"]
            && std::io::IsTerminal::is_terminal(&std::io::stdout())
        {
            manage_tools!();
            self.ui.surface.save_history();
            println!();
            return Ok(Some(Step::Prompt));
        }
        // A bare seat opens its picker; with a value it is the
        // typed setting, below.
        #[cfg(feature = "rich-tui")]
        if let Some(field) = crate::seat_picker::requested(panel_tokens.as_slice())
            .filter(|_| std::io::IsTerminal::is_terminal(&std::io::stdout()))
        {
            manage_seat!(field);
            self.ui.surface.save_history();
            println!();
            return Ok(Some(Step::Prompt));
        }
        // #4083: `/flock tui` is one menu over `/flock on|off` and the two
        // seat pickers. It comes back after each change and closes on Esc.
        #[cfg(feature = "rich-tui")]
        if crate::commands::flock::names_tui(command.body)
            && std::io::IsTerminal::is_terminal(&std::io::stdout())
        {
            use crate::commands::flock::{tui_menu, tui_row, TuiRow};
            use crate::settings_form::Field;
            loop {
                let shepherding = crate::settings_form::shepherding();
                let menu = tui_menu(
                    shepherding,
                    &Field::ShepherdCoder.current(),
                    &Field::ShepherdReviewer.current(),
                );
                let row = crate::settings_form::ask_choice(self.ui.ask_surface, &menu)
                    .and_then(|choice| tui_row(&choice, shepherding));
                match row {
                    Some(TuiRow::Shepherding(to)) => print_newt(
                        &crate::settings_form::set_shepherding(to, "/flock tui"),
                        self.ui.color,
                        self.ui.verbose,
                    ),
                    Some(TuiRow::Seat(field)) => manage_seat!(field),
                    None => break,
                }
            }
            self.ui.surface.save_history();
            println!();
            return Ok(Some(Step::Prompt));
        }
        #[cfg(feature = "rich-tui")]
        if panel_tokens.as_slice() == ["settings"]
            && std::io::IsTerminal::is_terminal(&std::io::stdout())
        {
            // Resolved BEFORE the panel opens, like /psyche's
            // spinner: the list is a network fetch, and a panel
            // that made one in its draw loop would freeze the
            // terminal for as long as the backend took to answer.
            let models = commands::model::served_choices(&self.env.cfg);
            let current_model = resolve_backend_choice(&self.env.cfg)
                .ok()
                .map(|c| c.display_model().to_string())
                .unwrap_or_default();
            // #2567: the Inference section, resolved once with
            // the turn loop's own resolvers before the panel opens.
            let inference_rows = crate::inference_panel::gather(
                &self.env.cfg,
                &self.backend.choice,
                &self.backend.inf_model,
                &self.backend.inf_url,
                self.backend.inf_key.as_deref(),
                self.backend.inf_context_window,
                &self
                    .backend
                    .cap_cache
                    .get(&self.backend.cap_id)
                    .cloned()
                    .unwrap_or_default(),
                &self.backend.community_tunings,
                self.backend
                    .recovered_context_windows
                    .get(&self.backend.cap_id)
                    .copied(),
                self.context.context_size_override,
                self.context.token_gauge,
            );
            let mut initial_section = None;
            loop {
                let mut walked_to_permissions = false;
                let mut walked_to_workspaces = false;
                let mut walked_to_mcp = false;
                let mut walked_to_picker = None;
                let window = self
                    .ui
                    .surface
                    .open_panel(PanelMode::Inline(settings_panel::panel_height()));
                // #2009 PR13: the Audit section's rows. The fs read
                // is here; the verification and the rendering are in
                // `receipt_audit_lines`, so a row cannot be printed
                // without saying whether it still verifies.
                let audit_rows = newt_core::settings_receipt::receipt_path()
                    .and_then(|p| std::fs::read_to_string(p).ok())
                    .map_or_else(
                        || vec!["no settings receipts yet".to_string()],
                        |body| crate::lines_panel::receipt_audit_lines(&body),
                    );
                match settings_panel::run(
                    self.backend
                        .choice
                        .declared
                        .then(|| self.backend.choice.name.clone())
                        .or_else(|| active_backend_name(&self.env.cfg)),
                    models.clone(),
                    current_model.clone(),
                    audit_rows,
                    inference_rows.clone(),
                    initial_section,
                    window,
                ) {
                    Ok(outcome) => {
                        let (lines, model) = match outcome {
                            settings_panel::Outcome::Applied { lines, model } => (lines, model),
                            settings_panel::Outcome::OpenMcp { lines, model } => {
                                walked_to_mcp = true;
                                (lines, model)
                            }
                            settings_panel::Outcome::OpenPicker {
                                field,
                                lines,
                                model,
                            } => {
                                walked_to_picker = Some(field);
                                (lines, model)
                            }
                            settings_panel::Outcome::OpenPermissions { lines, model } => {
                                walked_to_permissions = true;
                                (lines, model)
                            }
                            settings_panel::Outcome::OpenWorkspaces { lines, model } => {
                                walked_to_workspaces = true;
                                (lines, model)
                            }
                            settings_panel::Outcome::OpenBackends { lines, model } => {
                                walked_to_backends = true;
                                (lines, model)
                            }
                        };
                        for line in lines {
                            print_newt(&line, self.ui.color, self.ui.verbose);
                        }
                        // The pick goes through `/model`'s own path,
                        // which validates the name against what the
                        // backend serves and refuses (with a
                        // suggestion) if it does not — the same
                        // handling `/psyche`'s spinner pick gets.
                        if let Some(model) = model {
                            commands::model::apply_model_choice(
                                &model,
                                self.ui.color,
                                self.ui.verbose,
                            );
                        }
                    }
                    // A panel that could not open is not a dead end:
                    // say why once and let the typed form ask, rather
                    // than leaving the operator with no way to change a
                    // setting on this terminal.
                    Err(error) => {
                        print_newt(
                            &format!("settings panel unavailable ({error}); asking instead"),
                            self.ui.color,
                            self.ui.verbose,
                        );
                        // The session's existing seam — the same one
                        // `dispatch_slash_with_ask` hands the form, so
                        // the fallback asks exactly where a `/settings`
                        // typed anywhere else would.
                        for line in crate::settings_form::run(self.ui.ask_surface, "") {
                            print_newt(&line, self.ui.color, self.ui.verbose);
                        }
                    }
                }
                reresolve(&mut self.env.cfg, self.ui.color, self.ui.verbose);
                #[cfg(all(unix, feature = "rich-tui"))]
                (self.ui.configure_frame)(&self.env.cfg);
                // Ordinary Apply returns before the typed slash-command
                // refresh. Update the live route and editor here too.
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
                self.ui.surface.reload()?;
                self.ui.is_vi = resolve_edit_mode() == newt_core::EditMode::Vi;
                if let Some(field) = walked_to_picker {
                    if field == crate::settings_form::Field::Tools {
                        manage_tools!();
                    } else {
                        manage_seat!(field);
                    }
                    initial_section = Some('s');
                    continue;
                }
                if walked_to_workspaces {
                    self.manage_workspaces();
                    initial_section = Some('w');
                    continue;
                }
                if walked_to_mcp {
                    if manage_mcp!(self, crate::mcp_manager::run) {
                        return Ok(Some(Step::Exit(Exit::Immediate)));
                    }
                    initial_section = Some('m');
                    continue;
                }
                if walked_to_permissions {
                    let posture = newt_policy::posture::active_posture();
                    let mut workflow = crate::permissions::PermissionWorkflow {
                        state: &mut self.permissions.permission_state,
                        config_path: self.permissions.permission_config_path.as_deref(),
                        key_path: self.permissions.key_path.as_deref(),
                        workspace: std::path::Path::new(self.env.workspace),
                        preset: posture.as_ref().and_then(ActivePosture::permission_clamp),
                        ceiling: self.permissions.cap.delegation().map(|d| d.caveats()),
                    };
                    match workflow.run_panel(
                        self.ui.ask_surface,
                        |height| self.ui.surface.open_panel(PanelMode::Inline(height)),
                        |state| {
                            crate::permission_panel_lines(
                                state,
                                self.permissions.prompt_permissions_enabled,
                                self.permissions.permission_log_path.as_deref(),
                                posture.as_ref(),
                            )
                        },
                    ) {
                        Ok(messages) => {
                            for message in messages {
                                print_newt(&message, self.ui.color, self.ui.verbose);
                            }
                        }
                        Err(error) => print_newt(
                            &format!("Permission settings: {error}"),
                            self.ui.color,
                            self.ui.verbose,
                        ),
                    }
                    reresolve(&mut self.env.cfg, self.ui.color, self.ui.verbose);
                    initial_section = Some('p');
                    continue;
                }
                break;
            }
            if !walked_to_backends {
                self.ui.surface.save_history();
                println!();
                return Ok(Some(Step::Prompt));
            }
        }

        if let Some(step) = self.psyche(&panel_tokens)? {
            return Ok(Some(step));
        }
        #[cfg(feature = "rich-tui")]
        if let Some(step) = self.model_panels(&panel_tokens, walked_to_backends)? {
            return Ok(Some(step));
        }

        Ok(None)
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 17:06 EST | Date: 2026-12-27
