//! Operations share one prompt gate and may request an immediate exit.
macro_rules! manage_mcp {
    ($session:ident, $operation:path) => {{
        reresolve(
            &mut $session.env.cfg,
            $session.ui.color,
            $session.ui.verbose,
        );
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let exit = std::sync::atomic::AtomicBool::new(false);
        let posture = newt_policy::posture::active_posture();
        let mut gate = PromptPermissionGate {
            pending_command_retries: Default::default(),
            ask_surface: Some($session.ui.ask_surface),
            #[cfg(feature = "rich-tui")]
            open_panel: $session
                .ui
                .terminal_owns_turn
                .then_some($session.ui.open_permission_panel),
            danger: $session.permissions.permission_state.danger_table(),
            state: &mut $session.permissions.permission_state,
            base: operating_mode_caveats(
                $session.env.cfg.tool_exposure().read_only,
                $session.preferences.active_operating_mode,
                $session
                    .preferences
                    .conversation_mode_states
                    .plan
                    .is_active(),
                effective_caveats($session.permissions.cap.caveats(), posture.as_ref()),
            ),
            key_path: $session.permissions.key_path.clone(),
            conversation_id: $session.history.active_conversation_id.clone(),
            log_path: $session.permissions.permission_log_path.clone(),
            denials_path: $session.permissions.permission_denials_path.clone(),
            config_path: $session.permissions.permission_config_path.clone(),
            preset_clamp: operating_mode_permission_clamp(
                $session.env.cfg.tool_exposure().read_only,
                $session.preferences.active_operating_mode,
                $session
                    .preferences
                    .conversation_mode_states
                    .plan
                    .is_active(),
                posture
                    .as_ref()
                    .and_then(ActivePosture::permission_clamp)
                    .cloned(),
            ),
            delegation: $session.permissions.cap.delegation(),
            color: $session.ui.color,
            verbose: $session.ui.verbose,
            authorization_prompts_enabled: $session.permissions.prompt_permissions_enabled,
            web_decision_timeout: crate::permissions::WEB_DECISION_TIMEOUT,
            cancel: Some(cancel.as_ref()),
            exit: Some(&exit),
            ask_human: prompt_permission_choice
                as fn(
                    &newt_core::tty::PromptWindow,
                    &newt_core::interaction_surface::SurfaceInteraction,
                ) -> PromptChoice,
        };
        if let Err(error) = $operation(
            &mut $session.tools.mcp,
            $session.ui.surface.as_mut(),
            &mut gate,
            crate::mcp_manager::Context {
                cfg: &$session.env.cfg,
                workspace: $session.env.workspace,
                runtime: &$session.env.rt,
                cancel: cancel.clone(),
                terminal_owns_turn: $session.ui.terminal_owns_turn,
                #[cfg(feature = "rich-tui")]
                surface_is_rich: $session.ui.surface_is_rich,
            },
        ) {
            print_newt(
                &format!("MCP panel unavailable: {error}"),
                $session.ui.color,
                $session.ui.verbose,
            );
        }

        exit.load(std::sync::atomic::Ordering::Relaxed)
    }};
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:06 EST | Date: 2026-12-27
