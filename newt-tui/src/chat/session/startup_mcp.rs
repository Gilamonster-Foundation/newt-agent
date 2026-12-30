//! Connect the permitted MCP servers while the terminal owner handles cancellation.

use super::*;

impl Launch<'_> {
    pub(in crate::chat) fn connect(
        &self,
        access: &mut Access,
        surface: &mut dyn InputSurface,
        active_conversation_id: &str,
        ask_surface: &(dyn Fn(
            &newt_core::interaction_surface::SurfaceInteraction,
        ) -> newt_policy::HumanQuestionOutcome
              + Sync),
        #[cfg(feature = "rich-tui")] open_permission_panel: &dyn Fn(
            u16,
        ) -> Option<
            crate::session_worker::PanelWindow,
        >,
    ) -> anyhow::Result<Option<(Mcp, newt_core::lifecycle::SessionId)>> {
        let Self {
            cfg,
            workspace,
            interactive,
            rt,
            terminal_owns_turn,
            surface_is_rich,
            color,
            verbose,
        } = *self;
        let Access {
            permissions,
            workspace_settings,
            ..
        } = access;
        let Permissions {
            permission_state,
            key_path,
            cap,
            permission_log_path,
            permission_denials_path,
            permission_config_path,
            prompt_permissions_enabled,
            ..
        } = permissions;

        // Connect to discovered MCP servers ONCE for the session (newt config +
        // Claude Code config). Failures are logged + skipped; their tools are added
        // to the agent's tool set, namespaced `server__tool`. `newt doctor` shows
        // the same discovery if a server is missing.
        let sanitize_mcp = cfg
            .tui
            .as_ref()
            .map(|t| t.sanitize_mcp_server_names)
            .unwrap_or(true);
        let allow_insecure_hosts = cfg
            .tui
            .as_ref()
            .map(|t| t.mcp_allow_insecure_hosts.clone())
            .unwrap_or_default();
        let mut explicit_net_hosts = cfg
            .tui
            .as_ref()
            .map(|t| t.permissions.net.clone())
            .unwrap_or_default();
        explicit_net_hosts.extend(permission_state.retained_net_hosts());
        explicit_net_hosts.sort();
        explicit_net_hosts.dedup();
        let startup_caveats = permission_state
            .recalled_caveats(cap.caveats(), cap.delegation().map(|d| d.caveats()))?;
        let startup_cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let startup_exit = std::sync::atomic::AtomicBool::new(false);
        permission_state.mcp_net_prompt_default = cfg
            .tui
            .as_ref()
            .map(|tui| tui.permissions.mcp_net_prompt_default);
        // #1662: THE identity of this running Newt, stable for its whole lifetime
        // and distinct from any conversation id. Minted here, before MCP startup,
        // so startup connect records carry it (#3037); it is installed as the
        // active session further down, once memory has initialised.
        let lifecycle_session = newt_core::lifecycle::new_session_id();
        let mcp = tokio::task::block_in_place(|| -> anyhow::Result<_> {
            let mut permission_gate = interactive.then(|| PromptPermissionGate {
                pending_command_retries: Default::default(),
                ask_surface: Some(ask_surface),
                #[cfg(feature = "rich-tui")]
                open_panel: terminal_owns_turn.then_some(open_permission_panel),
                danger: permission_state.danger_table(),
                state: permission_state,
                base: startup_caveats.clone(),
                key_path: key_path.clone(),
                conversation_id: active_conversation_id.to_owned(),
                log_path: permission_log_path.clone(),
                denials_path: permission_denials_path.clone(),
                config_path: permission_config_path.clone(),
                preset_clamp: None,
                delegation: cap.delegation(),
                color,
                verbose,
                authorization_prompts_enabled: *prompt_permissions_enabled,
                web_decision_timeout: crate::permissions::WEB_DECISION_TIMEOUT,
                cancel: Some(&startup_cancel),
                exit: Some(&startup_exit),
                ask_human: prompt_permission_choice
                    as fn(
                        &newt_core::tty::PromptWindow,
                        &newt_core::interaction_surface::SurfaceInteraction,
                    ) -> PromptChoice,
            });
            let connect_caveats = permission_gate.as_ref().map_or_else(
                || Ok(startup_caveats.clone()),
                |gate| gate.current_caveats(),
            )?;
            let mut grant_net = |request: &newt_policy::PermissionRequest| {
                if startup_cancel.load(std::sync::atomic::Ordering::Relaxed) {
                    return None;
                }
                permission_gate.as_mut()?.ask_mcp_net_grant(request)
            };
            let entries = Mcp::discover(workspace, &cfg.mcp_servers, sanitize_mcp);
            let total = entries.iter().filter(|e| e.enabled).count();
            let watching = interactive && total != 0;
            if watching {
                surface.turn_started(startup_cancel.clone());
            }
            let spinner = (watching && !terminal_owns_turn)
                .then(|| {
                    newt_core::tty::Spinner::start(
                        "Connecting MCP servers",
                        newt_core::tty::Sink::Stdout,
                        color,
                    )
                })
                .flatten();
            let pending = std::cell::RefCell::new(Vec::<String>::new());
            let completed = std::cell::Cell::new(0);
            let mcp = crate::with_interrupt_watch(
                watching && !terminal_owns_turn,
                &startup_cancel,
                || {
                    rt.block_on(Mcp::connect(
                        entries,
                        sanitize_mcp,
                        &allow_insecure_hosts,
                        // #1243 Leg 3: the full session leash (not just its net axis) so a
                        // spawned stdio MCP server is confined to the session's authority.
                        crate::mcp::McpLaunchAuthority {
                            caveats: &connect_caveats,
                            fs_bindings: &cap.fs_bindings,
                            protection: workspace_settings.protection.clone(),
                            session: Some(lifecycle_session.as_str()),
                            // Only the RichTUI has the picker that grants model access.
                            grant_required: surface_is_rich,
                        },
                        &explicit_net_hosts,
                        (
                            interactive.then_some(
                                &mut grant_net as &mut crate::mcp::McpNetGrantPrompt<'_>,
                            ),
                            &startup_cancel,
                        ),
                        |name, starting| {
                            let name = name.escape_debug().to_string();
                            let mut pending = pending.borrow_mut();
                            if starting {
                                pending.push(name);
                            } else {
                                pending.retain(|running| running != &name);
                                completed.set(completed.get() + 1);
                            }
                            if pending.is_empty() {
                                return;
                            }
                            let control = if watching && (terminal_owns_turn || cfg!(unix)) {
                                " · Ctrl-C cancels"
                            } else {
                                ""
                            };
                            let label = format!(
                                "MCP {}/{total} finished · connecting {}{control}",
                                completed.get(),
                                pending.join(", ")
                            );
                            if let Some(spinner) = &spinner {
                                spinner.set_label(&label);
                            } else {
                                print_newt(&label, color, verbose);
                            }
                        },
                    ))
                },
            );
            if watching {
                surface.turn_ended();
            }
            Ok(mcp)
        })?;
        if startup_exit.load(std::sync::atomic::Ordering::Relaxed) {
            return Ok(None);
        }
        Ok(Some((mcp, lifecycle_session)))
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:06 EST | Date: 2026-12-27
