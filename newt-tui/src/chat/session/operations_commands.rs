//! Runbooks, operating modes and tab commands.
use super::*;

impl Session<'_> {
    pub(super) fn operations(&mut self, command: Command<'_>) -> CommandResult {
        // Operating modes guide how the harness works; they do not
        // alter the authority posture above.
        // #3547: choose the tools the runbook engine may use.
        if command.body == "devops runbook setup" {
            // #3645: setup re-pins every saved tool, so a tool
            // that changes again afterwards is reported again.
            self.preferences.runbook_hold_notes.clear();
            let defs = self.tools.mcp.tool_defs();
            // #3645: each saved tool is pinned to the digest of
            // its definition and server. Taken before `test_tool`
            // borrows `mcp` mutably.
            let pins = self.tools.mcp.tool_digests();
            let runbook_tools = self.env.cfg.runbook().tools;
            let configured: std::collections::BTreeMap<String, newt_core::ToolLevel> =
                runbook_tools
                    .iter()
                    .map(|(name, entry)| (name.clone(), entry.level()))
                    .collect();
            // The operator typed `test N` or pressed `t`: one call, no arguments.
            let mut test_tool = |tool: &str| -> String {
                let args = serde_json::json!({});
                match newt_core::agentic::leash_mcp_call(
                    tool,
                    &args,
                    Some(newt_core::agentic::McpGrant::HumanApproved),
                ) {
                    Ok(leased) => tokio::task::block_in_place(|| {
                        self.env.rt.block_on(newt_core::agentic::McpTools::call(
                            &mut self.tools.mcp,
                            &leased,
                        ))
                    }),
                    Err(e) => e.reason,
                }
            };
            let save = |chosen: &std::collections::BTreeMap<String, newt_core::ToolLevel>| {
                crate::settings_form::persist_config(|text| {
                    newt_core::Config::with_runbook_tools(text, chosen, &pins)
                })
            };
            #[cfg(feature = "rich-tui")]
            let grid = self.ui.interactive && !defs.is_empty();
            #[cfg(not(feature = "rich-tui"))]
            let grid = false;
            if grid {
                #[cfg(feature = "rich-tui")]
                {
                    let mut panel = crate::runbook_panel::RunbookPanel::new(
                        newt_core::runbook_setup::candidates(&defs, &configured),
                    );
                    loop {
                        let window = self
                            .ui
                            .surface
                            .open_panel(crate::session_worker::PanelMode::Inline(24));
                        let _ = crate::panel::drive(&mut panel, 24, window.as_ref());
                        drop(window);
                        if let Some(n) = panel.take_test() {
                            let item = &panel.list[n];
                            panel.note = if item.level == Some(newt_core::ToolLevel::Read) {
                                let name = item.name.clone();
                                format!(
                                    "{name}: {}",
                                    newt_core::runbook_setup::test_outcome(&test_tool(&name))
                                )
                            } else {
                                "Only a tool set to read can be tested.".into()
                            };
                            continue;
                        }
                        let text = if panel.saved {
                            let chosen = newt_core::runbook_setup::levels(&panel.list);
                            match save(&chosen) {
                                Ok(()) => format!(
                                    "Saved {} runbook tool(s). They apply to the next turn.",
                                    chosen.len()
                                ),
                                Err(e) => format!("Not saved: {e}"),
                            }
                        } else {
                            "Setup cancelled; nothing saved.".to_string()
                        };
                        print_newt(&text, self.ui.color, self.ui.verbose);
                        break;
                    }
                }
            } else {
                crate::runbook_setup::run(
                    &defs,
                    &configured,
                    |prompt| match self.ui.surface.read_line(prompt) {
                        Ok(ReadOutcome::Line(line)) => Some(line),
                        _ => None,
                    },
                    &mut test_tool,
                    |text| print_newt(text, self.ui.color, self.ui.verbose),
                    save,
                );
            }
            reresolve(&mut self.env.cfg, self.ui.color, self.ui.verbose);
            self.ui.surface.save_history();
            println!();
            return Ok(Some(Step::Prompt));
        }
        if command.body == "devops" || command.body.starts_with("devops ") {
            let arg = command.body.strip_prefix("devops").unwrap_or("").trim();
            let result = crate::devops::Command::parse(arg).and_then(|cmd| {
                if matches!(cmd, crate::devops::Command::Watch(_)) {
                    anyhow::ensure!(
                        newt_core::ExposureSettings::from(self.env.cfg.tool_exposure())
                            .with_project(
                                self.permissions
                                    .session_caveats
                                    .bind(self.env.workspace, &self.env.cfg)
                            )
                            .operator_visible("devops_pane"),
                        "The current tool profile disables pane sharing."
                    );
                    anyhow::ensure!(
                        self.backend.choice.kind != newt_core::BackendKind::Embedded,
                        "Pane watch requires a selected HTTP inference backend."
                    );
                }
                let was_active = self.tools.devops.is_some();
                let status = cmd.apply(
                    &mut self.tools.devops,
                    self.ui.interactive,
                    &self.env.session_cwd,
                    &self.history.active_conversation_id,
                    |panes, seconds| {
                        panes.start_watch(
                            seconds,
                            &self.backend.choice,
                            &self.backend.inf_model,
                            self.backend.run_allowance.clone(),
                            &self.env.rt,
                        )
                    },
                )?;
                if let Some(action) = cmd
                    .operation()
                    .filter(|_| was_active || self.tools.devops.is_some())
                {
                    crate::event_receipt::devops_control(
                        &self.history.active_conversation_id,
                        action,
                    );
                }
                Ok(status)
            });
            // A new pane remains reachable even if its first watch read fails.
            if self.tools.devops.is_some()
                && self.preferences.active_operating_mode != OperatingMode::DevOps
            {
                handle_operating_mode_command(
                    "devops",
                    &mut self.preferences.active_operating_mode,
                    &self.preferences.conversation_mode_states,
                    self.ui.color,
                    self.ui.verbose,
                );
            } else if self.tools.devops.is_none()
                && self.preferences.active_operating_mode == OperatingMode::DevOps
            {
                handle_operating_mode_command(
                    "default",
                    &mut self.preferences.active_operating_mode,
                    &self.preferences.conversation_mode_states,
                    self.ui.color,
                    self.ui.verbose,
                );
            }
            print_newt(
                &result.unwrap_or_else(|e| format!("{e:#}")),
                self.ui.color,
                self.ui.verbose,
            );
            self.ui.surface.save_history();
            return Ok(Some(Step::Prompt));
        }
        if command.body == "mode" || command.body.starts_with("mode ") {
            let arg = command.body.strip_prefix("mode").unwrap_or("").trim();
            let mut words = arg.splitn(2, char::is_whitespace);
            let arg = if words
                .next()
                .is_some_and(|word| word.eq_ignore_ascii_case("devops"))
            {
                match crate::devops::DevOps::select(
                    &mut self.tools.devops,
                    words.next().unwrap_or("").trim(),
                    self.ui.interactive,
                    &self.env.session_cwd,
                    &self.history.active_conversation_id,
                ) {
                    Ok(panes) => print_newt(&panes.status(), self.ui.color, self.ui.verbose),
                    Err(e) => {
                        print_newt(&format!("DevOps: {e:#}"), self.ui.color, self.ui.verbose);
                        return Ok(Some(Step::Prompt));
                    }
                }
                "devops"
            } else {
                arg
            };
            handle_operating_mode_command(
                arg,
                &mut self.preferences.active_operating_mode,
                &self.preferences.conversation_mode_states,
                self.ui.color,
                self.ui.verbose,
            );
            self.ui.surface.save_history();
            println!();
            return Ok(Some(Step::Prompt));
        }
        // #1669 PR-A: the `/tab` family. Text-only in this slice —
        // no bar, no vi keys, no mouse — so this IS the whole tab
        // surface, and `/tab` with no argument is the piped-visible
        // view of tab state.
        if command.body == "tab" || command.body.starts_with("tab ") {
            let arg = command.body.strip_prefix("tab").unwrap_or("").trim();
            // Lean and ephemeral refuse honestly rather than going
            // silent or reading as an unknown command: the namespace
            // stays discoverable and the doctrine line explicit.
            // Tabs are RichTUI presentation over conversation
            // switching; lean expresses the same capability as
            // scrolled lines via /resume, /new and /rename.
            let refusal = crate::tab_switch::tab_surface_refusal(
                self.ui.surface_is_rich,
                self.history.ephemeral_session,
                self.history.conversation_store.is_some(),
            );
            match (refusal, self.history.conversation_store.as_ref()) {
                (Some(why), _) => print_newt(why, self.ui.color, self.ui.verbose),
                (None, None) => {
                    unreachable!("tab_surface_refusal returns Some when there is no store")
                }
                (None, Some(store)) => match crate::tabs::parse_tab_command(arg) {
                    Err(usage) => print_newt(&usage, self.ui.color, self.ui.verbose),
                    Ok(action) => {
                        apply_tab!(self, action, store);
                    }
                },
            }
            self.ui.surface.save_history();
            println!();
            return Ok(Some(Step::Prompt));
        }

        Ok(None)
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:06 EST | Date: 2026-12-27
