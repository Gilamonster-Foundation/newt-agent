//! One pass through the operator prompt, including queued work and wakeups.
use super::*;
impl Session<'_> {
    pub(in crate::chat) fn run(mut self) -> anyhow::Result<Option<String>> {
        let stop = run_until_exit(|| self.step());
        #[cfg(feature = "mesh")]
        self.stop_dock();
        // The CLI can start another session in this process. Leave its
        // launch environment intact even after an error in the prompt loop.
        newt_core::agentic::set_session_venv(None);
        let stop = stop?;
        if stop != Exit::Immediate {
            self.finish(stop)?;
        }
        if stop == Exit::TerminalFailure || !self.ui.interactive {
            return Ok(None);
        }
        // A fresh tab has an ID before its first saved prompt. Only offer an
        // exact ID that can be looked up in this workspace, even after /resume.
        let id = self.history.active_conversation_id;
        Ok(self
            .history
            .conversation_store
            .as_ref()
            .is_some_and(|store| store.exists(&id).unwrap_or(false))
            .then_some(id))
    }

    /// #4062: a plan that waits for a decision is asked about again once
    /// shepherding was turned on or off. A queued planner turn or member run
    /// goes first and ends in a question of its own.
    fn ask_again_about_a_waiting_plan(&mut self) -> anyhow::Result<()> {
        if !self.ui.interactive
            || self.plans.pending_plan_turn.is_some()
            || self.plans.pending_shepherd.is_some()
        {
            return Ok(());
        }
        let plan = newt_core::StepLedger::snapshot(self.stores.step_ledger);
        let Some(entry) = self
            .plans
            .waiting_plan
            .as_ref()
            .filter(|waiting| {
                waiting.asks_again(
                    newt_core::config::shepherd_setting(&self.env.cfg),
                    &self.history.active_conversation_id,
                    &plan,
                    &self.preferences.conversation_mode_states,
                    self.members.shepherd_host.is_some(),
                )
            })
            .map(|waiting| waiting.entry)
        else {
            return Ok(());
        };
        self.ask_about_plan(entry, &plan)
    }

    pub(super) fn print_plan(&self, plan: &newt_core::PlanSnapshot) {
        let cols = crossterm::terminal::size()
            .map(|(c, _)| c as usize)
            .unwrap_or(80)
            .max(20);
        let _ = newt_core::agentic::write_plan_checklist(
            &mut std::io::stdout(),
            plan,
            cols,
            self.env.workspace,
            self.ui.color,
        );
    }

    /// Show `plan` and ask about it at the top of the next step.
    pub(super) fn ask_about_plan(
        &mut self,
        entry: newt_core::agentic::PlanEntry,
        plan: &newt_core::PlanSnapshot,
    ) -> anyhow::Result<()> {
        // A posture or a revoked grant may have narrowed this since the plan
        // was first asked about, so it is worked out as a new turn would.
        let recalled = self.permissions.permission_state.recalled_caveats(
            self.permissions.cap.caveats(),
            self.permissions.cap.delegation().map(|d| d.caveats()),
        )?;
        let caveats = meet_persona_caveats(
            effective_caveats(&recalled, newt_policy::posture::active_posture().as_ref()),
            self.context.active_persona.as_ref(),
        );
        // Prompts may have passed since the steps were last on screen.
        self.print_plan(plan);
        self.plans.pending_reapproval = Some(AwaitingApproval { entry, caveats });
        Ok(())
    }

    fn step(&mut self) -> anyhow::Result<Step> {
        // Noted here, where every way of changing the mode has taken effect.
        if self.preferences.active_operating_mode != OperatingMode::Plan {
            self.preferences.mode_before_plan =
                super::plan_commands::mode_to_return_to(self.preferences.active_operating_mode);
        }
        #[cfg(feature = "mesh")]
        if self
            .tools
            .dock
            .as_ref()
            .is_some_and(|dock| dock.conversation != self.history.active_conversation_id)
        {
            self.stop_dock();
            print_newt(
                "Agent Mesh stopped on session change",
                self.ui.color,
                self.ui.verbose,
            );
        }
        self.stores
            .context_recorder
            .bind(&self.history.active_conversation_id);
        if self.tools.mcp.login_work_ready() && manage_mcp!(self, crate::mcp_manager::finish_logins)
        {
            return Ok(Step::Exit(Exit::Immediate));
        }
        if self.tools.devops.as_ref().is_some_and(|panes| {
            self.preferences.active_operating_mode != OperatingMode::DevOps
                || panes.conversation != self.history.active_conversation_id
        }) {
            self.tools.devops = None;
            if self.preferences.active_operating_mode == OperatingMode::DevOps {
                self.preferences.active_operating_mode = OperatingMode::Chat;
                newt_core::operating_mode::set_session_operating_mode(
                    self.preferences.active_operating_mode,
                );
            }
        }
        if let Some(panes) = &mut self.tools.devops {
            panes.check_watch_route(&self.backend.choice, &self.backend.inf_model);
        }
        if let Some(notice) = self.backend.window_discovery.update(
            &mut self.backend.choice,
            &mut self.backend.inf_context_window,
        ) {
            print_newt(&notice, self.ui.color, self.ui.verbose);
        }
        // #1709 integration: refresh the embedded git tool's `CommitAttribution`
        // from the LIVE inference model + the resolved identity before this
        // turn's ChatCtx is built, so whatever commit this turn might make is
        // attributed to the model actually driving it — a `/model` (or
        // `/backend`/loadout) switch since the last commit shows up here, not
        // the value captured at session boot. This is the latest practical
        // construction point: the tool is moved into ChatCtx for the turn
        // right after, and `GitTool::dispatch` (the commit boundary) has no
        // model parameter to read at commit time. The typed value owns all
        // rendering downstream; no caller formats attribution itself.
        if let Some(tool) = self.tools.session_git_tool.as_mut() {
            let mut ca = newt_core::attribution::CommitAttribution::from_identity(
                &self.backend.inf_model,
                &self.tools.session_identity,
            );
            // #1709 family: thread the resolved operator identity through the
            // typed value. `from_identity` keeps its ctor tool-less (config
            // `operator` only); the caller (this loop) applies the host-git
            // fallback for the NAME and supplies the real EMAIL here. The
            // email is real-or-None — never invented — so the finalizer emits
            // an operator `Co-authored-by:` only when one is actually known and
            // the operator is not the primary author.
            ca.operator_name = self.tools.session_operator_name.clone();
            ca.operator_email = self.tools.session_operator_email.clone();
            // #1707/#1709 semantic B: snapshot the pending multi-contributor
            // ledger into the envelope here — the latest practical point
            // before the turn that may commit. The ledger holds every model
            // that materially contributed since the last commit (a
            // `/model`/`/backend`/loadout switch ADDS a contributor); the
            // active model driving THIS turn is merged in by the finalizer
            // regardless, so this snapshot + the active-model merge credits
            // every contributor on the one commit. The ledger is cleared on
            // confirmed publication inside the tool loop. The next refresh
            // includes only later work plus conservative active-model credit
            // for native shell calls that may write after committing.
            ca.contributors = self
                .tools
                .attribution_ledger
                .borrow()
                .contributors()
                .to_vec();
            tool.attribution = Some(ca);
            tool.signer = newt_core::commit_signing::session_signer(
                &newt_core::AgentIdentity::resolve().unwrap_or_default(),
            );
            // #1709 family: reset the contributor-consumption cursor to 0. The
            // envelope above is a FRESH snapshot of the ledger taken at this
            // loop-top, so none of its contributors have been consumed yet by
            // a commit in THIS lifecycle. The cursor advances past credited
            // contributors at each confirmed commit boundary (inside the git
            // tool's `commit`/`amend`/`rebase` arms), so a second commit in
            // the same turn re-credits nobody from the first. Resetting here
            // means a new turn starts unconsumed even if the prior turn left
            // the cursor advanced (e.g. it committed but the end-of-turn
            // drain ran before this refresh).
            tool.contributors_consumed
                .store(0, std::sync::atomic::Ordering::Relaxed);
        }
        // #3503: every route here (startup, `/backends`, a persona) lands on
        // the same picker `/model` opens, with the same save choices.
        #[cfg(feature = "rich-tui")]
        if self.ui.interactive && self.backend.choice.take_model_offer() {
            if let Some(step) = self.model_panels(&["model"], false)? {
                return Ok(step);
            }
        }
        // #1668: the ONE preference-pin persistence site. Every operator
        // posture ACTION marked since the last pass — a successful
        // `/backends <name>` / `/model <name>` / `/backend <kind> <model>`, a
        // `/psyche` dial setter, a psyche-panel apply — is drained here, folded
        // into the operator baseline, and merged PER AXIS into the active
        // conversation's stored pin. Draining at the top of the iteration
        // catches every command path uniformly, including the psyche panel's
        // early `continue`, and runs before the next prompt is drawn.
        //
        // Action-scoped on purpose (2026-08-13 review, findings 1/2/3/7): the
        // old per-turn snapshot of session globals could not tell an operator
        // choice from a persona's route or an applied pin's residue, so it
        // recorded "what was ambient when a turn last saved" while claiming to
        // record "what the operator pinned for this conversation".
        if let Err(warning) = persist_preference_actions(
            self.history.conversation_store.as_ref(),
            &self.history.active_conversation_id,
            &mut self.preferences.pending_preference_actions,
            &mut self.preferences.base_provider,
            &mut self.preferences.base_model,
        ) {
            print_newt(
                &format!("warning: {warning}"),
                self.ui.color,
                self.ui.verbose,
            );
        }
        // #1669 PR-A: the ACTIVE tab always names the conversation the session
        // actually holds. Conversation identity changes down many paths —
        // `/resume`, `/new`, persona rotation, roadmap navigation — and each is
        // a conversation switch, not a tab switch: the tab keeps its SessionId
        // and simply comes to hold a different conversation.
        //
        // Reconciled once here rather than at each of those sites, because that
        // enumeration is exactly what #1691 records going stale. A tab switch
        // sets both consistently, so this is a no-op on that path.
        if self.history.tabs.active().conversation_id() != self.history.active_conversation_id {
            // The uniqueness invariant, asserted where it could break: every
            // path that SELECTS a conversation routes through
            // `adopt_conversation` first, so by the time we get here no other
            // tab can already hold this id. If one does, a new selection path
            // was added without going through the seam — which is the bug this
            // catches, rather than silently pointing two tabs at one row.
            debug_assert!(
                self.history
                    .tabs
                    .find_by_conversation(&self.history.active_conversation_id)
                    .is_none_or(|i| i == self.history.tabs.active_index()),
                "two tabs would hold the same conversation: a conversation-selection \
         path bypassed tab_switch::adopt_conversation"
            );
            self.history
                .tabs
                .active_mut()
                .hold_conversation(&self.history.active_conversation_id);
        }
        // The input surface can panic (assertion `fd != -1`) when the terminal
        // file descriptor becomes invalid — most commonly from file-descriptor
        // exhaustion after spawning many subprocesses (e.g., `cargo test`
        // with multiple compile workers). Without this guard the panic
        // propagates through a non-unwindable tokio boundary and the process
        // aborts with no useful message.
        //
        // `catch_unwind` catches the panic before it reaches that boundary and
        // converts it into a clean exit. `AssertUnwindSafe` is safe here:
        // the surface's editor state may be inconsistent after a panic, but we
        // immediately `break` out of the loop and drop it rather than
        // continuing to use it.
        // Layer 2: probe for EMFILE before the surface tries to open /dev/tty.
        // Catching the panic (Layer 3 / PR #184) remains as a last resort, but
        // this check fires first and gives a cleaner message when the fd table
        // is already full before reading even starts.
        // #3370: run the members of an approved plan here, in place of reading
        // input. A stopped step leaves the planner one bounded turn.
        // Carry both the approved worktree base and the approved seat routes
        // through launch. The child checks its destination before inference.
        // #3370: `/flock shepherd on|off` changed what approving the unanswered
        // plan does, so its question is asked again here, before any input.
        // #4062: so does changing it at the prompt, however it was changed.
        self.ask_again_about_a_waiting_plan()?;
        if let Some(awaiting) = self.plans.pending_reapproval.take() {
            let ledger_now = newt_core::StepLedger::snapshot(self.stores.step_ledger);
            let ledger_plan = newt_core::plan_block(self.stores.step_ledger);
            let mut gate = crate::permissions::QuestionGate(self.ui.ask_surface);
            ask_plan_approval!(
                self,
                self.ui
                    .interactive
                    .then_some(&mut gate as &mut dyn newt_policy::permissions::PermissionGate),
                awaiting.entry,
                &ledger_now,
                ledger_plan.as_deref(),
                false,
                || awaiting.caveats.clone(),
            );
            // No turn follows to save what the answer changed.
            let plan = newt_core::StepLedger::snapshot(self.stores.step_ledger);
            let id = &self.history.active_conversation_id;
            if let Some(store) = self
                .history
                .conversation_store
                .as_ref()
                .filter(|store| plan != ledger_now && store.exists(id).unwrap_or(false))
            {
                if let Err(error) = store.update_plan_snapshot(id, &plan) {
                    print_newt(
                        &format!("Could not save the plan: {error:#}"),
                        self.ui.color,
                        self.ui.verbose,
                    );
                }
            }
            println!();
            return Ok(Step::Prompt);
        }
        if let Some(start) = self.plans.pending_shepherd.take() {
            let (roles, problems, routes) = *start.seated;
            let crate::shepherd_run::ApprovedCheckout {
                host,
                anchor,
                start: commit,
                plan: approved_plan,
                scoped,
                ..
            } = start.checkout;
            // The host retains landing checks and the last task worktree across
            // attempts. A new plan for this repository uses those same records.
            let host = self
                .plans
                .last_member_host
                .take()
                .filter(|last| last.root() == host.root())
                .unwrap_or(host);
            self.plans.last_member_host = Some(host.clone());
            let run_cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            // The surface treats the run as a turn: Esc and Ctrl-C trip
            // `run_cancel`, which the run relays to every member as a stop.
            self.ui.surface.turn_started(run_cancel.clone());
            for problem in problems {
                print_newt(
                    &format!("shepherd role {problem}"),
                    self.ui.color,
                    self.ui.verbose,
                );
            }
            let tui = self.env.cfg.tui.clone().unwrap_or_default();
            let configured = newt_core::config::shepherd_setting(&self.env.cfg);
            // A finished member's log goes where every retained output of
            // this session goes, and its line says how to open it.
            #[cfg(feature = "live-spill")]
            let keep_log = |log: &str| {
                use newt_core::agentic::CompletedSpillRenderer as _;
                self.stores
                    .completed_spills
                    .retain(log)
                    .map(|id| self.stores.completed_spills.recovery_hint(&id))
            };
            // Without the retained-output feature there is nowhere to keep it.
            #[cfg(not(feature = "live-spill"))]
            let keep_log = |_: &str| None::<String>;
            let deps = crate::shepherd_run::ShepherdDeps {
                recording: self.stores.context_recorder.active(),
                approved_plan,
                scoped,
                retain: Some(&keep_log),
                host: std::sync::Arc::clone(&host),
                start_commit: Some(commit),
                roles,
                role_dir: newt_core::Config::user_config_dir().map(|dir| dir.join("personas")),
                roster: &self.members.roster,
                ledger: self.stores.step_ledger,
                attempts: tui.shepherd_attempts,
                cancel: &run_cancel,
                trials: newt_core::agentic::shepherd::trials_path(),
                // Re-read the session override before each step, so turning
                // the setting off stops the run at the next step boundary.
                checks_approved: start.checks_approved,
                base: start.base.clone(),
                task_worktree: tui.shepherd_worktree,
                // Each seat's member starts on its own backend, or on what
                // the session runs now.
                routes,
                still_on: Box::new(move || {
                    configured.live() != newt_core::config::ShepherdSetting::Off
                }),
            };
            let mut end = tokio::task::block_in_place(|| {
                self.env.rt.block_on(crate::shepherd_run::drive(
                    deps,
                    &start.caveats,
                    &mut |line| {
                        print_newt(&line, self.ui.color, self.ui.verbose);
                    },
                ))
            });
            self.ui.surface.turn_ended();
            print_newt(&end.notice, self.ui.color, self.ui.verbose);
            // A run that landed every step leaves a worktree on its branch:
            // the one the publication brokers key on.
            if let Some((path, branch)) = &end.task_worktree {
                self.env.worktree_session.record_shepherd_worktree(
                    path,
                    branch,
                    std::path::Path::new(&host.root()),
                );
                if let Some(draft) = host.publication(branch) {
                    if let Some(then) = &mut end.then {
                        if self.env.authority.ocap_disabled() {
                            then.push_str(
                                "\nIf opening a PR for this revision, use this prepared body:\n\n",
                            );
                            then.push_str(&draft.body);
                        } else {
                            then.push_str(" If opening a PR, use `gh pr create --title '<title>' --fill` in the task worktree. The harness has prepared the body from the committed diff and recorded checks.");
                        }
                    }
                    self.env
                        .worktree_session
                        .record_shepherd_draft(path, branch, draft);
                }
            }
            match end.consult {
                // A step stopped: the planner is handed one bounded turn and
                // stays read-only until a revised plan is approved.
                Some(text) => {
                    self.preferences
                        .conversation_mode_states
                        .set_stopped_run(Some(crate::shepherd_run::Stopped {
                            tip: end.tip,
                            checkout: Some((host.root(), anchor)),
                            corrected: false,
                        }));
                    self.plans.pending_plan_turn = Some(PendingPlanTurn {
                        text,
                        parent: start.parent,
                        kind: PlanTurnKind::ShepherdReturn,
                    });
                }
                // Every step landed. The planner is asked nothing: the ledger
                // it sees at its next turn shows where each step landed. What
                // approval owed is paid now: the clamp lifts, and `/mode
                // plan` gives way to dev.
                None => {
                    // With every scoped step done, the main session waits
                    // for the operator unless more work was approved.
                    self.plans.pending_plan_turn = finish_run(
                        &self.preferences.conversation_mode_states,
                        end.then,
                        start.parent,
                    );
                    if start.entry == newt_core::agentic::PlanEntry::OperatorSelected {
                        newt_core::operating_mode::set_session_operating_mode(OperatingMode::Dev);
                        self.preferences.active_operating_mode = OperatingMode::Dev;
                        print_newt("switched to /mode dev.", self.ui.color, self.ui.verbose);
                    }
                }
            }
        }
        let (outcome, model_input_origin) = self.read_prompt()?;
        match outcome {
            // #1669 16.3: a keyboard tab motion (`gt`/`gT`/`{count}gt`). The
            // terminal recognised the gesture; the session owns the tabs, so
            // it lands here and goes through the SAME dispatch `/tab` uses.
            //
            // The surface refusal is re-checked rather than assumed: the keys
            // only exist on the rich surface, but an ephemeral session has no
            // store to switch within, and that is a runtime fact.
            ReadOutcome::Tab(action) => {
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
                    (None, Some(store)) => {
                        apply_tab!(self, action, store);
                    }
                }
                println!();
                Ok(Step::Prompt)
            }

            ReadOutcome::Line(line) => self.handle_line(&line, model_input_origin),
            // No line was read. Check for a queued task at the next boundary.
            ReadOutcome::Wake => Ok(Step::Prompt),
            ReadOutcome::Interrupted | ReadOutcome::Eof => Ok(Step::Exit(Exit::Clean)),
            ReadOutcome::EndAndQuit => Ok(Step::Exit(Exit::EndConversation)),
            ReadOutcome::Fatal(msg) => {
                eprintln!("{msg}");
                Ok(Step::Exit(Exit::TerminalFailure))
            }
        }
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 22:44 EST | Date: 2026-12-27
