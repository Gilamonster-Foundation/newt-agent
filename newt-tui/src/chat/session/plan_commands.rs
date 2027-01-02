//! `/plan`: the operator's own controls for the session's current plan
//! (#4068). Nothing here asks the model, so it works when the model is stuck.
use super::*;

const USAGE: &str = "usage: /plan [show] · /plan clear · /plan run. Saved roadmaps: /roadmap";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::chat) enum PlanCommand {
    Show,
    Clear,
    Run,
}

/// `None` when the line is another command's.
pub(in crate::chat) fn parse_plan_command(body: &str) -> Option<Result<PlanCommand, &'static str>> {
    let mut words = body.split_whitespace();
    (words.next() == Some("plan")).then_some(())?;
    Some(match (words.next(), words.next()) {
        (None | Some("show"), None) => Ok(PlanCommand::Show),
        (Some("clear"), None) => Ok(PlanCommand::Clear),
        (Some("run"), None) => Ok(PlanCommand::Run),
        _ => Err(USAGE),
    })
}

/// What `/plan` says under the steps.
pub(in crate::chat) fn plan_details(
    plan: &newt_core::PlanSnapshot,
    states: &ConversationModeStates,
) -> Vec<String> {
    use newt_core::agentic::PlanModeControl as _;
    let mut lines = Vec::new();
    if let Some(cwd) = &plan.cwd {
        lines.push(format!("Repository: {cwd}"));
    }
    if let Some(files) = &plan.target_paths {
        lines.push(format!(
            "Only a flock can keep it to these files: {}",
            files.paths().collect::<Vec<_>>().join(", ")
        ));
    }
    if let Some(tip) = states.stopped_run().and_then(|stopped| stopped.tip) {
        lines.push(format!("Steps the flock finished are in commit {tip}."));
    }
    let open = plan
        .steps
        .iter()
        .any(|step| step.status != newt_core::StepStatus::Done);
    lines.push(
        match (
            open,
            states.plan.is_undecided() || states.plan.is_plan_mode(),
        ) {
            (false, _) => "Every step is done. /plan clear drops the plan.",
            (true, true) => {
                "It waits for your decision. /plan run asks again, /plan clear drops the plan."
            }
            (true, false) => "/plan run asks for approval, /plan clear drops the plan.",
        }
        .to_string(),
    );
    lines
}

/// How approval leaves plan mode depends on the mode now, not on the mode the
/// plan was first asked about in.
fn entry_now(mode: OperatingMode) -> newt_core::agentic::PlanEntry {
    if mode == OperatingMode::Plan {
        newt_core::agentic::PlanEntry::OperatorSelected
    } else {
        newt_core::agentic::PlanEntry::ModelDuringAct
    }
}

/// DevOps mode needs its panes chosen again, so it isn't returned to.
pub(super) fn mode_to_return_to(before: OperatingMode) -> OperatingMode {
    match before {
        OperatingMode::DevOps | OperatingMode::Plan => OperatingMode::Chat,
        other => other,
    }
}

/// Whether the operator agrees to drop a plan whose landed steps are in `tip`.
/// Anything but the one yes keeps it.
fn agrees_to_leave(ask: crate::settings_form::Ask<'_>, tip: &str) -> bool {
    let question = format!(
        "Steps the flock finished are in commit {tip}, not in this checkout. Clearing the plan \
         keeps the commit, but {agent} stops tracking it. Clear the plan?",
        agent = newt_core::build_info::agent_name()
    );
    crate::settings_form::ask_once(ask, &question, "Clear").as_deref() == Some("allow")
}

