//! Select and present a roadmap.
use super::*;

impl Session<'_> {
    pub(super) fn roadmap(&mut self, command: Command<'_>) -> CommandResult {
        let task = command.task;
        // #1030: /roadmap — author + view a Roadmap→Phase→Plan→Task
        // tree; /tree renders the active roadmap (alias of /roadmap show).
        if command.body == "roadmap"
            || command.body.starts_with("roadmap ")
            || command.body == "plan"
            || command.body.starts_with("plan ")
            || command.body == "tree"
        {
            // #2009 PR12: `/tree` and `/plan` are retired doors
            // onto `/roadmap`. A retired READ still reads; a
            // retired MUTATOR redirects and changes nothing, so a
            // habitual `/plan done` cannot half-work through a
            // shim that is supposed to be dying.
            let retired_door = command.body == "tree"
                || command.body == "plan"
                || command.body.starts_with("plan ");
            let cmd = if command.body == "tree" {
                "/roadmap tree".to_string()
            } else if command.body == "plan" {
                "/roadmap".to_string()
            } else if let Some(rest) = command.body.strip_prefix("plan ") {
                format!("/roadmap {rest}")
            } else {
                task.to_string()
            };
            if retired_door {
                // `strip_prefix`, not `trim_start_matches('/')`:
                // this parses a line THIS code just built, it is
                // not a dispatch interception, and the site pin
                // counts the latter. Using the interception shape
                // here would inflate that count for a call that
                // intercepts nothing.
                let rest = cmd.strip_prefix('/').unwrap_or(&cmd);
                let rest = rest.strip_prefix("roadmap").unwrap_or(rest).trim();
                if !crate::roadmap_subcommand_reads(rest) {
                    print_newt(
                        &format!(
                            "/{} is retired — use `{cmd}` (nothing changed)",
                            command.body
                        ),
                        self.ui.color,
                        self.ui.verbose,
                    );
                    self.ui.surface.save_history();
                    println!();
                    return Ok(Some(Step::Prompt));
                }
            }
            match self.history.conversation_store.as_ref() {
                Some(store) => {
                    match handle_roadmap_command(
                        &cmd,
                        store,
                        &mut self.history.active_roadmap_id,
                        &self.history.active_conversation_id,
                        self.env.workspace,
                    ) {
                        Ok(outcome) => {
                            print_newt(&outcome.message, self.ui.color, self.ui.verbose);
                            // #1030 resume-to-cursor: /roadmap next on a bound Plan
                            // node switches to that node's conversation (same
                            // claim-guarded restore as /resume).
                            if let Some(target) = outcome.switch_to {
                                // #1669 PR-A blocker 2: roadmap
                                // navigation selects a conversation
                                // too, so it asks the same seam.
                                let adopted = {
                                    let mut tab_ctx = tab_ctx!(self, store);
                                    crate::tab_switch::adopt_conversation(
                                        &mut tab_ctx,
                                        &mut self.history.tabs,
                                        &target,
                                    )
                                };
                                let elsewhere = match adopted {
                                    Err(e) => {
                                        print_newt(
                                            &crate::tab_switch::refusal_text(&e),
                                            self.ui.color,
                                            self.ui.verbose,
                                        );
                                        true
                                    }
                                    Ok(crate::tab_switch::Adopted::ActivatedExistingTab {
                                        index,
                                        ..
                                    }) => {
                                        print_newt(
                                            &format!(
                                                "tab {} — that node's conversation is \
                                         already open there, switched to it",
                                                index + 1
                                            ),
                                            self.ui.color,
                                            self.ui.verbose,
                                        );
                                        true
                                    }
                                    Ok(_) => false,
                                };
                                if elsewhere {
                                    // handled by the seam
                                } else if target != self.history.active_conversation_id {
                                    match store.claim(&target) {
                                        Ok(newt_core::ClaimOutcome::HeldBy { host, pid }) => {
                                            print_newt(
                                                &format!(
                                                    "that node's conversation is open in \
                                         another {agent} (pid {pid} on {host}) — \
                                         not switching",
                                                    agent = newt_core::build_info::agent_name()
                                                ),
                                                self.ui.color,
                                                self.ui.verbose,
                                            );
                                        }
                                        Ok(newt_core::ClaimOutcome::Claimed) => {
                                            let outgoing =
                                                self.history.active_conversation_id.clone();
                                            let _ = store.release(&outgoing);
                                            let mut ctx = ConversationCommandContext {
                                                cfg: &self.env.cfg,
                                                store,
                                                persona_store: &self.context.persona_store,
                                                workspace: self.env.workspace,
                                                memory: &mut self.memory.manager,
                                                system: &mut self.context.system,
                                                active_persona: &mut self.context.active_persona,
                                                active_conversation_id: &mut self
                                                    .history
                                                    .active_conversation_id,
                                                compress_state: &mut self.memory.compress_state,
                                                scratchpad: &self.stores.scratchpad_store
                                                    as &dyn newt_core::ScratchpadStore,
                                                step_ledger: self.stores.step_ledger
                                                    as &dyn newt_core::StepLedger,
                                                active_prompt_context: &mut self
                                                    .history
                                                    .active_prompt_context,
                                                mode_states: &self
                                                    .preferences
                                                    .conversation_mode_states,
                                                sink: Some(&*self.context.report_sink),
                                            };
                                            match resume_session_conversation(&mut ctx, &target) {
                                                Ok(banner) => {
                                                    self.history.turns_this_conversation = 0;
                                                    self.history.interrupted_objective = None;
                                                    // #1668: conversation
                                                    // boundary — reset to the
                                                    // invocation baseline, then
                                                    // apply THIS conversation's
                                                    // pin.
                                                    let url_changed = restore_preference_pin(
                                                        ConversationPreferenceSwitch {
                                                            store: Some(store),
                                                            conversation_id: &self
                                                                .history
                                                                .active_conversation_id,
                                                            baseline: &self
                                                                .preferences
                                                                .preference_baseline,
                                                            persona: self
                                                                .context
                                                                .active_persona
                                                                .as_ref(),
                                                            pending: &mut self
                                                                .preferences
                                                                .pending_preference_actions,
                                                            base_provider: &mut self
                                                                .preferences
                                                                .base_provider,
                                                            base_model: &mut self
                                                                .preferences
                                                                .base_model,
                                                            cfg: &self.env.cfg,
                                                            choice: &mut self.backend.choice,
                                                            inf_url: &mut self.backend.inf_url,
                                                            inf_model: &mut self.backend.inf_model,
                                                            inf_kind: &mut self.backend.inf_kind,
                                                            inf_key: &mut self.backend.inf_key,
                                                            inf_context_window: &mut self
                                                                .backend
                                                                .inf_context_window,
                                                            color: self.ui.color,
                                                            verbose: self.ui.verbose,
                                                        },
                                                    );
                                                    self.history.tabs.active_mut().pin_degraded =
                                                        url_changed.degraded.clone();
                                                    let url_changed = url_changed.url_changed;
                                                    if url_changed {
                                                        self.backend.dgx_rx = if self.ui.verbose {
                                                            dgx_probe::DgxTelemetry::try_connect(
                                                                &self.backend.inf_url,
                                                            )
                                                            .map(|d| d.into_sampler(2))
                                                        } else {
                                                            None
                                                        };
                                                    }
                                                    self.history.pending_clarification = match self
                                                        .history
                                                        .active_prompt_context
                                                        .as_ref()
                                                    {
                                                        Some(parent) => {
                                                            match rehydrate_pending_clarification(
                                                                store,
                                                                &self
                                                                    .history
                                                                    .active_conversation_id,
                                                                parent,
                                                            ) {
                                                                Ok(pending) => pending,
                                                                Err(e) => {
                                                                    return Err(anyhow::anyhow!(
                                                            "could not safely restore a pending clarification: {e}"
                                                        ));
                                                                }
                                                            }
                                                        }
                                                        None => None,
                                                    };
                                                    (self.ui.show_resume)(banner);
                                                    if let Some(pending) =
                                                        self.history.pending_clarification.as_ref()
                                                    {
                                                        print_newt(
                                                            &restored_clarification_notice(pending),
                                                            self.ui.color,
                                                            self.ui.verbose,
                                                        );
                                                    }
                                                }
                                                Err(e) => {
                                                    let _ = store.release(&target);
                                                    let _ = store.claim(&outgoing);
                                                    print_newt(
                                                        &format!("could not resume: {e}"),
                                                        self.ui.color,
                                                        self.ui.verbose,
                                                    );
                                                }
                                            }
                                        }
                                        Err(e) => print_newt(
                                            &format!("could not claim conversation: {e}"),
                                            self.ui.color,
                                            self.ui.verbose,
                                        ),
                                    }
                                }
                            }
                        }
                        Err(e) => {
                            print_newt(&format!("error: {e}"), self.ui.color, self.ui.verbose);
                        }
                    }
                }
                None => print_newt(EPHEMERAL_SESSION_NOTICE, self.ui.color, self.ui.verbose),
            }
            self.ui.surface.save_history();
            println!();
            return Ok(Some(Step::Prompt));
        }

        Ok(None)
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:06 EST | Date: 2026-12-27
