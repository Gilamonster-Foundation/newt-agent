//! Admit operator input, preserve the source of injected work and resolve clarification.
use super::*;

impl Session<'_> {
    pub(super) fn handle_line(
        &mut self,
        line: &str,
        mut model_input_origin: ModelInputOrigin,
    ) -> anyhow::Result<Step> {
        let task = operator_task(line);
        let pane_intent = newt_core::operating_mode::PaneIntent::for_pane(
            &task,
            self.tools.devops.as_ref().is_some_and(|p| p.driving),
        );
        if task.is_empty() {
            // An empty answer (Esc in the dialog) leaves the question
            // open and returns to chat. It used to put the same
            // dialog straight back: no way out but `/new`.
            if let Some(notice) =
                leave_pending_clarification(&mut self.history.pending_clarification)
            {
                print_newt(notice, self.ui.color, self.ui.verbose);
                println!();
            }
            return Ok(Step::Prompt);
        }
        // NOTE: `TurnStarted` is NOT emitted here. A non-empty line is
        // not yet a turn — it may still be intercepted as a `!shell`
        // escape, a `/command`, `exit`, or a help request below, and
        // none of those is a model turn (review req: Working must mean
        // a REAL inference turn). The emission lives in the final
        // model-input `else` branch, past every interception.
        model_input_origin = upgrade_origin_for_interrupted_objective(
            model_input_origin,
            &task,
            self.history.interrupted_objective.as_ref(),
            self.history.active_prompt_context.as_ref(),
        );
        let herd_owner = newt_core::agentic::flock::Owner::new(
            self.env.workspace,
            &self.history.active_conversation_id,
        )
        .ok();
        let herd_enabled = crate::herding::enabled(
            &newt_core::ExposureSettings::from(self.env.cfg.tool_exposure())
                .for_operating_mode(self.preferences.active_operating_mode),
            crate::settings_form::shepherding() == newt_core::config::ShepherdSetting::On,
            self.ui.terminal_owns_turn
                && model_input_origin.is_operator()
                && self.members.flock.is_some()
                && self.preferences.active_operating_mode != OperatingMode::Plan,
        );
        if model_input_origin.is_operator() {
            self.ui.surface.add_history(&task);
        }
        println!();
        // `! <cmd>` — human-only host shell-escape (interactive, inherited
        // stdio: prompts + browser SAML work). Intercepted before the
        // slash/chat paths; the model can never reach this. When disabled
        // via `[tui] allow_bang_escape = false`, the line is caught and
        // refused with a notice — never silently sent to the model.
        //
        // Detect + run from the RAW line, not `task`: `task` collapsed
        // each `\`+newline to a bare newline, but the shell should do its
        // own line-continuation, so a multi-line `! cmd \` joins into one
        // command (`$SHELL -c` sees the backslash-newline intact).
        let human_bang = if model_input_origin.is_operator() {
            bang_command(line.trim())
        } else {
            None
        };
        if let Some(rest) = human_bang {
            if self.env.bang_escape_enabled {
                self.history.operator_commands_untold += 1;
                if let Err(error) =
                    self.ui
                        .surface
                        .run_bang_escape(rest, self.ui.color, self.ui.verbose)
                {
                    print_newt(
                        &format!("! terminal handoff failed: {error}"),
                        self.ui.color,
                        self.ui.verbose,
                    );
                }
            } else {
                print_newt(
                    "! bang-escape is disabled ([tui] allow_bang_escape = false)",
                    self.ui.color,
                    self.ui.verbose,
                );
            }
            println!();
            return Ok(Step::Prompt);
        }
        let accepted;
        if model_input_origin.is_operator()
            && task.starts_with('/')
            && !line_answers_pending_clarification(
                &task,
                self.history.pending_clarification.is_some(),
            )
        {
            return self.slash_command(
                &task,
                pane_intent,
                model_input_origin.is_operator(),
                herd_owner,
                herd_enabled,
            );
        } else if model_input_origin.is_operator() && matches!(task.as_str(), "exit" | "quit") {
            return Ok(Step::Exit(Exit::Clean));
        } else if let Some(refusal) = crate::tab_switch::degraded_turn_refusal(
            self.history.tabs.active().pin_degraded.as_ref(),
        )
        .or_else(|| {
            // #3503: the same contract while no served model is chosen.
            let unserved = self.backend.choice.unserved.as_ref()?;
            Some(unserved.notice.clone())
        }) {
            // #1669 PR-A (item 5) — CONTRACT: while a tab's pinned
            // posture is not in force, the operator prompt is NOT
            // ACCEPTED. Nothing durable is written for it.
            //
            // Chosen over "accept durably, refuse inference" because the
            // prompt receipt chain is the conversation's authority
            // lineage: admitting a prompt that never ran would leave a
            // receipt whose ancestry, current-objective and clarification
            // state describe a turn that does not exist, and `/resume`
            // would later rehydrate it as real.
            //
            // Placed AFTER every slash and `!host` command has been
            // dispatched above, BEFORE `begin_model_prompt`, so the
            // recovery commands stay reachable: `/tab retry`,
            // `/backends`, `/psyche` and `/tab` all still work.
            print_newt(&refusal, self.ui.color, self.ui.verbose);
            println!();
            if matches!(model_input_origin, ModelInputOrigin::FlockTask { .. }) {
                self.members.flock_gate.yield_to_operator();
            }
            return Ok(Step::Prompt);
        } else {
            if FallbackSession::enter_conversation(
                &mut self.backend.fallback_session,
                &mut self.backend.parked_fallbacks,
                &self.history.active_conversation_id,
                &self.backend.choice,
            ) {
                self.backend.choice =
                    resolve_backend_choice(&self.env.cfg).map_err(anyhow::Error::msg)?;
                adopt_backend_choice(&mut self.backend.choice, None);
                publish_backend_route(
                    &self.backend.choice,
                    &mut self.backend.inf_url,
                    &mut self.backend.inf_model,
                    &mut self.backend.inf_kind,
                    &mut self.backend.inf_key,
                    &mut self.backend.inf_context_window,
                );
            }
            if let Some(lease) = self.backend.fallback_session.take() {
                let pinned = (self.backend.sovereign_route_pinned)()
                    || conversation_route_pinned(
                        self.preferences.base_provider.as_deref(),
                        self.preferences.base_model.as_deref(),
                        self.history.conversation_store.as_ref(),
                        &self.history.active_conversation_id,
                    );
                self.backend.fallback_session = lease.resume(
                    &mut self.backend.choice,
                    resolve_backend_choice(&self.env.cfg),
                    &self.env.cfg,
                    std::time::SystemTime::now(),
                    pinned,
                    |line| print_newt(&line, self.ui.color, self.ui.verbose),
                )?;
                publish_backend_route(
                    &self.backend.choice,
                    &mut self.backend.inf_url,
                    &mut self.backend.inf_model,
                    &mut self.backend.inf_kind,
                    &mut self.backend.inf_key,
                    &mut self.backend.inf_context_window,
                );
            }
            // Past every interception (`!shell`, `/command`, help,
            // `exit`): this line IS a model turn. Announce Working now
            // — and only now — so commands never flip the pane state.
            newt_core::lifecycle::emit(newt_core::lifecycle::LifecycleEvent::TurnStarted);
            {
                // Durable ingress is the FIRST operation in the final
                // model-input branch. It precedes hardware probes,
                // retrieval, inference, and every tool-capable path. Raw
                // bytes are the accepted surface line; model bytes are the
                // exact normalized `task` sent below.
                match begin_model_prompt(
                    PromptIngress {
                        durable: self.history.conversation_store.as_ref(),
                        ephemeral: &self.stores.ephemeral_prompt_store,
                    },
                    &self.history.active_conversation_id,
                    &conversation_title_from_task(&task),
                    self.context
                        .active_persona
                        .as_ref()
                        .map(|p| p.name.as_str()),
                    line.as_bytes(),
                    task.as_bytes(),
                    &model_input_origin,
                ) {
                    Ok(context) => {
                        // Receipt creation is the durable acceptance point.
                        // A fresh substantive operator ask supersedes the
                        // old capped objective here; a bare continuation was
                        // upgraded above and deliberately retains the link.
                        consume_interrupted_objective_for_accepted_prompt(
                            &mut self.history.interrupted_objective,
                            &model_input_origin,
                        );
                        // A3/W6: record the durable turn a web-injected prompt
                        // became — the additive, auditable "entered via web"
                        // proof (the receipt itself stays origin=operator, so
                        // no CHECK migration). Best-effort: a link failure must
                        // never abort a turn that was already durably minted.
                        if let (ModelInputOrigin::WebInjected { inbox_id }, Some(store)) = (
                            &model_input_origin,
                            self.history.conversation_store.as_ref(),
                        ) {
                            let _ = store.link_inbox_delivery(
                                inbox_id,
                                &context.submitted_prompt().id().to_string(),
                            );
                        }
                        self.history.active_prompt_context = Some(context);
                    }
                    Err(e) => {
                        self.history.active_prompt_context = None;
                        print_newt(
                            &format!("prompt not sent: prompt receipt creation failed ({e})"),
                            self.ui.color,
                            self.ui.verbose,
                        );
                        println!();
                        if matches!(model_input_origin, ModelInputOrigin::FlockTask { .. }) {
                            self.members.flock_gate.yield_to_operator();
                        }
                        return Ok(Step::Prompt);
                    }
                }
            }

            // Freeze one resolved binding for this accepted turn: its
            // guidance, dispatch caveats and grant clamp must agree.
            let turn_posture = newt_policy::posture::active_posture();

            // Prompt comprehension is deliberately after receipt
            // creation (so every manifest has a durable origin) and
            // before hardware discovery, retrieval, inference, or any
            // tool-capable path. A direct answer is resolved against
            // the pending manifest, not reclassified in isolation.
            let is_clarification_answer = matches!(
                &model_input_origin,
                ModelInputOrigin::OperatorContinuation { .. }
            );
            // #1260: disposition inference honors the operator's
            // `[intake]` lexicon overrides (built-in defaults when
            // unset) — the keyword lists and `?`-fallback are config,
            // not code.
            let intake_lexicon = self
                .env
                .cfg
                .intake
                .as_ref()
                .map(newt_core::IntakeConfig::to_lexicon)
                .unwrap_or_default();
            let (mut prompt_intake, turn_operating_mode) = comprehend_accepted_prompt(
                &model_input_origin,
                &task,
                self.history.pending_clarification.as_ref(),
                self.history.active_prompt_context.as_ref(),
                &mut self.history.recorded_dispositions,
                &intake_lexicon,
                |intake| {
                    // A model-selected Auto style is a one-shot
                    // instruction for the next action-shaped turn.
                    // Protected intake does not consume it; it remains
                    // pending until an Act turn or an explicit
                    // conversation/mode boundary clears it.
                    let plan_mode_active =
                        self.preferences.conversation_mode_states.plan.is_active();
                    let auto_selected = (self.preferences.active_operating_mode
                        == OperatingMode::Auto
                        && !plan_mode_active
                        && intake.disposition() == newt_core::agentic::PromptDisposition::Act)
                        .then(|| {
                            self.preferences
                                .conversation_mode_states
                                .auto
                                .take_for(&self.history.active_conversation_id)
                        })
                        .flatten();
                    let style = effective_operating_mode(
                        self.preferences.active_operating_mode,
                        intake,
                        plan_mode_active,
                        auto_selected,
                    );
                    let authority_mode = if plan_mode_active {
                        OperatingMode::Plan
                    } else {
                        self.preferences.active_operating_mode
                    };
                    (style, authority_mode)
                },
            );
            attribute_carried_plan_clamp(
                &mut prompt_intake,
                self.preferences.active_operating_mode,
                self.preferences.conversation_mode_states.plan.is_active(),
            );
            // #3834. A stopped step is already back with the planner.
            // Keep Plan authority and let the planner report the stop
            // without instructing it to submit the plan a second time.
            if !matches!(
                &model_input_origin,
                ModelInputOrigin::HarnessPlanApproval {
                    turn: HarnessPlanTurn::PlannerReturn,
                    ..
                }
            ) {
                announce_plan_handoff(
                    &mut prompt_intake,
                    self.members.shepherd_host.as_ref(),
                    &self.env.cfg,
                    &self.backend.choice,
                );
            }
            // Plan-before-act: the implementing turn an approval
            // seeded carries the operator's decision, so the
            // executor must not ask about the same plan again when
            // the model records it in the ledger. Any other origin
            // clears the flag.
            self.preferences
                .conversation_mode_states
                .plan
                .set_implementing_approved(implements_approved_plan(&model_input_origin));
            self.preferences
                .conversation_mode_states
                .plan
                .start_shepherd_turn(
                    self.members
                        .shepherd_host
                        .as_ref()
                        .map(|_| newt_core::config::ShepherdSetting::configured(&self.env.cfg)),
                );

            // #1749: the deterministic detector says a decision MIGHT
            // exist; one bounded, tool-less side call says whether the
            // operator delegated it. The harness owns the transition —
            // the model can only move Pending -> AuthorizedAssumption,
            // and every failure path leaves the candidate pending. This
            // runs before the manifest artifact so the durable record
            // reflects the locks, and before the Ask handoff so a
            // delegated decision never reaches the operator as a
            // question. Off headless: an assumption nobody reads is
            // indistinguishable from a silent guess.
            let adjudication_enabled = self
                .env
                .cfg
                .intake
                .as_ref()
                .map(|intake| {
                    intake
                        .adjudicate_decisions_enabled(newt_core::tty::LineCaps::detect().can_own())
                })
                .unwrap_or_else(|| newt_core::tty::LineCaps::detect().can_own());
            if adjudication_enabled
                && prompt_intake.disposition() == newt_core::agentic::PromptDisposition::Ask
                && !prompt_intake.adjudication_candidates().is_empty()
            {
                let adjudicator = crate::build_adjudicator(
                    &self.env.cfg,
                    &self.backend.inf_url,
                    &self.backend.inf_model,
                    self.backend.inf_kind,
                    &self.backend.inf_key,
                    Some(self.memory.mem_budget),
                    self.ui.color,
                );
                let (adjudicated, failure) = with_side_call_activity(
                    newt_core::tty::LineCaps::detect(),
                    SIDE_CALL_CHECKING,
                    self.ui.color,
                    || {
                        tokio::task::block_in_place(|| {
                            self.env
                                .rt
                                .block_on(newt_core::agentic::adjudicate_decisions(
                                    &prompt_intake,
                                    &adjudicator,
                                ))
                        })
                    },
                );
                prompt_intake = adjudicated;
                // A silent degrade is indistinguishable from a feature
                // that never ran. Say so, then fall through to the
                // ordinary clarification batch.
                if let Some(failure) = failure {
                    print_newt(failure.explain(), self.ui.color, self.ui.verbose);
                }
                for notice in prompt_intake.authorized_assumption_notices() {
                    print_newt(&notice, self.ui.color, self.ui.verbose);
                }
                if prompt_intake.authorized_assumption_count() > 0 {
                    println!();
                    self.history.last_adjudicated =
                        self.history.active_prompt_context.clone().map(|parent| {
                            PendingClarification {
                                parent: Box::new(parent),
                                intake: prompt_intake.clone(),
                            }
                        });
                }
            }

            // The manifest artifact deliberately contains only bounded
            // counts and digests. It is written before an Ask handoff
            // and before Act inference so a later compacted or resumed
            // session can audit why the harness chose its disposition.
            {
                let durable_artifact_store_owner =
                    self.history.conversation_store.as_ref().map(|store| {
                        newt_core::agentic::StoreArtifactStore::new(
                            store,
                            self.history.active_conversation_id.clone(),
                        )
                    });
                let artifact_source: Option<&dyn newt_core::agentic::ArtifactSource> =
                    durable_artifact_store_owner
                        .as_ref()
                        .map(|store| store as &dyn newt_core::agentic::ArtifactSource)
                        .or_else(|| {
                            self.stores
                                .ephemeral_artifact_store
                                .as_ref()
                                .map(|store| store as &dyn newt_core::agentic::ArtifactSource)
                        });
                let artifact_sink: Option<&dyn newt_core::agentic::PromptArtifactSink> =
                    durable_artifact_store_owner
                        .as_ref()
                        .map(|store| store as &dyn newt_core::agentic::PromptArtifactSink)
                        .or_else(|| {
                            self.stores
                                .ephemeral_artifact_store
                                .as_ref()
                                .map(|store| store as &dyn newt_core::agentic::PromptArtifactSink)
                        });
                if let (Some(turn), Some(sink)) =
                    (self.history.active_prompt_context.as_ref(), artifact_sink)
                {
                    let context =
                        newt_core::agentic::ArtifactReadContext::from_turn(turn, artifact_source);
                    if let Err(e) = newt_core::agentic::record_prompt_comprehension_manifest(
                        sink,
                        context,
                        &prompt_intake,
                    ) {
                        print_newt(
                            &format!(
                                "warning: could not record prompt-comprehension manifest: {e}"
                            ),
                            self.ui.color,
                            self.ui.verbose,
                        );
                    }
                }
            }

            if prompt_intake.disposition() == newt_core::agentic::PromptDisposition::Ask {
                let Some(parent) = self.history.active_prompt_context.clone() else {
                    print_newt(
                "prompt comprehension could not preserve the accepted receipt; no clarification was queued",
                self.ui.color,
                self.ui.verbose,
            );
                    println!();
                    return Ok(Step::Prompt);
                };
                // #2517 "confirm-then-lock": the reply carried no
                // explicit ordinal and read as neither a question nor
                // a discussion request — the two shapes a classifier
                // can actually help with (`Incomplete`/`OutOfRange`
                // already named an explicit ordinal, so the operator
                // stated something concrete; a guess would second-
                // guess it instead of helping). One bounded, tool-
                // less side call OFFERS a reading; nothing locks
                // here — `PromptIntake::resolve_with_operator_answer`
                // only locks a proposal on the operator's own next
                // explicit confirmation, never on this call's output
                // directly. This is the same fail-closed shape as the
                // adjudicator above: the model proposes, the harness
                // (via the operator) is the only thing that commits.
                let classifiable_rejection = matches!(
                    prompt_intake.last_rejection(),
                    Some(
                        newt_core::agentic::ClarificationRejection::NoOrdinals
                            | newt_core::agentic::ClarificationRejection::ReadsAsQuestion
                    )
                );
                if adjudication_enabled && classifiable_rejection {
                    if let Some(proposal) =
                        classify_clarification_reply(&prompt_intake, &task, |prompt| {
                            let side_call = build_adjudicator(
                                &self.env.cfg,
                                &self.backend.inf_url,
                                &self.backend.inf_model,
                                self.backend.inf_kind,
                                &self.backend.inf_key,
                                Some(self.memory.mem_budget),
                                self.ui.color,
                            );
                            with_side_call_activity(
                                newt_core::tty::LineCaps::detect(),
                                SIDE_CALL_READING,
                                self.ui.color,
                                || {
                                    tokio::task::block_in_place(|| {
                                        self.env.rt.block_on(side_call(prompt))
                                    })
                                },
                            )
                            .map(|(text, _usage)| text)
                        })
                    {
                        prompt_intake =
                            prompt_intake.propose_answer(proposal.ordinal, proposal.summary);
                        if let Some(notice) = prompt_intake.proposed_answer_notice() {
                            self.history.pending_clarification = Some(PendingClarification {
                                parent: Box::new(parent),
                                intake: prompt_intake,
                            });
                            print_newt(&notice, self.ui.color, self.ui.verbose);
                            println!();
                            return Ok(Step::Prompt);
                        }
                    }
                }
                // #1689 item 1: when a reply was REFUSED, say why
                // before repeating the batch. The gate never calls the
                // model, so an identical re-emit is the entire response
                // the operator gets — which is exactly what made a
                // blocked session read as a hung one. The explanation
                // also names `/new` as the way out, because the usual
                // reason a reply keeps failing is that the operator
                // disagrees that a decision was needed at all.
                let rejection = prompt_intake.last_rejection_explanation();
                // An answer to one decision of several: say what it
                // locked before the next is asked.
                if let Some(previous) = self.history.pending_clarification.as_ref() {
                    for line in prompt_intake.newly_locked_lines(&previous.intake) {
                        print_newt(&line, self.ui.color, self.ui.verbose);
                    }
                }
                self.history.pending_clarification = Some(PendingClarification {
                    parent: Box::new(parent),
                    intake: prompt_intake,
                });
                if let Some(reason) = rejection {
                    print_newt(&reason, self.ui.color, self.ui.verbose);
                    println!();
                }
                // #2524 item 7: the batch itself is no longer printed
                // here — the very next read (top of loop) goes
                // through `present_clarification`, which shows it.
                return Ok(Step::Prompt);
            }

            // Addendum item 6: the one moment that changes state —
            // an answer locking a pending decision — printed nothing.
            // Every refusal explains itself; the lock should too, so
            // the operator can catch a wrong lock before the model
            // spends a round on it.
            if let Some(pending) = self.history.pending_clarification.as_ref() {
                for line in prompt_intake.newly_locked_lines(&pending.intake) {
                    print_newt(&line, self.ui.color, self.ui.verbose);
                }
            }

            // The successor receipt and its resolved manifest are now
            // durable; it is safe to forget the session-only pending
            // handoff. A still-unresolved answer takes the Ask branch
            // above and replaces this state with a new parent.
            if is_clarification_answer {
                self.history.pending_clarification = None;
            }

            accepted = (
                turn_posture,
                prompt_intake,
                turn_operating_mode,
                is_clarification_answer,
            );
        }

        let (turn_posture, prompt_intake, turn_operating_mode, is_clarification_answer) = accepted;
        self.run_turn(Turn {
            herd_owner,
            herd_enabled,
            task,
            model_input_origin,
            pane_intent,
            turn_posture,
            prompt_intake,
            turn_operating_mode,
            is_clarification_answer,
        })
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 14:34 EST | Date: 2026-12-27
