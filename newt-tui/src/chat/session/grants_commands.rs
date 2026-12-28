//! Permission and approval commands.
use super::*;

impl Session<'_> {
    pub(super) fn grants(
        &mut self,
        command: Command<'_>,
        typed: (&str, &str, &str),
    ) -> CommandResult {
        // #263: review surface for prompted permission decisions.
        // Read-only by design — promoting an allow to a durable
        // grant is a human editing [tui.permissions] in config.
        if command.body == "permissions"
            || command.body == "allow"
            || command.body.starts_with("permissions ")
            || command.body.starts_with("allow ")
        {
            let perm_tail = if let Some(tail) = command.body.strip_prefix("permissions") {
                tail.trim()
            } else if let Some(tail) = command.body.strip_prefix("allow") {
                tail.trim()
            } else {
                ""
            };
            if let Some(tail) = perm_tail.strip_prefix("audit") {
                let tail = tail.trim();
                let limit = if tail.is_empty() {
                    50
                } else {
                    match tail.parse::<usize>() {
                        Ok(n) => n,
                        Err(_) => {
                            print_newt(
                                "usage: /permissions audit [N] (N must be an integer)",
                                self.ui.color,
                                self.ui.verbose,
                            );
                            println!();
                            return Ok(Some(Step::Prompt));
                        }
                    }
                };
                match self.permissions.permission_log_path.as_deref() {
                    Some(path) => {
                        let mut lines = permission_audit_lines(path, limit).into_iter();
                        if let Some(first) = lines.next() {
                            print_newt(&first, self.ui.color, self.ui.verbose);
                        }
                        for line in lines {
                            println!("{line}");
                        }
                        if perm_tail.trim() == "audit" {
                            print_newt(
                                "showing newest 50 (default). use /permissions audit N",
                                self.ui.color,
                                self.ui.verbose,
                            );
                        }
                    }
                    None => print_newt(
                        "permission log not configured for this session yet",
                        self.ui.color,
                        self.ui.verbose,
                    ),
                }
                println!();
                return Ok(Some(Step::Prompt));
            }
            if perm_tail == "save" {
                let posture = newt_policy::posture::active_posture();
                let result = if self.ui.interactive {
                    crate::permissions::PermissionWorkflow {
                        state: &mut self.permissions.permission_state,
                        config_path: self.permissions.permission_config_path.as_deref(),
                        key_path: self.permissions.key_path.as_deref(),
                        workspace: std::path::Path::new(self.env.workspace),
                        preset: posture.as_ref().and_then(ActivePosture::permission_clamp),
                        ceiling: self.permissions.cap.delegation().map(|d| d.caveats()),
                    }
                    .promote(self.ui.ask_surface)
                } else {
                    Err("Saving permissions requires interactive operator confirmation.".into())
                };
                print_newt(
                    &result.unwrap_or_else(|error| format!("Permission save failed: {error}")),
                    self.ui.color,
                    self.ui.verbose,
                );
                println!();
                return Ok(Some(Step::Prompt));
            }
            if !perm_tail.is_empty() {
                print_newt(
                    "usage: /permissions [save | audit N]",
                    self.ui.color,
                    self.ui.verbose,
                );
                println!();
                return Ok(Some(Step::Prompt));
            }
            let status = permissions_command_lines(
                &self.permissions.permission_state,
                self.permissions.prompt_permissions_enabled,
                self.permissions.permission_log_path.as_deref(),
                // #307: surface the active posture's preset clamp.
                newt_policy::posture::active_posture().as_ref(),
            );
            // #2009 PR10a / #1979: bare `/permissions` on a rich
            // TTY opens the chooser, the way `/backends` does. It
            // renders THESE lines — the verb's own words plus the
            // audit tail — so the panel and the command cannot
            // disagree about what the posture is.
            //
            // Gated on a real terminal: §3.3's rule is that reads
            // PRINT on a pipe and never open, so the text path
            // below still serves `newt solve`, the eval harness
            // and wyvern unchanged.
            #[cfg(feature = "rich-tui")]
            if perm_tail.is_empty() && std::io::IsTerminal::is_terminal(&std::io::stdout()) {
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
                    Err(e) => print_newt(
                        &format!("permissions panel error: {e}"),
                        self.ui.color,
                        self.ui.verbose,
                    ),
                }
                reresolve(&mut self.env.cfg, self.ui.color, self.ui.verbose);
                self.ui.surface.save_history();
                println!();
                return Ok(Some(Step::Prompt));
            }
            let mut lines = status.into_iter();
            if let Some(first) = lines.next() {
                print_newt(&first, self.ui.color, self.ui.verbose);
            }
            for line in lines {
                println!("{line}");
            }
            println!();
            return Ok(Some(Step::Prompt));
        }
        // #1749: reopen a decision the harness authorized on its
        // own. This reverses ONLY model adjudication — an operator
        // answer is not something the harness may discard.
        if command.body == "undo-lock" || command.body.starts_with("undo-lock ") {
            let arg = command.body.strip_prefix("undo-lock").unwrap_or("").trim();
            let ordinal = arg.parse::<usize>().ok();
            match (ordinal, self.history.last_adjudicated.take()) {
                (Some(ordinal), Some(previous)) => {
                    match previous.intake.undo_lock(ordinal) {
                        Some(reopened) => {
                            // #2085 PR-E2: a decision the harness
                            // adjudicated for itself has been
                            // handed back to the operator. Recorded
                            // only on the arm that actually
                            // reopened one — a bad ordinal changes
                            // nothing and journals nothing.
                            crate::event_receipt::decision_reopened(
                                &self.history.active_conversation_id,
                                ordinal,
                            );
                            // #2524 item 7: the batch is no
                            // longer printed here — the very next
                            // read (top of loop) is the operator's
                            // answer to it, so it goes through
                            // `present_clarification` instead,
                            // which shows the SAME batch text.
                            self.history.pending_clarification = Some(PendingClarification {
                                parent: previous.parent,
                                intake: reopened,
                            });
                        }
                        None => {
                            self.history.last_adjudicated = Some(previous);
                            print_newt(
                        "no assumption carries that ordinal — the numbers come from the `Assuming:` lines above",
                        self.ui.color,
                        self.ui.verbose,
                    );
                        }
                    }
                }
                (None, previous) => {
                    self.history.last_adjudicated = previous;
                    print_newt(
                "usage: /settings permissions decisions reopen <n>, where <n> is the ordinal from an `Assuming:` line",
                self.ui.color,
                self.ui.verbose,
            );
                }
                (Some(_), None) => {
                    print_newt(
                        "no assumption is open to reopen",
                        self.ui.color,
                        self.ui.verbose,
                    );
                }
            }
            self.ui.surface.save_history();
            println!();
            return Ok(Some(Step::Prompt));
        }
        if let ("herdr", action, arg) = typed {
            let result = self.permissions.approve.command(
        action,
        arg,
        |words| {
            anyhow::ensure!(
                self.backend.choice.kind != newt_core::BackendKind::Embedded,
                "Describing a grant in words needs a selected HTTP inference backend. Try /herdr approve reads or see /help herdr."
            );
            crate::approve::draft(words, &self.backend.choice, &self.backend.inf_model, &self.env.rt)
        },
        |operation| {
            crate::event_receipt::approve_control(&self.history.active_conversation_id, operation);
        },
    );
            print_newt(
                &result.unwrap_or_else(|e| format!("{e:#}")),
                self.ui.color,
                self.ui.verbose,
            );
            if action == "approve" {
                self.ui.surface.save_history();
            }
            return Ok(Some(Step::Prompt));
        }

        Ok(None)
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:06 EST | Date: 2026-12-27