impl Session<'_> {
    pub(super) fn plan(&mut self, command: Command<'_>) -> CommandResult {
        let Some(parsed) = parse_plan_command(command.body) else {
            return Ok(None);
        };
        self.ui.surface.save_history();
        let plan = newt_core::StepLedger::snapshot(self.stores.step_ledger);
        match parsed {
            Err(usage) => self.say_about_plan(usage),
            Ok(PlanCommand::Clear) => self.clear_plan(&plan)?,
            Ok(_) if plan.is_empty() => self.say_about_plan(
                "This session has no plan. Use /mode plan and describe the task to start one.",
            ),
            Ok(PlanCommand::Show) => {
                self.print_plan(&plan);
                for line in plan_details(&plan, &self.preferences.conversation_mode_states) {
                    self.say_about_plan(&line);
                }
            }
            Ok(PlanCommand::Run) => {
                if !self.ui.interactive {
                    self.say_about_plan("/plan run asks for approval, which needs a terminal.");
                } else if plan
                    .steps
                    .iter()
                    .all(|step| step.status == newt_core::StepStatus::Done)
                {
                    self.say_about_plan("Every step of this plan is done.");
                } else {
                    use newt_core::agentic::PlanModeControl as _;
                    let entry = entry_now(self.preferences.active_operating_mode);
                    // An approved plan left plan mode. Asking about it again
                    // puts it back, so a "no" holds what it says it does.
                    if let Err(error) = self
                        .preferences
                        .conversation_mode_states
                        .plan
                        .set_plan_mode(true)
                    {
                        self.say_about_plan(&format!("Plan mode failed: {error}"));
                        println!();
                        return Ok(Some(Step::Prompt));
                    }
                    self.ask_about_plan(entry, &plan)?;
                }
            }
        }
        println!();
        Ok(Some(Step::Prompt))
    }

    fn say_about_plan(&self, line: &str) {
        print_newt(line, self.ui.color, self.ui.verbose);
    }

    fn clear_plan(&mut self, plan: &newt_core::PlanSnapshot) -> anyhow::Result<()> {
        let states = &self.preferences.conversation_mode_states;
        if let Some(tip) = states.stopped_run().and_then(|stopped| stopped.tip) {
            let agreed = self.ui.interactive && agrees_to_leave(self.ui.ask_surface, &tip);
            if !agreed {
                self.say_about_plan(&format!("Plan kept. The flock's work is in commit {tip}."));
                return Ok(());
            }
        }
        let was_planning = self.preferences.active_operating_mode == OperatingMode::Plan;
        let waited = was_planning || states.plan.is_active() || states.plan.is_undecided();
        if plan.is_empty() && !waited {
            self.say_about_plan("This session has no plan.");
            return Ok(());
        }
        states.plan.clear();
        states.plan_draft.clear();
        let cleared = PlanApprovalEffects {
            abandoned: true,
            ..Default::default()
        };
        let saved = cleared.apply_abandonment(
            states,
            self.stores.step_ledger,
            self.history
                .conversation_store
                .as_ref()
                .filter(|store| {
                    store
                        .exists(&self.history.active_conversation_id)
                        .unwrap_or(false)
                })
                .map(|store| (store, self.history.active_conversation_id.as_str())),
        );
        self.plans.waiting_plan = None;
        self.plans.pending_reapproval = None;
        self.plans.pending_plan_turn = None;
        self.plans.pending_shepherd = None;
        // `/mode plan` asked for this plan, so the mode goes with it.
        if was_planning {
            let mode = self.preferences.mode_before_plan;
            newt_core::operating_mode::set_session_operating_mode(mode);
            self.preferences.active_operating_mode = mode;
            self.say_about_plan(&format!(
                "Plan cleared. Switched to /mode {}.",
                mode.as_str()
            ));
        } else {
            self.say_about_plan("Plan cleared.");
        }
        if let Err(error) = saved {
            self.say_about_plan(&format!("Could not clear the saved plan: {error:#}"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_takes_three_words_and_leaves_other_commands_alone() {
        for (line, want) in [
            ("plan", PlanCommand::Show),
            ("plan show", PlanCommand::Show),
            ("plan  clear ", PlanCommand::Clear),
            ("plan run", PlanCommand::Run),
        ] {
            assert_eq!(parse_plan_command(line), Some(Ok(want)), "{line}");
        }
        // `/plan done` reached `/roadmap` once, so the usage names it, and a
        // typing slip after `clear` clears nothing.
        for line in ["plan done", "plan clear 2", "plan clera"] {
            let usage = parse_plan_command(line).unwrap().unwrap_err();
            assert!(usage.contains("/roadmap"), "{line}");
        }
        for line in ["planner", "roadmap", ""] {
            assert_eq!(parse_plan_command(line), None, "{line}");
        }
    }

    #[test]
    fn plan_run_and_clear_follow_the_modes() {
        use newt_core::agentic::PlanEntry;
        assert_eq!(entry_now(OperatingMode::Plan), PlanEntry::OperatorSelected);
        assert_eq!(
            entry_now(OperatingMode::FullAuto),
            PlanEntry::ModelDuringAct
        );
        assert_eq!(mode_to_return_to(OperatingMode::Dev), OperatingMode::Dev);
        assert_eq!(
            mode_to_return_to(OperatingMode::DevOps),
            OperatingMode::Chat
        );
    }

    #[test]
    fn only_a_yes_leaves_landed_steps_behind() {
        use newt_policy::permissions::HumanQuestionOutcome::{Answer, Cancelled};
        for (reply, agreed) in [
            (Answer("y".into()), true),
            (Answer("n".into()), false),
            (Answer(String::new()), false),
            (Cancelled, false),
        ] {
            let ask = |_: &newt_core::interaction_surface::SurfaceInteraction| reply.clone();
            assert_eq!(agrees_to_leave(&ask, "abc123"), agreed, "{reply:?}");
        }
    }

    #[test]
    fn plan_details_say_what_the_plan_waits_for() {
        let mut plan: newt_core::PlanSnapshot = serde_json::from_value(serde_json::json!({
            "cwd": "nested",
            "steps": [{"description": "Fix the parser", "status": "Active"}],
            "target_paths": ["src/a.rs", "src/b.rs"]
        }))
        .unwrap();
        let states = ConversationModeStates::default();
        states.plan.set_undecided(true);
        states.set_stopped_run(Some(crate::shepherd_run::Stopped {
            checkout: None,
            tip: Some("abc123".into()),
            corrected: false,
        }));
        let said = plan_details(&plan, &states).join("\n");
        for part in [
            "nested",
            "src/a.rs, src/b.rs",
            "abc123",
            "waits for your decision",
        ] {
            assert!(said.contains(part), "{part}: {said}");
        }
        plan.steps[0].status = newt_core::StepStatus::Done;
        assert!(plan_details(&plan, &states)
            .join("\n")
            .contains("Every step is done"));
    }
}
