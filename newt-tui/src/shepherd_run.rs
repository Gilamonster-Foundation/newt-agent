//! The session side of shepherd mode (#3370): run an approved plan through
//! members, keep the operator informed, and hand the planner one bounded turn.
//!
//! The round itself is `newt_core::agentic::shepherd`. This module owns only
//! what a session adds: relaying the operator's interrupt as a stop, writing
//! one committed line when a member starts and one when it ends (all a plain
//! or piped surface ever shows of a member, #3334), updating the plan ledger,
//! and persisting the run's trials.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use newt_core::agentic::roster::{MemberState, Roster, RosterEvent};
use newt_core::agentic::shepherd::{
    ledger_after, open_steps, persist, plan_from_steps, return_turn, MemberHost, Roles,
    ShepherdRunner,
};
use newt_core::agentic::{run_plan, CrewRunner, PlanRun, Presence, StepLedger};
use newt_core::plan::Plan;
use newt_core::Caveats;

use crate::agent_list::{fmt_tokens, state_glyph};

/// How often the run checks for the operator's interrupt and for member
/// changes to report. A display cadence; nothing waits on it for correctness.
const TICK: Duration = Duration::from_millis(50);

/// A shepherd run the approval hook queued for the loop head.
#[derive(Debug, Clone)]
pub(crate) struct ShepherdStart {
    /// The prompt the plan was approved under; the return turn descends from it.
    pub parent: Box<newt_core::TurnPromptContext>,
    /// The session's authority for acting, before any plan clamp.
    pub caveats: Caveats,
    /// How the plan clamp was reached, for what approval owes when the run ends.
    pub entry: newt_core::agentic::PlanEntry,
}

/// Where a shepherded plan stands between the run and the planner's next turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ShepherdPhase {
    /// Every step landed; the planner's next turn reports it, then the clamp lifts.
    Closing(newt_core::agentic::PlanEntry),
    /// A step stopped; the planner stays clamped until a revised plan is approved.
    Consulting,
}

/// What a finished run hands back to the loop.
#[derive(Debug)]
pub(crate) struct ShepherdEnd {
    /// The planner's next input: bounded, harness-written, never a transcript.
    pub turn_text: String,
    pub complete: bool,
    pub notice: String,
}

/// Everything a run needs from the session.
pub(crate) struct ShepherdDeps<'a> {
    pub host: Arc<dyn MemberHost>,
    pub roles: Roles,
    pub roster: &'a Arc<Roster>,
    pub ledger: &'a dyn StepLedger,
    pub attempts: Option<u32>,
    /// The operator's interrupt for this run (Esc / Ctrl-C).
    pub cancel: &'a AtomicBool,
    /// Where the run's trials are appended; `None` keeps them in memory only.
    pub trials: Option<PathBuf>,
}

/// The committed line a member's start or end is owed: all a plain or piped
/// surface ever shows of it.
pub(crate) fn member_line(event: &RosterEvent, now: std::time::Duration) -> String {
    match event {
        RosterEvent::Started(row) => format!("▸ {} started: {}", row.role, row.activity),
        RosterEvent::Ended(row) => format!(
            "{} {} {}: {} · {} · {} tokens",
            state_glyph(row.state),
            row.role,
            match row.state {
                MemberState::Stopped => "stopped",
                MemberState::Failed => "failed",
                _ => "ended",
            },
            row.outcome,
            newt_core::agentic::fmt_duration(row.elapsed(now)),
            fmt_tokens(row.tokens),
        ),
    }
}

/// Drive `plan` through `runner` to its end. The operator's interrupt becomes
/// a stop of every member, so the run ends through its own path and each
/// stopped step keeps its worktree; the future is never dropped mid-member.
pub(crate) async fn run_members(
    plan: &mut Plan,
    caveats: &Caveats,
    runner: &dyn CrewRunner,
    roster: &Arc<Roster>,
    cancel: &AtomicBool,
    say: &mut dyn FnMut(String),
) -> PlanRun {
    let report = |say: &mut dyn FnMut(String)| {
        for event in roster.drain_events() {
            say(member_line(&event, roster.now()));
        }
    };
    let mut relayed = false;
    let run = run_plan(plan, caveats, runner);
    tokio::pin!(run);
    let done = loop {
        tokio::select! {
            done = &mut run => break done,
            () = tokio::time::sleep(TICK) => {
                if !relayed && cancel.load(Ordering::SeqCst) {
                    relayed = true;
                    roster.stop_all();
                }
                report(say);
            }
        }
    };
    report(say);
    done
}

/// Run the ledger's open steps through members and settle the session's side
/// of it: the ledger, the trial file, the notice and the planner's next turn.
pub(crate) async fn drive(
    deps: ShepherdDeps<'_>,
    caveats: &Caveats,
    say: &mut dyn FnMut(String),
) -> ShepherdEnd {
    let before = deps.ledger.snapshot();
    let mut plan = plan_from_steps(None, &open_steps(&before));
    deps.roster.reset();
    let mut runner = ShepherdRunner::new(
        deps.host,
        deps.roles,
        Arc::clone(deps.roster),
        // The plan approval that queued this run is the human gesture.
        Presence::Prompt,
    );
    if let Some(attempts) = deps.attempts {
        runner = runner.with_attempts(attempts);
    }
    let run = run_members(&mut plan, caveats, &runner, deps.roster, deps.cancel, say).await;
    deps.ledger.restore(&ledger_after(&before, &plan));
    let (trials, _) = runner.trials();
    if let Some(path) = &deps.trials {
        if let Err(error) = persist(&trials, path) {
            say(format!(
                "shepherd: the run's trials were not saved: {error}"
            ));
        }
    }
    ShepherdEnd {
        turn_text: return_turn(&plan, &run),
        complete: run.complete,
        notice: notice(&run),
    }
}

/// The session's roles: the bundled ones, each replaced by the operator's own
/// `personas/shepherd-<role>.md` when there is one.
pub(crate) fn session_roles() -> (Roles, Vec<String>) {
    match newt_core::Config::user_config_dir() {
        Some(dir) => Roles::load(&dir.join("personas"), &mut |_| {}),
        None => (Roles::bundled(), Vec::new()),
    }
}

/// While a stopped run waits on the planner, did this turn change the plan's
/// open steps? Such a revision is a plan the operator has not approved, even
/// when it keeps a step, so approval is due again.
pub(crate) fn revised_while_consulting(
    phase: Option<ShepherdPhase>,
    before: &newt_core::PlanSnapshot,
    after: &newt_core::PlanSnapshot,
) -> bool {
    phase == Some(ShepherdPhase::Consulting) && before != after && !open_steps(after).is_empty()
}

fn notice(run: &PlanRun) -> String {
    let landed = run.dispatched.len() - usize::from(run.failed.is_some());
    match (&run.failed, &run.consolidated) {
        (None, Some(all)) => format!("shepherd: {landed} step(s) landed. {all}"),
        (None, None) => format!("shepherd: {landed} step(s) landed."),
        (Some(_), _) => format!(
            "shepherd: stopped at {} after {landed} step(s) landed; handing it to the planner.",
            run.dispatched
                .last()
                .map_or("the first step", String::as_str)
        ),
    }
}

#[cfg(test)]
#[path = "shepherd_run_tests.rs"]
mod tests;
