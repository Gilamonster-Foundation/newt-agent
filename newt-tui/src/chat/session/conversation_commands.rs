//! Conversation rotation, naming and selection.
use super::*;

impl Session<'_> {
    pub(super) fn conversation(&mut self, command: Command<'_>) -> CommandResult {
        let task = command.task;
        // `/new` · `/restart` finalize the current conversation and
        // drop into a fresh one; `/new --keep [title]` SWITCHES to a
        // fresh one but leaves the outgoing OPEN and resumable
        // (#1030, #3571; it was `/start`). All stay in the session —
        // `/exit` · `/quit` · vi `:wq` leave. `/end` is a retired
        // pointer. The `end_reason`, the message, and (for --keep)
        // an optional pre-title are what differ.
        let (verb, verb_arg) = command
            .body
            .split_once(char::is_whitespace)
            .map_or((command.body, ""), |(v, a)| (v, a.trim()));
        let rotation = crate::rotation(verb, verb_arg);
        if let Some(rotation) = rotation {
            let reason = rotation.reason;
            let verb_arg = rotation.title;
            // #1030: `/new --keep` SWITCHES (leaves the outgoing conversation
            // OPEN), so it does NOT finalize — skip close-time note
            // extraction, which is a finalization action (running it on
            // a still-open conversation also double-extracts when it is
            // later /resumed and /ended). The finalizers (/new · /end ·
            // /restart) extract as before; 19.4: extraction runs BEFORE
            // the reset below wipes the history it reads, and failure
            // never blocks the reset.
            if rotation.finalizes() && self.tools.smart_config.is_none() {
                let close_complete = build_session_summarizer(
                    &self.memory.sum_cfg,
                    &self.env.cfg,
                    &self.backend.inf_url,
                    &self.backend.inf_model,
                    self.backend.inf_kind,
                    &self.backend.inf_key,
                    Some(self.memory.mem_budget),
                    self.ui.color,
                    self.backend.run_allowance.clone(),
                );
                if let Some(notice) = tokio::task::block_in_place(|| {
                    self.env.rt.block_on(run_close_extraction(
                        self.memory.extract_on_close,
                        self.history.ephemeral_session,
                        self.history.turns_this_conversation,
                        &mut self.memory.manager,
                        &close_complete,
                    ))
                }) {
                    print_newt(&notice, self.ui.color, self.ui.verbose);
                }
            }
            let outgoing_id = self.history.active_conversation_id.clone();
            // #1030: does the outgoing conversation have a durable
            // row (an accepted prompt receipt, a completed turn, or
            // an explicitly titled `/start`)? Prompt-only
            // conversations survive failed/cancelled inference and
            // remain resumable. Only an unrecorded or ephemeral
            // conversation has no row.
            let outgoing_durable = self
                .history
                .conversation_store
                .as_ref()
                .is_some_and(|store| store.exists(&outgoing_id).unwrap_or(false));
            if let Some(store) = self.history.conversation_store.as_ref() {
                // `/start` leaves the outgoing conversation OPEN so it
                // stays resumable via `/resume`; the finalizers mark it
                // ended (`end_reason`, shown as ✓ in `/resume`). Only
                // when durable content exists — a truly untouched
                // conversation has no row to resolve, while a
                // prompt-only conversation does.
                if rotation.finalizes() && outgoing_durable {
                    if let Err(e) = store.end_conversation(&outgoing_id, reason) {
                        print_newt(
                            &format!("warning: could not mark conversation ended: {e}"),
                            self.ui.color,
                            self.ui.verbose,
                        );
                    }
                }
                // #1030: hand the outgoing conversation back — this
                // process is no longer its live owner, so another newt
                // (or a later /resume) may take it.
                let _ = store.release(&outgoing_id);
            }
            self.history.turns_this_conversation = 0;
            let mut reset_ctx = ConversationResetContext {
                cfg: &self.env.cfg,
                memory: &mut self.memory.manager,
                system: &mut self.context.system,
                conversation_id: &mut self.history.active_conversation_id,
                mode_states: &self.preferences.conversation_mode_states,
                sink: Some(&*self.context.report_sink),
            };
            let started = handle_new_conversation(
                self.env.workspace,
                self.context.active_persona.as_ref(),
                &mut reset_ctx,
                &mut self.memory.compress_state,
                &mut self.history.session_opted_fresh,
                &mut ConversationScopedState {
                    scratchpad: &self.stores.scratchpad_store,
                    step_ledger: self.stores.step_ledger,
                    active_prompt_context: &mut self.history.active_prompt_context,
                },
            );
            self.history.active_prompt_context = None;
            self.history.pending_clarification = None;
            self.history.interrupted_objective = None;
            self.stores.ephemeral_artifact_store = session_artifact_store(
                self.history.ephemeral_session,
                &self.history.active_conversation_id,
            )?;
            // #1662: `/new` starts a new CONVERSATION, not a new
            // SESSION — the process, the tab, and the Herdr pane are
            // all unchanged — so it deliberately emits no lifecycle
            // event and does not touch ownership.
            //
            // An earlier revision of this PR re-anchored ownership
            // here to `active_conversation_id`. That put two
            // different kinds of identity in one field: startup
            // stamped a session id, `/new` stamped a conversation
            // id, and an observer had no way to tell which it held.
            // A pane that had adopted the session then saw later
            // events under an id it did not recognize. Ownership is
            // now set once at startup and never becomes stale
            // because it never changes.
            //
            // Conversation identity is tracked separately (the
            // store's `active_conversation_id`). If Herdr should one
            // day display it, that is a distinct field carrying a
            // distinct id — not a second meaning on this one.
            // #1030: pre-title a `/start <title>` conversation by
            // creating its (empty) record up front, so it appears in
            // `/resume` with that title immediately; the first turn
            // then appends rather than deriving a title. Then claim the
            // new conversation for THIS process (a brand-new id — the
            // claim is always granted).
            if let Some(store) = self.history.conversation_store.as_ref() {
                if reason == "keep" && !verb_arg.is_empty() {
                    let _ = store.create_with_id(
                        &self.history.active_conversation_id,
                        verb_arg,
                        self.context
                            .active_persona
                            .as_ref()
                            .map(|p| p.name.as_str()),
                    );
                }
                let _ = store.claim(&self.history.active_conversation_id);
            }
            // #1668: `/new` · `/clear` · `/end` · `/restart` ·
            // `/start` are conversation boundaries too — reset the
            // session posture to the invocation baseline so the
            // fresh conversation does not inherit the outgoing
            // one's pinned backend or dials (review finding 2). A
            // brand-new conversation has no pin, so this is the
            // reset half only.
            let pin_restore = restore_preference_pin(ConversationPreferenceSwitch {
                store: self.history.conversation_store.as_ref(),
                conversation_id: &self.history.active_conversation_id,
                baseline: &self.preferences.preference_baseline,
                persona: self.context.active_persona.as_ref(),
                pending: &mut self.preferences.pending_preference_actions,
                base_provider: &mut self.preferences.base_provider,
                base_model: &mut self.preferences.base_model,
                cfg: &self.env.cfg,
                choice: &mut self.backend.choice,
                inf_url: &mut self.backend.inf_url,
                inf_model: &mut self.backend.inf_model,
                inf_kind: &mut self.backend.inf_kind,
                inf_key: &mut self.backend.inf_key,
                inf_context_window: &mut self.backend.inf_context_window,
                color: self.ui.color,
                verbose: self.ui.verbose,
            });
            // ADR blocker 4: a conversation switch that could not
            // establish the incoming pin leaves this tab degraded,
            // and the loop refuses turns until it is resolved.
            self.history.tabs.active_mut().pin_degraded = pin_restore.degraded;
            if pin_restore.url_changed {
                self.backend.dgx_rx = if self.ui.verbose {
                    dgx_probe::DgxTelemetry::try_connect(&self.backend.inf_url)
                        .map(|d| d.into_sampler(2))
                } else {
                    None
                };
            }
            // Step 26.4 (#583): drop scratchpad state so a fresh task
            // never inherits the previous conversation's variables.
            {
                use newt_core::ScratchpadStore;
                self.stores.scratchpad_store.clear();
                self.env.worktree_session.lift();
            }
            // Step 26.5.4 (#582): drop the semantic index + re-arm
            // indexing so the next task re-indexes (picks up edits).
            {
                use newt_core::SemanticIndex;
                self.indexes.semantic_index.clear();
                if let Some(warmup) = self.indexes.semantic_warmup.take() {
                    // Iteration #4: a stale-corpus embed must not
                    // keep burning cores into the fresh session.
                    warmup.handle.abort();
                    drop(warmup.job);
                }
            }
            self.indexes.semantic_indexed = false;
            // #1387: pins/exclusions and search cockpit state are
            // session-task scoped — clear with the index on /new.
            self.indexes.retrieval_steer.clear();
            self.indexes.index_status = newt_core::IndexStatus::default();
            self.indexes.last_search = None;
            self.indexes.nav_session.clear();
            // #1285: drop the where_is index too so /new re-derives it
            // (picks up file adds/removes on the next turn).
            self.indexes.where_is_index = None;
            if let Some(warmup) = self.indexes.nav_warmup.take() {
                warmup.abort();
            }
            self.indexes.nav_warmup = spawn_nav_warmup(
                &self.env.rt,
                self.env.workspace,
                &self.env.cfg,
                &self.indexes.index_status,
                newt_core::config::context_index_enabled(&self.env.cfg),
            );
            // Step 26.6a (#585): the experiential ledger is INTENTIONALLY
            // NOT cleared here — it is cross-task by design (a later task
            // reuses earlier lessons). It is dropped only at session end.
            // Step 26.6b (#586): the plan ledger IS cleared — it is
            // task-specific (a new task gets a fresh plan).
            {
                use newt_core::StepLedger;
                self.stores.step_ledger.clear();
            }
            let msg = close_out_message(reason, &started, outgoing_durable);
            print_newt(&msg, self.ui.color, self.ui.verbose);
            self.ui.surface.save_history();
            println!();
            // #1030: /end now finalizes-and-CONTINUES like /new and
            // /restart (it no longer exits the program) — /exit ·
            // /quit · vi :wq are the leave-the-session verbs.
            return Ok(Some(Step::Prompt));
        }
        // #1030: `/rename <title>` retitles the CURRENT conversation
        // so it is easy to find later in `/resume` (titles are what
        // `/resume` lists and searches). Renaming before the first
        // turn pre-titles an (empty) record so it shows up titled.
        // `/name <title>` is the ergonomic alias — same path, same
        // semantics (#1736). Keep `/rename` for backward compat.
        if verb == "rename" || verb == "name" {
            match self.history.conversation_store.as_ref() {
                Some(store) => {
                    let title = verb_arg.trim();
                    if title.is_empty() {
                        print_newt(
                            &format!("usage: /{verb} <new title>"),
                            self.ui.color,
                            self.ui.verbose,
                        );
                    } else {
                        // #1030: match on exists() so a transient store
                        // error (SQLITE_BUSY / NFS IO under concurrent-
                        // newt contention) can NEVER read as "absent" and
                        // route into create_with_id, whose INSERT OR
                        // REPLACE would destroy the live conversation and
                        // CASCADE-drop its turns. The save path guards the
                        // same hazard with `exists()?`.
                        match store.exists(&self.history.active_conversation_id) {
                            Ok(true) => {
                                match store.rename(&self.history.active_conversation_id, title) {
                                    Ok(()) => {
                                        // #2085 PR-E2: the id
                                        // travels, the title does
                                        // not. `/rename` and
                                        // `/name` are two routes.
                                        crate::event_receipt::conversation_titled(
                                            verb,
                                            &self.history.active_conversation_id,
                                            false,
                                        );
                                        print_newt(
                                            &format!("Renamed this conversation to \"{title}\"."),
                                            self.ui.color,
                                            self.ui.verbose,
                                        );
                                    }
                                    Err(e) => print_newt(
                                        &format!("could not rename: {e}"),
                                        self.ui.color,
                                        self.ui.verbose,
                                    ),
                                }
                            }
                            Ok(false) => match store.create_with_id(
                                &self.history.active_conversation_id,
                                title,
                                self.context
                                    .active_persona
                                    .as_ref()
                                    .map(|p| p.name.as_str()),
                            ) {
                                Ok(()) => {
                                    // The create arm is a DIFFERENT
                                    // fact — the row did not exist
                                    // — so it journals as `title`,
                                    // not `rename`.
                                    crate::event_receipt::conversation_titled(
                                        verb,
                                        &self.history.active_conversation_id,
                                        true,
                                    );
                                    print_newt(
                                        &format!("Titled this conversation \"{title}\"."),
                                        self.ui.color,
                                        self.ui.verbose,
                                    );
                                }
                                Err(e) => print_newt(
                                    &format!("could not title: {e}"),
                                    self.ui.color,
                                    self.ui.verbose,
                                ),
                            },
                            Err(e) => print_newt(
                                &format!("could not rename (store error: {e})"),
                                self.ui.color,
                                self.ui.verbose,
                            ),
                        }
                    }
                }
                None => print_newt(EPHEMERAL_SESSION_NOTICE, self.ui.color, self.ui.verbose),
            }
            self.ui.surface.save_history();
            println!();
            return Ok(Some(Step::Prompt));
        }
        // #2009 PR6b: ONE conversation-ops arm, two doors.
        // `/conversation <sub>` is retired into `/resume <sub>`;
        // both parse with the same parser and run the same handler,
        // so the fold cannot drift. `/resume` alone is BROWSE and is
        // handled further down — only the named subcommands come
        // here.
        if command.body == "conversation"
            || command.body.starts_with("conversation ")
            || crate::resume_conversation_subcommand(command.body)
        {
            let conversation_id_before = self.history.active_conversation_id.clone();
            // #1669 PR-A blocker 2: `/conversation restore` selects a
            // conversation, so it goes through the SAME adoption seam
            // `/resume` uses. Without this it could point a second tab
            // at a conversation another tab already holds.
            let restore_target = conversation_command_target(task);
            let adopted_elsewhere =
                match (&restore_target, self.history.conversation_store.as_ref()) {
                    (Some(target), Some(store)) => {
                        let adopted = {
                            let mut tab_ctx = tab_ctx!(self, store);
                            crate::tab_switch::adopt_conversation(
                                &mut tab_ctx,
                                &mut self.history.tabs,
                                target,
                            )
                        };
                        match adopted {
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
                                if let Some(d) = &outcome.degraded {
                                    print_newt(
                                        &format!(
                                            "{} — turns are refused on this tab until \
                                 the pin is in force (`/tab retry`)",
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
                            Ok(_) => false,
                        }
                    }
                    _ => false,
                };
            if adopted_elsewhere {
                self.ui.surface.save_history();
                println!();
                return Ok(Some(Step::Prompt));
            }
            match self.history.conversation_store.as_ref() {
                Some(store) => {
                    let mut conversation_ctx = ConversationCommandContext {
                        cfg: &self.env.cfg,
                        store,
                        persona_store: &self.context.persona_store,
                        workspace: self.env.workspace,
                        memory: &mut self.memory.manager,
                        system: &mut self.context.system,
                        active_persona: &mut self.context.active_persona,
                        active_conversation_id: &mut self.history.active_conversation_id,
                        compress_state: &mut self.memory.compress_state,
                        scratchpad: &self.stores.scratchpad_store
                            as &dyn newt_core::ScratchpadStore,
                        step_ledger: self.stores.step_ledger as &dyn newt_core::StepLedger,
                        active_prompt_context: &mut self.history.active_prompt_context,
                        mode_states: &self.preferences.conversation_mode_states,
                        sink: Some(&*self.context.report_sink),
                    };
                    match crate::conversation_op_plan(task) {
                        // A retired MUTATOR redirects and changes
                        // nothing — the rule `/thinking` set. A
                        // retired READ still reads (§3.3), which is
                        // why this is decided per subcommand and
                        // not per verb.
                        Ok(crate::ConversationOpPlan::Redirect(msg)) => {
                            print_newt(&msg, self.ui.color, self.ui.verbose);
                        }
                        // Every destructive op asks first, and names
                        // what is lost. Anything but `yes` deletes
                        // nothing; a surface that cannot ask (a
                        // pipe, EOF, Esc) declines rather than
                        // assuming consent.
                        Ok(crate::ConversationOpPlan::Confirm { prompt, id }) => {
                            let answered =
                                crate::confirm_conversation_delete(self.ui.ask_surface, &prompt);
                            if answered {
                                (self.ui.show_conversation)(handle_conversation_command(
                                    &format!("/conversation delete {id}"),
                                    &mut conversation_ctx,
                                ));
                            } else {
                                print_newt(
                                    "delete cancelled — nothing was removed",
                                    self.ui.color,
                                    self.ui.verbose,
                                );
                            }
                        }
                        Ok(crate::ConversationOpPlan::Run) => {
                            (self.ui.show_conversation)(handle_conversation_command(
                                task,
                                &mut conversation_ctx,
                            ));
                        }
                        Err(e) => {
                            print_newt(&format!("error: {e}"), self.ui.color, self.ui.verbose);
                        }
                    }
                }
                None => print_newt(EPHEMERAL_SESSION_NOTICE, self.ui.color, self.ui.verbose),
            }
            if self.history.active_conversation_id != conversation_id_before {
                self.history.interrupted_objective = None;
                let store = self.history.conversation_store.as_ref().ok_or_else(|| {
                    anyhow::anyhow!("durable conversation restore lost its store")
                })?;
                // #1668: a conversation boundary (`/conversation
                // restore` AND `/conversation new`) — reset the
                // session to the invocation baseline, then apply
                // whatever THIS conversation pinned.
                let url_changed = restore_preference_pin(ConversationPreferenceSwitch {
                    store: Some(store),
                    conversation_id: &self.history.active_conversation_id,
                    baseline: &self.preferences.preference_baseline,
                    persona: self.context.active_persona.as_ref(),
                    pending: &mut self.preferences.pending_preference_actions,
                    base_provider: &mut self.preferences.base_provider,
                    base_model: &mut self.preferences.base_model,
                    cfg: &self.env.cfg,
                    choice: &mut self.backend.choice,
                    inf_url: &mut self.backend.inf_url,
                    inf_model: &mut self.backend.inf_model,
                    inf_kind: &mut self.backend.inf_kind,
                    inf_key: &mut self.backend.inf_key,
                    inf_context_window: &mut self.backend.inf_context_window,
                    color: self.ui.color,
                    verbose: self.ui.verbose,
                });
                self.history.tabs.active_mut().pin_degraded = url_changed.degraded.clone();
                let url_changed = url_changed.url_changed;
                if url_changed {
                    self.backend.dgx_rx = if self.ui.verbose {
                        dgx_probe::DgxTelemetry::try_connect(&self.backend.inf_url)
                            .map(|d| d.into_sampler(2))
                    } else {
                        None
                    };
                }
                self.history.pending_clarification =
                    match self.history.active_prompt_context.as_ref() {
                        Some(parent) => match rehydrate_pending_clarification(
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
                        },
                        None => None,
                    };
                if let Some(pending) = self.history.pending_clarification.as_ref() {
                    print_newt(
                        &restored_clarification_notice(pending),
                        self.ui.color,
                        self.ui.verbose,
                    );
                }
            }
            self.ui.surface.save_history();
            println!();
            return Ok(Some(Step::Prompt));
        }

        Ok(None)
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:06 EST | Date: 2026-12-27
