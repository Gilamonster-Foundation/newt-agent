//! Present one model answer, consume any approval, then apply the selected
//! verification profile. Never run these steps on cancellation or failure.
use super::*;

pub(super) struct Review<'a, 'session> {
    pub(super) ui: &'a mut Surface<'session>,
    pub(super) env: &'a Environment<'session>,
    pub(super) backend: &'a Backend<'session>,
    pub(super) history: &'a History,
    pub(super) context: &'a Context,
    pub(super) preferences: &'a mut Preferences,
    pub(super) plans: &'a mut Plans,
    pub(super) members: &'a Members,
    pub(super) stores: &'a Stores<'session>,
}

impl Review<'_, '_> {
    pub(super) fn present(
        &mut self,
        turn: &Turn,
        prompt: &PreparedPrompt,
        recording: &Recording,
        reply: &str,
        was_streamed: bool,
        permission_gate: Option<&mut services::TurnGate<'_>>,
    ) -> bool {
        // Core's report carries the cap status. The TUI
        // resume hint is display-only: memory, artifacts
        // and conversation persistence use `reply`.

        let ReplyDisplay {
            paused,
            presented_draft,
        } = self.ui.show_reply(
            &self.env.cfg,
            self.stores,
            &self.preferences.conversation_mode_states,
            self.history.active_prompt_context.as_ref(),
            Reply {
                text: reply,
                was_streamed,
                turn_end_reason: recording.end_reason,
                turn_round_cap_hit: recording.round_cap_hit,
            },
        );

        self.approve(
            turn,
            prompt,
            &recording.tool_events,
            presented_draft,
            permission_gate,
        );
        paused
    }

    fn approve(
        &mut self,
        turn: &Turn,
        prompt: &PreparedPrompt,
        turn_tool_events: &[newt_core::ToolEvent],
        presented_draft: bool,
        permission_gate: Option<&mut services::TurnGate<'_>>,
    ) {
        let turn_disposition = prompt.turn_disposition;
        // #2424: ask for approval exactly once, at
        // turn end, whether the model called
        // `exit_plan_mode` or the turn simply ended
        // while still clamped — one code path covers
        // both, matching the draft presentation above.
        // Never runs for an ordinary Act turn that
        // never touched Plan mode at all.
        use newt_core::agentic::PlanModeControl as _;
        let plan_state = &self.preferences.conversation_mode_states.plan;
        let exit_requested = plan_state.take_exit_requested();
        let set_plan_this_turn = newt_core::fresh_multi_step_plan(
            &prompt.plan_before,
            &newt_core::StepLedger::snapshot(self.stores.step_ledger),
        );
        // #3370: while a stopped shepherd run waits on the
        // planner, any revision of the open steps is a plan
        // the operator has not approved yet.
        let mut ledger_now = newt_core::StepLedger::snapshot(self.stores.step_ledger);
        let submitted_a_plan = turn_tool_events
            .iter()
            .any(|e| e.tool == "update_plan" && e.ok);
        let set_plan_this_turn = set_plan_this_turn
            || crate::shepherd_run::resubmitted_while_consulting(
                self.preferences.conversation_mode_states.stopped_run().is_some(),
                submitted_a_plan,
                &ledger_now,
            )
            // A plan the operator has not answered
            // keeps its question, changed or not.
            || crate::shepherd_run::pending_plan_awaits_answer(
                // `/mode plan` sets no clamp of its own. Live, the same plan
                // submitted again there ended the turn with no question.
                plan_state.is_plan_mode() || plan_state.is_undecided(),
                self.preferences.conversation_mode_states.stopped_run().is_some(),
                &ledger_now,
            );
        let approval_due = plan_approval_due(
            turn_disposition,
            plan_state.is_plan_mode(),
            exit_requested,
            presented_draft,
            set_plan_this_turn,
        );
        // A resumed proposal may predate verify normalization.
        // Persist the same commands the operator will see and dispatch.
        if approval_due && ledger_now.prepare_verify_commands() {
            newt_core::StepLedger::restore(self.stores.step_ledger, &ledger_now);
        }
        let ledger_plan = newt_core::plan_block(self.stores.step_ledger);
        // The operator answers about a plan they can
        // see: when a question follows and no draft
        // was presented, the ledger's own block is
        // shown once here.
        if approval_due && !presented_draft {
            // A planner may say it re-submitted when
            // it did not: say what is being asked about.
            if prompt.plan_before == ledger_now {
                print!("{}", newt_core::agentic::REPLY_MARKER);
                println!("the plan was not re-submitted this turn; it is unchanged.");
            }
            if ledger_plan.is_some() {
                let cols = crossterm::terminal::size()
                    .map(|(c, _)| c as usize)
                    .unwrap_or(80)
                    .max(20);
                let _ = newt_core::agentic::write_plan_checklist(
                    &mut std::io::stdout(),
                    &ledger_now,
                    cols,
                    self.env.workspace,
                    self.ui.color,
                );
            }
        }
        if approval_due {
            let entry =
                plan_entry_for_turn(turn_disposition, self.preferences.active_operating_mode);
            ask_plan_approval!(
                self,
                permission_gate.map(|g| g as &mut dyn newt_policy::permissions::PermissionGate),
                entry,
                &ledger_now,
                ledger_plan.as_deref(),
                approval_due && !presented_draft && ledger_plan.is_some(),
                || {
                    meet_persona_caveats(
                        effective_caveats(&prompt.recalled_caveats, turn.turn_posture.as_ref()),
                        self.context.active_persona.as_ref(),
                    )
                },
            );
        }
    }

