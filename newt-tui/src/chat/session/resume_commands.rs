//! Resume a conversation with its state.
use super::*;

impl Session<'_> {
    pub(super) fn resume(&mut self, command: Command<'_>) -> CommandResult {
        let task = command.task;
        // #1030: `/resume` — find and reopen a past conversation,
        // listed by liveness and searchable. Bare = browse; <query> =
        // FTS5 search (or an id/prefix to open directly); <n> = pick
        // the n-th row from the last listing. Reopening is claim-guarded
        // so a conversation a live newt already holds is refused.
        // `/recall` is here too: it retired into `/resume find`
        // (#2009 PR6) and `parse_resume_command` reads it as that,
        // so the retired verb runs the replacement's code rather
        // than a second copy of it — one arm, two doors.
        if command.body == "resume"
            || command.body.starts_with("resume ")
            || command.body == "recall"
            || command.body.starts_with("recall ")
        {
            match self.history.conversation_store.as_ref() {
                Some(store) => {
                    let target: Option<String> = match parse_resume_command(task) {
                        ResumeCommand::Browse => {
                            match resume_browse_message(store, &self.history.active_conversation_id)
                            {
                                Ok((msg, ids)) => {
                                    self.history.last_resume_listing = ids;
                                    print_newt(&msg, self.ui.color, self.ui.verbose);
                                }
                                Err(e) => {
                                    print_newt(
                                        &format!("error: {e}"),
                                        self.ui.color,
                                        self.ui.verbose,
                                    );
                                }
                            }
                            None
                        }
                        // #2009 PR6: the read-only half —
                        // `/resume find` and the retired `/recall`
                        // it absorbed. It SHOWS and returns None,
                        // so nothing is reopened; the same
                        // renderers `/recall` used, unchanged.
                        ResumeCommand::Find(query) => {
                            let rendered = if query.is_empty() {
                                recall_browse_message(store)
                            } else {
                                recall_search_message(store, &query)
                            };
                            match rendered {
                                Ok(msg) => print_newt(&msg, self.ui.color, self.ui.verbose),
                                Err(e) => {
                                    print_newt(
                                        &format!("error: {e}"),
                                        self.ui.color,
                                        self.ui.verbose,
                                    );
                                }
                            }
                            None
                        }
                        ResumeCommand::Select(n) => {
                            match n
                                .checked_sub(1)
                                .and_then(|i| self.history.last_resume_listing.get(i))
                            {
                                Some(id) => Some(id.clone()),
                                None => {
                                    print_newt(
                                        "no such row — run /resume to list, then /resume <n>",
                                        self.ui.color,
                                        self.ui.verbose,
                                    );
                                    None
                                }
                            }
                        }
                        ResumeCommand::Query(token) => {
                            // #1030/#1671: the SAME consolidated
                            // resolver startup `--resume <name>`
                            // uses — id/prefix, then title (exact,
                            // unique substring), then ambiguity,
                            // then FTS as the listing fallback.
                            match crate::resolve_resume_target(&store.list()?, &token) {
                                crate::ResumeNameResolve::Resolved(id) => Some(id),
                                crate::ResumeNameResolve::Ambiguous(cands) => {
                                    match resume_ambiguous_message(
                                        store,
                                        &token,
                                        &cands,
                                        &self.history.active_conversation_id,
                                    ) {
                                        Ok((msg, ids)) => {
                                            self.history.last_resume_listing = ids;
                                            print_newt(&msg, self.ui.color, self.ui.verbose);
                                        }
                                        Err(e) => print_newt(
                                            &format!("error: {e}"),
                                            self.ui.color,
                                            self.ui.verbose,
                                        ),
                                    }
                                    None
                                }
                                crate::ResumeNameResolve::NotFound => {
                                    match resume_search_message(
                                        store,
                                        &token,
                                        &self.history.active_conversation_id,
                                    ) {
                                        Ok((msg, ids)) => {
                                            self.history.last_resume_listing = ids;
                                            print_newt(&msg, self.ui.color, self.ui.verbose);
                                        }
                                        Err(e) => print_newt(
                                            &format!("error: {e}"),
                                            self.ui.color,
                                            self.ui.verbose,
                                        ),
                                    }
                                    None
                                }
                            }
                        }
                    };
                    if let Some(id) = target {
                        // #1669 PR-A blocker 2: ask the ONE
                        // tab-aware adoption seam first. It decides
                        // whether this conversation is already open
                        // in another tab — in which case that tab
                        // is ACTIVATED rather than a second tab
                        // being pointed at the same row.
                        //
                        // The two verbs stay distinct: activation
                        // is baseline reset ⊕ the target's pin and
                        // is history-independent; resume (below) is
                        // a sparse overlay over live state.
                        let adopted = {
                            let mut tab_ctx = tab_ctx!(self, store);
                            crate::tab_switch::adopt_conversation(
                                &mut tab_ctx,
                                &mut self.history.tabs,
                                &id,
                            )
                        };
                        let handled = match adopted {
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
                                outcome,
                            }) => {
                                print_newt(
                                    &format!(
                                        "tab {} — already open there, switched to it",
                                        index + 1
                                    ),
                                    self.ui.color,
                                    self.ui.verbose,
                                );
                                // P1: `!pin` must be visible here
                                // too — never discovered later by a
                                // surprise turn refusal.
                                if let Some(d) = &outcome.degraded {
                                    print_newt(
                                        &format!(
                                            "{} — turns are refused on this tab \
                                     until the pin is in force (`/tab retry`)",
                                            d.summary()
                                        ),
                                        self.ui.color,
                                        self.ui.verbose,
                                    );
                                }
                                if outcome.url_changed && self.ui.verbose {
                                    self.backend.dgx_rx =
                                        dgx_probe::DgxTelemetry::try_connect(&self.backend.inf_url)
                                            .map(|d| d.into_sampler(2));
                                }
                                true
                            }
                            Ok(crate::tab_switch::Adopted::AlreadyHere) => false,
                            Ok(crate::tab_switch::Adopted::ProceedInActiveTab) => false,
                        };
                        if handled {
                            // The seam did the work.
                        } else if id == self.history.active_conversation_id {
                            // #1030: resuming the CURRENT conversation is a
                            // no-op — short-circuit so we never release +
                            // (fail to) re-acquire our own claim, nor reset
                            // this session's turn count (which would suppress
                            // its close-time note extraction).
                            print_newt(
                                "already in this conversation.",
                                self.ui.color,
                                self.ui.verbose,
                            );
                        } else {
                            // Claim-guard: refuse to reopen a conversation a
                            // DIFFERENT live newt holds (that would mix turns).
                            match store.claim(&id) {
                                Ok(newt_core::ClaimOutcome::HeldBy { host, pid }) => {
                                    print_newt(
                                        &format!(
                                            "conversation {} is open in another {agent} \
                                 (pid {pid} on {host}) — /resume a different one",
                                            short_conversation_id(&id),
                                            agent = newt_core::build_info::agent_name()
                                        ),
                                        self.ui.color,
                                        self.ui.verbose,
                                    );
                                }
                                Ok(newt_core::ClaimOutcome::Claimed) => {
                                    let outgoing = self.history.active_conversation_id.clone();
                                    if outgoing != id {
                                        let _ = store.release(&outgoing);
                                    }
                                    let mut resume_ctx = ConversationCommandContext {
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
                                        mode_states: &self.preferences.conversation_mode_states,
                                        sink: Some(&*self.context.report_sink),
                                    };
                                    match resume_session_conversation(&mut resume_ctx, &id) {
                                        Ok(banner) => {
                                            self.history.turns_this_conversation = 0;
                                            self.history.interrupted_objective = None;
                                            // #1668: conversation boundary —
                                            // reset to the invocation
                                            // baseline, then apply THIS
                                            // conversation's pin.
                                            let pin_restore = restore_preference_pin(
                                                ConversationPreferenceSwitch {
                                                    store: Some(store),
                                                    conversation_id: &self
                                                        .history
                                                        .active_conversation_id,
                                                    baseline: &self.preferences.preference_baseline,
                                                    persona: self.context.active_persona.as_ref(),
                                                    pending: &mut self
                                                        .preferences
                                                        .pending_preference_actions,
                                                    base_provider: &mut self
                                                        .preferences
                                                        .base_provider,
                                                    base_model: &mut self.preferences.base_model,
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
                                                pin_restore.degraded;
                                            if pin_restore.url_changed {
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
                                                        &self.history.active_conversation_id,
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
                                            // Restore failed — undo the swap: hand
                                            // `id` back and re-claim the outgoing.
                                            let _ = store.release(&id);
                                            if outgoing != id {
                                                let _ = store.claim(&outgoing);
                                            }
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
