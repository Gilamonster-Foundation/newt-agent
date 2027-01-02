//! Session status and diagnostics.
use super::*;

/// Flip the machine-wide dock switch. Disabling ends this terminal's own dock
/// first, whatever happens to the marker: an operator who asked to disconnect
/// must not stay connected because a file could not be written.
fn switch_docking(
    root: Option<&std::path::Path>,
    disable: bool,
    stop: impl FnOnce(),
) -> std::io::Result<bool> {
    if disable {
        stop();
    }
    let root = root.ok_or_else(|| std::io::Error::other("no config directory"))?;
    newt_core::dock_registry::set_exposure_disabled(root, disable)
}

impl Session<'_> {
    /// Offer one local review after a completed turn. The model cannot
    /// choose a row, accept a removal, or retry a failed operation here.
    #[cfg(feature = "rich-tui")]
    pub(super) fn offer_access_review(&mut self, local: bool) {
        let skipped = self.permissions.cap.fs_bindings.take_missing_write();
        let state = &mut self.permissions.permission_state;
        if !local
            || !self.ui.interactive
            || !self.ui.surface_is_rich
            || !self.permissions.prompt_permissions_enabled
            || state.web_store.is_some()
        {
            return;
        }
        let missing = skipped
            && !state.missing_review_offered
            && newt_core::ocap_store_remove::removal_unavailable_reason().is_none()
            && crate::ocap_audit::listing(state)
                .0
                .iter()
                .any(crate::ocap_audit::AuditRow::missing_write);
        if missing {
            state.missing_review_offered = true;
        } else if !state.denial_review_offered && self.plans.repeated_failures.repeated_denial() {
            state.denial_review_offered = true;
        } else {
            return;
        }
        if !crate::ocap_audit::offer_review(self.ui.ask_surface, missing) {
            return;
        }
        if missing {
            self.audit_approvals(true);
        } else {
            for line in crate::permissions_command_lines(
                state,
                self.permissions.prompt_permissions_enabled,
                self.permissions.permission_log_path.as_deref(),
                newt_policy::posture::active_posture().as_ref(),
            ) {
                print_newt(&line, self.ui.color, self.ui.verbose);
            }
            print_newt("Use /ocap audit to review saved approvals or newt doctor to inspect missing paths.", self.ui.color, self.ui.verbose);
        }
    }

    fn audit_approvals(&mut self, missing_only: bool) {
        #[cfg(not(feature = "rich-tui"))]
        let _ = missing_only;
        let holders = crate::ocap_audit::holders(
            self.tools.mcp.has_stdio_server(),
            self.members
                .flock
                .as_ref()
                .is_some_and(|f| !f.list().is_empty()),
        );
        #[cfg(feature = "rich-tui")]
        let lines = crate::ocap_audit::lines(
            &mut self.permissions.permission_state,
            &crate::ocap_audit::Journal {
                path: self.permissions.permission_log_path.as_deref(),
                conversation: &self.history.active_conversation_id,
            },
            &crate::ocap_audit::Session {
                holders,
                base: self.permissions.cap.caveats(),
                ceiling: self.permissions.cap.delegation().map(|d| d.caveats()),
                saved: crate::ocap_audit::SavedStore {
                    config: self.permissions.permission_config_path.as_deref(),
                    key: self.permissions.key_path.as_deref(),
                    workspace: std::path::Path::new(self.env.workspace),
                },
            },
            self.ui.interactive,
            missing_only,
            self.ui.ask_surface,
            |height| self.ui.surface.open_panel(PanelMode::Inline(height)),
        );
        #[cfg(not(feature = "rich-tui"))]
        let lines = crate::ocap_audit::lines(&self.permissions.permission_state, holders.as_ref());
        for line in lines {
            print_newt(&line, self.ui.color, self.ui.verbose);
        }
        println!();
    }

    pub(super) fn diagnostics(&mut self, command: Command<'_>) -> CommandResult {
        if command.body == "doctor" {
            if self.backend.inf_kind != newt_core::BackendKind::Openai
                || self.backend.choice.api != newt_core::OpenAiApi::ChatCompletions
                || self.backend.inf_model.trim().is_empty()
            {
                print_newt(
                    "No active Chat Completions model. Run newt doctor for all backends.",
                    self.ui.color,
                    self.ui.verbose,
                );
            } else {
                let diagnosis =
                    self.env
                        .rt
                        .block_on(newt_core::backend_probe::diagnose_chat_counter(
                            &self.backend.inf_url,
                            &self.backend.inf_model,
                            self.backend.inf_key.as_deref(),
                            self.backend.choice.capability_decision().chat_completions(),
                        ));
                print_newt(&diagnosis.to_string(), self.ui.color, self.ui.verbose);
                if diagnosis.can_use_local_estimate() {
                    print_newt(
                        "Run newt doctor --fix in a terminal to review this change.",
                        self.ui.color,
                        self.ui.verbose,
                    );
                }
            }
            println!();
            return Ok(Some(Step::Prompt));
        }
        // #1030: `/status` / `/info` quick state surfaces.
        if command.body == "status" || command.body == "info" {
            let mut lines = vec![
                format!("workspace: {}", self.env.workspace),
                format!("conversation: {}", self.history.active_conversation_id),
                format!(
                    "backend: {} @ {} ({})",
                    self.backend.inf_model,
                    self.backend.inf_url,
                    self.backend.inf_kind.label()
                ),
                format!(
                    "prompt permissions: {}",
                    if self.permissions.prompt_permissions_enabled {
                        "ON"
                    } else {
                        "OFF"
                    }
                ),
            ];
            if command.body == "info" {
                lines.push(format!(
                    "{agent} version: {}",
                    newt_core::build_info::harness_version(),
                    agent = newt_core::build_info::agent_name()
                ));
                if self.ui.surface_is_rich {
                    lines.push(format!(
                        "keyboard: {}",
                        newt_core::tty::input::keyboard_tier()
                    ));
                }
                lines.push(format!(
                    "active mode: {}",
                    self.preferences.active_operating_mode.as_str()
                ));
                lines.push(format!(
                    "active posture: {}",
                    newt_policy::posture::active_posture()
                        .as_ref()
                        .map_or("off", |p| p.name.as_str())
                ));
                if let Some(path) = self.permissions.permission_log_path.as_deref() {
                    lines.push(format!("permission log: {}", path.display()));
                }
            }
            let mut it = lines.into_iter();
            if let Some(first) = it.next() {
                print_newt(&first, self.ui.color, self.ui.verbose);
            }
            for line in it {
                println!("{line}");
            }
            println!();
            return Ok(Some(Step::Prompt));
        }
        // `/byline` — show the operator (and the model) the exact
        // `Co-authored-by:` block the next commit would carry.
        // Read-only. Rendered by the SAME finalizer the commit
        // path runs, over the live envelope this loop refreshes,
        // so it cannot show a shape a commit would not produce —
        // and so a model can check its credit instead of guessing
        // one and hand-writing it.
        if command.body == "byline" {
            print_newt(
                "the next commit would be signed:",
                self.ui.color,
                self.ui.verbose,
            );
            match self
                .tools
                .session_git_tool
                .as_ref()
                .and_then(|t| t.attribution.as_ref())
            {
                Some(ca) => {
                    for line in ca.byline(&ca.contributors) {
                        println!("  {line}");
                    }
                }
                // No envelope means no commit path is armed yet;
                // say so rather than rendering a plausible guess.
                None => println!("  (no commit identity resolved yet)"),
            }
            println!();
            return Ok(Some(Step::Prompt));
        }
        if command.body == "docs" {
            print_newt("docs and help:", self.ui.color, self.ui.verbose);
            println!("  https://github.com/Gilamonster-Foundation/newt-agent");
            println!("  https://github.com/Gilamonster-Foundation/newt-agent/blob/main/README.md");
            println!("  https://github.com/Gilamonster-Foundation/newt-agent/issues");
            println!("  https://github.com/Gilamonster-Foundation/newt-agent/tree/main/docs");
            println!("  /help (command list) · /help <cmd> (command detail)");
            println!();
            return Ok(Some(Step::Prompt));
        }
        // req 7: the operator's dock kill-switch. `/dock disable`
        // writes the `dock-exposure-disabled` marker in the config
        // dir that the co-located newt-web + its mesh responder both
        // check fail-closed, forcibly undocking THIS box from every
        // remote hub at once. `/dock status` reports the switch and
        // the signed approved-dock registry.
        if command.body == "dock" || command.body.starts_with("dock ") {
            let sub = command.body.strip_prefix("dock").unwrap_or("").trim();
            let cfg_dir = newt_core::Config::user_config_dir();
            use newt_core::dock_registry::exposure_disabled;
            match sub {
                "disable" | "off" | "enable" | "on" => {
                    let disable = matches!(sub, "disable" | "off");
                    let switched = switch_docking(cfg_dir.as_deref(), disable, || {
                        #[cfg(feature = "mesh")]
                        self.stop_dock();
                    });
                    let notice = match switched {
                        Ok(changed) => {
                            if changed {
                                crate::event_receipt::dock_switched(sub);
                            }
                            if disable {
                                "remote docking DISABLED for this machine until `/dock enable`"
                            } else {
                                "remote docking re-enabled for approved peers"
                            }
                        }
                        Err(e) => {
                            let action = if disable { "disable" } else { "enable" };
                            print_newt(
                                &format!("could not {action} docking: {e}"),
                                self.ui.color,
                                self.ui.verbose,
                            );
                            return Ok(Some(Step::Prompt));
                        }
                    };
                    print_newt(notice, self.ui.color, self.ui.verbose);
                }
                "status" | "" => {
                    let disabled = cfg_dir.as_deref().is_none_or(exposure_disabled);
                    #[cfg(feature = "mesh")]
                    if !disabled {
                        self.dock_status();
                    } else if self.tools.dock.is_some() {
                        println!("Agent Mesh paused. Use /dock stop to stay disconnected after /dock enable.");
                    }
                    print_newt(
                        &format!(
                            "remote docking: {}",
                            if disabled {
                                "DISABLED (kill-switch on)"
                            } else {
                                "enabled"
                            }
                        ),
                        self.ui.color,
                        self.ui.verbose,
                    );
                    if let (Some(dir), Some(cfg)) =
                        (cfg_dir.as_ref(), newt_core::Config::user_config_path())
                    {
                        let identity = dir.join("identity.pem");
                        let (reg, _warn) =
                            newt_core::dock_registry::load_docks_with_identity(&cfg, &identity);
                        let live = reg.live();
                        if live.is_empty() {
                            println!("  approved peers: none (approve with `newt dock approve`)");
                        } else {
                            println!("  approved peers:");
                            for d in live {
                                println!(
                                    "    {} ({}…) {}",
                                    d.peer_label,
                                    &d.peer_agent_fingerprint
                                        [..12.min(d.peer_agent_fingerprint.len())],
                                    d.scope.as_wire()
                                );
                            }
                        }
                        println!("  durable revoke: `newt dock revoke-all`");
                    }
                }
                #[cfg(feature = "mesh")]
                other => {
                    if let Err(err) = self.mesh_command(other) {
                        let message = crate::transcript_pager::escaped_line(&format!("{err:#}"));
                        print_newt(
                            &format!("Agent Mesh: {message}"),
                            self.ui.color,
                            self.ui.verbose,
                        );
                    }
                }
                #[cfg(not(feature = "mesh"))]
                _ => print_newt(
                    "This build supports /dock status, disable and enable. For session docking, install a release binary or build newt-agent with --features mesh.",
                    self.ui.color,
                    self.ui.verbose,
                ),
            }
            println!();
            return Ok(Some(Step::Prompt));
        }
        // #2679: propose a durable `approve.toml` from this session's
        // flight-recorder capture. Session-scoped — only the caveats
        // recorded under THIS session survive, so a shared capture
        // never mixes one session's observed authority with another's.
        if command.body == "ocap" || command.body.starts_with("ocap ") {
            let save = match crate::parse_ocap_command(command.body) {
                Some(crate::OcapCommand::Propose { save }) => save,
                Some(crate::OcapCommand::Audit) => {
                    self.audit_approvals(false);
                    return Ok(Some(Step::Prompt));
                }
                None => {
                    print_newt(crate::OCAP_USAGE, self.ui.color, self.ui.verbose);
                    println!();
                    return Ok(Some(Step::Prompt));
                }
            };
            let _ = &self.history.active_conversation_id;
            let user_config = newt_core::Config::user_config_path();
            let config_path = user_config.as_deref();
            let session = newt_core::lifecycle::active_session();
            let lines = match crate::ocap_propose_command_lines(
                None,
                config_path,
                save,
                session.as_deref(),
            ) {
                Ok(lines) => lines,
                Err(error) => {
                    print_newt(&error.to_string(), self.ui.color, self.ui.verbose);
                    println!();
                    return Ok(Some(Step::Prompt));
                }
            };
            for line in lines {
                println!("{line}");
            }
            println!();
            return Ok(Some(Step::Prompt));
        }
        if command.body == "venv" || command.body.starts_with("venv ") {
            let ws = std::path::Path::new(self.env.workspace);
            let lines = match crate::venv::parse(&command.body["venv".len()..]) {
                Err(usage) => vec![usage.to_string()],
                Ok(crate::venv::VenvCommand::Status) => crate::venv::status_lines(
                    newt_core::agentic::active_venv().as_deref(),
                    newt_core::agentic::selected_venv().is_some(),
                    ws,
                    &crate::venv::detect(ws, crate::venv::child_dirs, std::path::Path::is_file),
                ),
                Ok(crate::venv::VenvCommand::Use(arg)) => {
                    match crate::venv::resolve(ws, &arg, std::path::Path::is_file) {
                        Err(refused) => vec![refused],
                        Ok(venv) => {
                            if !cfg!(unix) {
                                print_newt(
                                    "Selecting a virtualenv during a session requires Unix.",
                                    self.ui.color,
                                    self.ui.verbose,
                                );
                                return Ok(Some(Step::Prompt));
                            }
                            let bin = venv.join("bin");
                            let grants =
                                crate::executables_in(&[bin.to_string_lossy().into_owned()]);
                            if grants.is_empty() {
                                print_newt("No executable was found in the virtualenv bin directory. Selection unchanged.", self.ui.color, self.ui.verbose);
                                return Ok(Some(Step::Prompt));
                            }
                            self.permissions
                                .permission_state
                                .set_operator_venv_grants(grants.iter().cloned());
                            newt_core::agentic::set_session_venv(Some(&venv));
                            let shown = venv.to_string_lossy();
                            crate::event_receipt::venv_switched("use", &shown);
                            let interpreter = std::fs::canonicalize(bin.join("python"))
                                .map(|real| format!("; python is {}", real.display()))
                                .unwrap_or_default();
                            vec![format!(
                                "venv {shown} selected for this session with {} executables{interpreter}. \
                                 Denials and workspace protection still apply. /venv off revokes the selection.",
                                grants.len()
                            )]
                        }
                    }
                }
                Ok(crate::venv::VenvCommand::Off) => match newt_core::agentic::selected_venv() {
                    None => vec!["no /venv use grant to revoke".to_string()],
                    Some(venv) => {
                        self.permissions
                            .permission_state
                            .set_operator_venv_grants([]);
                        newt_core::agentic::set_session_venv(None);
                        crate::event_receipt::venv_switched("off", &venv);
                        vec![format!("venv {venv} grant revoked for this session")]
                    }
                },
            };
            for line in lines {
                print_newt(&line, self.ui.color, self.ui.verbose);
            }
            println!();
            return Ok(Some(Step::Prompt));
        }
        if command.body == "permissions worktree-lift" {
            self.env.worktree_session.lift();
            print_newt("Worktree write restriction lifted for this task; ordinary permissions still apply.", self.ui.color, self.ui.verbose);
            return Ok(Some(Step::Prompt));
        }

        Ok(None)
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:06 EST | Date: 2026-12-27

#[cfg(test)]
mod tests {
    use super::switch_docking;

    /// Review of #3928: a failed marker write left the share running.
    #[test]
    fn disabling_stops_the_dock_even_when_the_marker_cannot_be_written() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing");
        for root in [None, Some(missing.as_path())] {
            let mut stopped = false;
            assert!(switch_docking(root, true, || stopped = true).is_err());
            assert!(stopped, "{root:?}");
        }
        let mut stopped = false;
        assert!(switch_docking(Some(dir.path()), true, || stopped = true).unwrap());
        assert!(stopped);
        let enable = switch_docking(Some(dir.path()), false, || panic!("enable stops nothing"));
        assert!(enable.unwrap());
    }
}