    pub(super) fn verify(
        &mut self,
        retry_ledger: Option<&std::cell::RefCell<newt_core::verify_gate::WriteLedger>>,
        artifacts: Artifacts<'_>,
    ) {
        // Profile techniques, post-turn (R2). `retry` supersedes
        // `verify_gate`: it runs the same gate but *acts* —
        // reverting each fabricating file to its pre-turn state
        // (↩), then re-prompting the model to ground the rewrite
        // up to `max_retries` (↻) before an honest give-up (✗) —
        // where bare `verify_gate` only warns (⚠).
        if let Some(ledger) = retry_ledger {
            let mode = self
                .backend
                .active_profile
                .as_ref()
                .map(|p| p.verify_gate_knobs().surface_match)
                .unwrap_or_default();
            let action = tokio::task::block_in_place(|| {
                self.env
                    .rt
                    .block_on(retry_revert(self.env.workspace, mode, ledger))
            });
            if let Some(action) = action {
                if let (Some(sink), Some(turn)) =
                    (artifacts.sink, self.history.active_prompt_context.as_ref())
                {
                    let context =
                        newt_core::agentic::ArtifactReadContext::from_turn(turn, artifacts.source);
                    for path in &action.reverted {
                        if let Err(e) = newt_core::agentic::record_retry_revert_file(
                            sink,
                            context,
                            &path.to_string_lossy(),
                        ) {
                            print_newt(
                                &format!("warning: could not record retry revert artifact: {e}"),
                                self.ui.color,
                                self.ui.verbose,
                            );
                        }
                    }
                }
                let extra = match retry_step(self.plans.retry_budget) {
                    RetryStep::Reprompt => {
                        self.plans.retry_budget -= 1;
                        // Queue the grounded corrective turn as the
                        // next loop iteration's derived input. It
                        // inherits the operator root captured before
                        // this turn; it never masquerades as a new
                        // operator prompt.
                        if let Some(parent) = self.history.active_prompt_context.clone() {
                            self.plans.pending_retry = Some(PendingRetry {
                                text: action.corrective,
                                parent: Box::new(parent),
                            });
                            format!(
                                "\n↻ retry: re-prompting the model to ground the rewrite ({retry_budget} re-prompt(s) remaining)",
                                retry_budget = self.plans.retry_budget
                            )
                        } else {
                            "\n✗ retry: corrective input was not queued because the turn has no prompt receipt"
                                .to_string()
                        }
                    }
                    RetryStep::GiveUp => format!(
                        "\n✗ retry: gave up after {retry_max} re-prompt(s) — file(s) left reverted",
                        retry_max = self.plans.retry_max
                    ),
                };
                let line = format!("↩ {}{extra}", action.banner);
                if self.ui.color {
                    let _ = execute!(
                        io::stdout(),
                        SetForegroundColor(CtColor::Yellow),
                        Print(format!("{line}\n")),
                        ResetColor,
                    );
                } else {
                    println!("{line}");
                }
            }
        } else if let Some(p) = self
            .backend
            .active_profile
            .as_ref()
            .filter(|p| p.enables("verify_gate"))
        {
            if let Some(warn) =
                verify_gate_summary(self.env.workspace, p.verify_gate_knobs().surface_match)
            {
                if self.ui.color {
                    let _ = execute!(
                        io::stdout(),
                        SetForegroundColor(CtColor::Yellow),
                        Print(format!("⚠ {warn}\n")),
                        ResetColor,
                    );
                } else {
                    println!("⚠ {warn}");
                }
            }
        }
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:06 EST | Date: 2026-12-27
