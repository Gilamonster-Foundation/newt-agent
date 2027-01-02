//! Resume a conversation and claim it before announcing it or applying its preferences.

use super::*;

impl Launch<'_> {
    pub(in crate::chat) fn restore(
        &self,
        state: Restore<'_, '_>,
        session_start: SessionStart,
        conversation_store: Option<newt_core::ConversationStore>,
        mut active_conversation_id: String,
        adoption_request: Option<String>,
    ) -> anyhow::Result<(History, Option<crate::resume_preview::Notice>)> {
        let Self {
            cfg,
            workspace,
            color,
            verbose,
            ..
        } = *self;
        let Restore {
            context,
            preferences,
            backend,
            memory,
            stores,
            worktree_session,
            smart_sessions,
            lifecycle_session,
        } = state;
        let ephemeral_session = session_start == SessionStart::Ephemeral;
        let scratchpad_store = &stores.scratchpad_store;
        let step_ledger = stores.step_ledger;

        // 17.7: `/new` opts the SESSION out of auto-resume. Every auto-resume
        // consult goes through `should_auto_resume`, so an explicit /new is
        // never undone — today the only resume point is the startup block
        // below (necessarily before any /new), and the flag keeps that
        // invariant load-bearing if a later refresh point is ever added.
        let mut session_opted_fresh = false;

        // 19.4 (#248): close-time note extraction. The flag is resolved once at
        // session start (like the nudge interval); the counter tracks turns
        // completed in THIS session for the active conversation — a resumed
        // conversation with zero new turns reads as 0 and skips extraction.
        let turns_this_conversation: usize = 0;
        // #1030: the ids from the most recent `/resume` listing, so `/resume <n>`
        // selects by the number the user just saw. Rebuilt on every browse/search.
        let last_resume_listing: Vec<String> = Vec::new();
        // #1030: the roadmap this session is authoring/viewing (via /roadmap new|use);
        // /roadmap add and /tree operate on it. None until one is created or selected.
        let active_roadmap_id: Option<String> = None;
        // The most recently submitted receipt in the active conversation. Restore
        // rehydrates this metadata for addressability only; it never queues the
        // prompt for execution. An outstanding clarification is separately
        // reconstructed from this receipt's durable lineage below.
        let mut active_prompt_context: Option<newt_core::TurnPromptContext> = None;
        let recorded_dispositions = RecordedDispositions::new();
        // bug/steering-regressions iteration #2: when an agentic turn ends at the
        // round cap, its objective stays linkable — the next bare "continue"
        // re-enters that lineage instead of becoming a goal-less fresh prompt.
        let interrupted_objective: Option<newt_core::TurnPromptContext> = None;
        let mut pending_clarification: Option<PendingClarification> = None;
        // The last turn whose decisions were settled by model adjudication, kept
        // so `/settings permissions decisions reopen` can reopen one. An auto-authorized assumption is only
        // legitimate because it is cheaply reversible (#1749).
        let last_adjudicated: Option<PendingClarification> = None;

        // #1669 PR-A: the open tabs. Seeded with this session's first tab, whose
        // SessionId is the one minted above — so the startup tab IS the session
        // that already owns lifecycle events, not a second identity layered over
        // it. Later tabs mint their own; switching between them never mints.
        //
        // The per-tab locals (sidecar fields, input stash) stay locals while a tab
        // is ACTIVE and are stashed into `TabState` on deactivation, per the ADR's
        // staged switch. That keeps the hot path untouched: an active tab reads
        // plain locals exactly as before tabs existed.
        let tabs = crate::tabs::TabSet::new(lifecycle_session.clone(), &active_conversation_id);
        // Unsubmitted prompt text for the ACTIVE tab. PR-C threads this to the
        // rich input's type-ahead seam; in PR-A it is the stash slot the staged
        // switch reads and writes, so the switch contract is complete and
        // testable before any key binding exists to fill it.
        let tab_input_stash = String::new();

        // 17.7 session-start resume. Both arms go through the SAME restore
        // implementation `/conversation restore` uses — one restore path.
        //
        // #1668: whether this session ADOPTED an existing conversation at startup —
        // the precondition for applying that conversation's preference pin, which
        let mut startup_notice = None;
        if let Some(store) = conversation_store.as_ref() {
            let mut resume_ctx = ConversationCommandContext {
                cfg,
                store,
                persona_store: &context.persona_store,
                workspace,
                memory: &mut memory.manager,
                system: &mut context.system,
                active_persona: &mut context.active_persona,
                active_conversation_id: &mut active_conversation_id,
                compress_state: &mut memory.compress_state,
                scratchpad: scratchpad_store as &dyn newt_core::ScratchpadStore,
                step_ledger: step_ledger as &dyn newt_core::StepLedger,
                active_prompt_context: &mut active_prompt_context,
                mode_states: &preferences.conversation_mode_states,
                sink: Some(&*context.report_sink),
            };
            startup_notice = match &session_start {
                // NEWT_CONVERSATION_ID: an explicit override — errors are hard
                // (silently starting fresh would betray the operator's ask).
                SessionStart::ResumeExact(id) => {
                    Some(resume_exact_conversation(&mut resume_ctx, id)?)
                }
                // #1671 `--resume <name>`: the SAME consolidated resolver in-chat
                // `/resume <thing>` uses — id/prefix then title — then the SAME one
                // restore path as above. Errors stay hard, like every explicit
                // resume ask (startup has no listing to fall back to FTS against).
                SessionStart::ResumeNamed(name) => {
                    let id = match crate::resolve_resume_target(&store.list()?, name) {
                        crate::ResumeNameResolve::Resolved(id) => id,
                        crate::ResumeNameResolve::Ambiguous(many) => anyhow::bail!(
                            "\"{name}\" matches {} conversations — use an id: {}",
                            many.len(),
                            many.iter()
                                .map(|(id, title)| format!(
                                    "{} \"{}\"",
                                    crate::short_conversation_id(id),
                                    title
                                ))
                                .collect::<Vec<_>>()
                                .join(", ")
                        ),
                        crate::ResumeNameResolve::NotFound => anyhow::bail!(
                            "No conversation matches {name:?} in this workspace. \
                             If you changed Git branches, resume on the branch where you started. \
                             Run {agent} and use /resume to browse this workspace.",
                            agent = newt_core::build_info::agent_name()
                        ),
                    };
                    Some(resume_exact_conversation(&mut resume_ctx, &id)?)
                }
                // [conversations] resume = true: latest by §6 activity tick.
                // Failure here degrades to a fresh conversation with a warning
                // — a corrupt record must not lock the user out of their TUI.
                SessionStart::ResumeLatest => {
                    if should_auto_resume(&session_start, session_opted_fresh) {
                        match auto_resume_latest(&mut resume_ctx) {
                            Ok(notice) => notice,
                            Err(e) => {
                                print_newt(
                                    &format!("warning: auto-resume failed ({e}) — starting fresh"),
                                    color,
                                    verbose,
                                );
                                None
                            }
                        }
                    } else {
                        None
                    }
                }
                SessionStart::Ephemeral | SessionStart::Fresh => None,
            };
            if let Some(parent) = active_prompt_context.as_ref() {
                if let Some(pending) =
                    rehydrate_pending_clarification(store, &active_conversation_id, parent)?
                {
                    print_newt(&restored_clarification_notice(&pending), color, verbose);
                    pending_clarification = Some(pending);
                }
            }
        }

        // #1030: become the live owner of the active conversation. With
        // fresh-on-launch (the default) this id is brand-new so the claim is
        // granted; only a NEWT_CONVERSATION_ID / `resume = true` opt-in can point at
        // a conversation another live newt already holds — we refuse to attach (that
        // is the turn-interleaving bug) and start a fresh conversation instead.
        // #1668 (review finding 6): whether the claim was REFUSED — the session
        // then runs a fresh replacement conversation, so the held conversation's
        // preference pin must be neither applied nor captured.
        let resumed_at_start = startup_notice.is_some();
        let mut claim_refused = false;
        if let Some(store) = conversation_store.as_ref() {
            match store.claim(&active_conversation_id) {
                Ok(newt_core::ClaimOutcome::Claimed) => {}
                Ok(newt_core::ClaimOutcome::HeldBy { host, pid }) => {
                    anyhow::ensure!(
                        adoption_request.is_none(),
                        "cannot adopt a conversation held by another session"
                    );
                    claim_refused = true;
                    startup_notice = None;
                    print_newt(
                        &format!(
                            "that conversation is open in another {agent} (pid {pid} on {host}) — \
                         starting a fresh one instead (/resume to pick another)",
                            agent = newt_core::build_info::agent_name()
                        ),
                        color,
                        verbose,
                    );
                    let mut reset_ctx = ConversationResetContext {
                        cfg,
                        memory: &mut memory.manager,
                        system: &mut context.system,
                        conversation_id: &mut active_conversation_id,
                        mode_states: &preferences.conversation_mode_states,
                        sink: Some(&*context.report_sink),
                    };
                    handle_new_conversation(
                        workspace,
                        context.active_persona.as_ref(),
                        &mut reset_ctx,
                        &mut memory.compress_state,
                        &mut session_opted_fresh,
                        &mut ConversationScopedState {
                            scratchpad: scratchpad_store,
                            step_ledger,
                            active_prompt_context: &mut active_prompt_context,
                        },
                    );
                    active_prompt_context = None;
                    pending_clarification = None;
                    {
                        use newt_core::ScratchpadStore;
                        scratchpad_store.clear();
                        worktree_session.lift();
                    }
                    {
                        use newt_core::StepLedger;
                        step_ledger.clear();
                    }
                    let _ = store.claim(&active_conversation_id);
                }
                Err(e) if adoption_request.is_some() => {
                    return Err(
                        e.context("cannot claim the selected conversation for frame adoption")
                    )
                }
                Err(e) => print_newt(
                    &format!("warning: could not claim the conversation ({e})"),
                    color,
                    verbose,
                ),
            }
        }

        if adoption_request.is_some() {
            anyhow::ensure!(
                resumed_at_start && !claim_refused,
                "frame adoption requires a successfully resumed conversation"
            );
            let store = conversation_store.as_ref().ok_or_else(|| {
                anyhow::anyhow!("frame adoption requires a durable conversation store")
            })?;
            smart_sessions.adopt_selected(store, &active_conversation_id, memory.mem_budget)?;
            print_newt("Smart Harness will admit only the selected conversation as historical context; past execution remains unaccounted.", color, verbose);
        }

        // #1668: apply the resumed conversation's preference pin — AFTER the claim
        // guard above (review finding 6), so this runs only for the conversation
        // the session actually holds. A claim-refused resume dropped us onto a
        // fresh conversation instead: applying the held one's pin there would put
        // a conversation the operator never pinned on someone else's posture.
        // What changed outside the model's turns since it last looked: a resume
        // into a new session, and the operator's own `!` commands. Told to the
        // model once, on the next turn (`environment_change_note`).
        let resumed_untold = resumed_at_start && !claim_refused;
        let operator_commands_untold = 0usize;
        let startup_conversation = match (resumed_at_start, claim_refused) {
            (false, _) => StartupConversation::Fresh,
            (true, false) => StartupConversation::ResumedHeld,
            (true, true) => StartupConversation::ResumedRefused,
        };
        {
            let url_changed = apply_startup_preference_pin(
                startup_conversation,
                ConversationPreferenceSwitch {
                    store: conversation_store.as_ref(),
                    conversation_id: &active_conversation_id,
                    baseline: &preferences.preference_baseline,
                    persona: context.active_persona.as_ref(),
                    pending: &mut preferences.pending_preference_actions,
                    base_provider: &mut preferences.base_provider,
                    base_model: &mut preferences.base_model,
                    cfg,
                    choice: &mut backend.choice,
                    inf_url: &mut backend.inf_url,
                    inf_model: &mut backend.inf_model,
                    inf_kind: &mut backend.inf_kind,
                    inf_key: &mut backend.inf_key,
                    inf_context_window: &mut backend.inf_context_window,
                    color,
                    verbose,
                },
            );
            // Same re-probe discipline as every other backend switch (review
            // finding 5): a pin that repointed the endpoint must repoint the DGX
            // telemetry sampler too, or verbose `hw:` lines report the old box.
            if url_changed && verbose {
                backend.dgx_rx = dgx_probe::DgxTelemetry::try_connect(&backend.inf_url)
                    .map(|d| d.into_sampler(2));
            }
            // The capability identity is re-derived at the head of every inference
            // turn, so a pin-driven backend/model change needs nothing here.
        }
        Ok((
            History {
                ephemeral_session,
                conversation_store,
                active_conversation_id,
                turns_this_conversation,
                last_resume_listing,
                active_roadmap_id,
                last_adjudicated,
                pending_clarification,
                active_prompt_context,
                recorded_dispositions,
                interrupted_objective,
                session_opted_fresh,
                tabs,
                tab_input_stash,
                resumed_untold,
                operator_commands_untold,
            },
            startup_notice,
        ))
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:06 EST | Date: 2026-12-27
