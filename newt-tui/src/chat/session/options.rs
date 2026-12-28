//! Reload the prompt only when its inputs change.
use super::*;

impl Context {
    pub(super) fn refresh_prompt_override(
        &mut self,
        env: &Environment<'_>,
        ui: &Surface<'_>,
        memory: &newt_core::MemoryManager,
        conversation: &str,
    ) {
        let components_now = env.cfg.prompt_components().unwrap_or_default();
        let skills_now = (self.skills_off)(&env.cfg);
        if skills_now != self.last_skills_off {
            self.last_skills_off = skills_now;
            if reconcile_posture_skill(&env.cfg) {
                print_newt(
                    "posture skill updated to match [skills] off",
                    ui.color,
                    ui.verbose,
                );
            }
            self.system = rebuild_system_prompt_for(
                env.workspace,
                memory,
                self.active_persona.as_ref(),
                conversation,
                &env.cfg,
                Some(&*self.report_sink),
            );
            print_newt(
                "system prompt rebuilt (skills changed)",
                ui.color,
                ui.verbose,
            );
        }
        if components_now != self.last_components {
            self.last_components = components_now;
            self.system = rebuild_system_prompt_for(
                env.workspace,
                memory,
                self.active_persona.as_ref(),
                conversation,
                &env.cfg,
                Some(&*self.report_sink),
            );
            print_newt(
                "system prompt rebuilt (components changed)",
                ui.color,
                ui.verbose,
            );
        }
        if crate::system_prompt_edit::refresh_override(
            &mut self.last_override,
            crate::try_system_prompt_override,
            || {
                self.system = rebuild_system_prompt_for(
                    env.workspace,
                    memory,
                    self.active_persona.as_ref(),
                    conversation,
                    &env.cfg,
                    Some(&*self.report_sink),
                );
            },
        ) {
            print_newt(
                "system prompt rebuilt (override changed)",
                ui.color,
                ui.verbose,
            );
        }
    }
}

impl Session<'_> {
    // Only operator-origin input reaches this branch. The form
    // edits an immutable next-launch candidate, never the live
    // capability or the model's tool surface.
    pub(super) fn manage_workspaces(&mut self) {
        let result = (|| -> anyhow::Result<Vec<String>> {
            anyhow::ensure!(
                self.env.workspace_settings.protection.is_some(),
                "{}",
                self.env
                    .workspace_settings
                    .unavailable
                    .as_deref()
                    .unwrap_or("workspace settings were not protected at startup")
            );
            let recalled = self.permissions.permission_state.recalled_caveats(
                self.permissions.cap.caveats(),
                self.permissions.cap.delegation().map(|d| d.caveats()),
            )?;
            let posture = newt_policy::posture::active_posture();
            let active = Self::session_limits(
                self.preferences.active_operating_mode,
                self.context.active_persona.as_ref(),
                &self.env.cfg,
                &recalled,
                posture.as_ref(),
                self.preferences.conversation_mode_states.plan.is_active(),
            );
            let (active, _) = self.permissions.session_caveats.for_turn(
                self.env.workspace,
                &self.env.cfg,
                active,
            );
            let permissions = resolve_tui(&self.env.cfg)
                .map(|tui| tui.permissions)
                .unwrap_or_default();
            let mut additional = vec![
                                    "Explicit launch grants and separate permanent approvals are independent of saved profiles.".to_owned(),
                                    "Operating modes and inherited delegation may further narrow this authority.".to_owned(),
                                ];
            additional.extend(
                newt_core::ocap_store::approved_grants(
                    &self.permissions.permission_state.ocap_policy,
                )
                .iter()
                .map(|(kind, target)| {
                    format!(
                        "Signed OCAP approval: {} {}",
                        kind.as_str(),
                        serde_json::to_string(target).unwrap_or_default()
                    )
                }),
            );
            if newt_core::launch_authority::current().workspace_access() {
                additional.push("This launch's --workspace-access overrides the saved command preset for this session only.".to_owned());
            }
            let validate =
                |root: &std::path::Path, profile: &newt_core::durable_grants::WorkspaceProfile| {
                    self.env
                        .workspace_settings
                        .validate_candidate(root, profile, &permissions)
                };
            crate::workspace_settings::run(
                crate::workspace_settings::WorkspaceSettingsContext {
                    workspace: std::path::Path::new(self.env.workspace),
                    current_dir: &self.env.session_cwd,
                    active: &active,
                    permissions: &permissions,
                    config_path: self.env.workspace_settings.config_path.as_deref(),
                    key_path: self.env.workspace_settings.key_path.as_deref(),
                    interactive_operator: self.ui.interactive,
                    additional_access: &additional,
                    validate: &validate,
                },
                self.ui.ask_surface,
            )
            .map_err(anyhow::Error::msg)
        })();
        match result {
            Ok(lines) => {
                for line in lines {
                    print_newt(&line, self.ui.color, self.ui.verbose);
                }
            }
            Err(error) => print_newt(
                &format!("Workspace settings: {error:#}"),
                self.ui.color,
                self.ui.verbose,
            ),
        }
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 22:54 EST | Date: 2026-12-27
