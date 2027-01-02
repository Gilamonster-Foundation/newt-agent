//! Shepherd mode (#3370): `main` stays the planner, and each step of an
//! approved plan goes to a fresh coder and a fresh reviewer.
//!
//! [`ShepherdRunner`] is a [`FlockRunner`], so the existing
//! [`run_plan`](super::run_plan) drives it leaf by leaf. It adds no second
//! orchestrator: the plan executor owns order and placement, and this module
//! owns one **round**:
//!
//! 1. build the coder's brief from the step;
//! 2. run a fresh coder in the step's own workspace;
//! 3. run the acceptance commands (exit codes are the evidence);
//! 4. run a fresh, read-only reviewer on the diff and the results;
//! 5. record the [`Trial`] on a chained log;
//! 6. return a bounded summary, never a transcript.
//!
//! Everything the round touches outside this process goes through
//! [`MemberHost`], so the unit tier drives it with a fake. The loop shape and
//! the trial-as-data record follow `hartsock/shea`'s inner and outer loops;
//! the rules a round enforces are the ones `hartsock/shepherds-pi` states as
//! instructions to a shepherd model.

use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use content_addressable::{ContentError, RawContentId};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::flock_attest::{flock_authz, flock_step_up_policy, FlockAuthz, Presence};
use super::roster::{Member, MemberState, Roster, StepState, MEMBER_GUTTER};
use super::scheduled::{PlanSnapshot, StepStatus};
use super::FlockRunner;
use crate::event_journal::{Journal, JournalLine};
use crate::plan::{CaveatPolicy, Plan, Subtask, SubtaskStatus};
use crate::role_profile::{PostGate, PreGate, RoleProfile};
use crate::{Caveats, Scope, TurnEndReason};
use newt_policy::preset::ScopeSpec;
use newt_policy::CaveatsExt;

mod assignment;
mod attempt_count;
pub mod build_grant;
mod call_budget;
mod copied;
pub mod flock_workspace;
mod lost;
pub mod mechanical;
mod plan_limits;
pub(super) mod script;
mod stopped;
pub(super) use stopped::restore_stopped_return;
pub use stopped::{return_turn, RETURN_TURN_CAP};
pub mod verdict_call;
pub mod verify;
pub mod worktree_host;
pub use build_grant::MemberBuildGrant;

/// Schema tag of a [`Trial`].
pub const TRIAL_SCHEMA_V1: &str = "newt.shepherd-trial/v1";
/// Coder attempts per step before the step goes back to `main`.
pub const DEFAULT_ATTEMPTS: u32 = 3;
/// Upper bound, in characters, of what one round returns to `main`.
pub const RETURN_CAP: usize = 1_200;
/// Upper bound, in characters, of the diff a reviewer is handed.
pub const REVIEW_DIFF_CAP: usize = 24_000;
/// Upper bound, in characters, of failed-check output carried to the next coder.
const CHECK_OUTPUT_CAP: usize = 1_500;
/// Upper bound, in characters, of a command as a verdict's reasons quote it.
const COMMAND_CAP: usize = 200;
/// Identifies a reviewed report in the text the plan executor carries.
pub(super) const FINDINGS_PREFIX: &str = "Findings: ";
/// Upper bound, in characters, of what the next coder is handed about the
/// attempt before it: a failed command's whole kept excerpt, with the line
/// that names the command.
const CARRY_CAP: usize = CHECK_OUTPUT_CAP + COMMAND_CAP + 100;
/// Upper bound, in characters, of the reasons a verdict keeps. More than a
/// coder or `main` is ever handed, and a bound on what one reviewer's reply
/// can add to a durable record.
pub const REASONS_CAP: usize = 4_000;

pub use super::tools::exposure::MemberWrites;
pub use crate::config::{AtApproval, ShepherdSetting};

// ---------------------------------------------------------------------------
// The plan a shepherd runs
// ---------------------------------------------------------------------------

/// One approved step: what to do, and the command that shows it is done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepSpec {
    pub description: String,
    pub verify: Option<String>,
    /// The operator role the step names, if any (#3409 slice 1b).
    pub role: Option<String>,
}

/// Lower approved steps into the canonical [`Plan`] the executor drives: one
/// leaf per step, each depending on the one before it.
///
/// Approval covers an edit and its named check. The permission preset
/// limits each request before the executor applies the team, session and role
/// restrictions. No preset includes network access.
#[must_use]
pub fn plan_from_steps(goal: Option<&str>, steps: &[StepSpec]) -> Plan {
    let inherit = CaveatPolicy {
        fs_read: ScopeSpec::default(),
        fs_write: ScopeSpec::default(),
        exec: ScopeSpec::default(),
        net: ScopeSpec::default(),
        max_calls: None,
    };
    let subtasks = steps
        .iter()
        .enumerate()
        .map(|(index, step)| Subtask {
            deps: index
                .checked_sub(1)
                .map(|prev| vec![step_id(prev)])
                .unwrap_or_default(),
            verify: step.verify.clone(),
            needs: Some(if step.verify.is_some() {
                crate::plan::Needs::EditAndBuild
            } else {
                crate::plan::Needs::Edit
            }),
            caveat_policy: inherit.clone(),
            ..Subtask::node(
                step_id(index),
                step.description.clone(),
                crate::plan::NodeKind::Task,
                None,
            )
        })
        .collect();
    Plan {
        goal: goal.map(str::to_string),
        subtasks,
        ..Plan::default()
    }
}

fn step_id(index: usize) -> String {
    format!("step-{}", index + 1)
}

/// The acceptance commands of `steps`, keyed by the id [`plan_from_steps`]
/// gives each step: what an operator who was shown them approved.
#[must_use]
pub fn approved_checks(steps: &[StepSpec]) -> std::collections::BTreeMap<String, String> {
    steps
        .iter()
        .enumerate()
        .filter_map(|(index, step)| Some((step_id(index), step.verify.clone()?)))
        .collect()
}

/// Bind a reviewed ledger assignment to all of its member steps. The role,
/// worktree and session limits still apply when the step opens.
#[must_use]
pub fn plan_from_brief(brief: &PlanSnapshot, steps: &[StepSpec]) -> Plan {
    let mut plan = plan_from_steps(None, steps);
    if let Some(files) = &brief.target_paths {
        for leaf in &mut plan.subtasks {
            leaf.context = files.paths().map(str::to_owned).collect();
        }
    }
    plan
}

/// The file an approved ledger plan is about, when the plan pins one and the
/// pin's content identity still holds.
#[must_use]
pub fn plan_source(plan: &PlanSnapshot) -> Option<String> {
    plan.target
        .as_ref()
        .filter(|target| target.valid())
        .map(|target| target.selection.path.clone())
}

/// Publication routing, not authority: commands still use the governed brokers.
/// A verify command wins over prose; prose is only a narrow, leading action.
fn main_session_step(step: &super::Step) -> bool {
    const PUBLICATION: &[&[&str]] = &[&["gh"], &["git", "push"]];
    const COMMIT_CHECKS: &[&[&str]] = &[&["git", "log"], &["git", "status"]];
    const ACTIONS: &[&str] = &[
        "push",
        "merge",
        "open pr",
        "open a pr",
        "open one pr",
        "open the pr",
        "open pull request",
        "open a pull request",
        "open one pull request",
        "open the pull request",
        "create pr",
        "create a pr",
        "create one pr",
        "create the pr",
        "create pull request",
        "create a pull request",
        "create one pull request",
        "create the pull request",
    ];
    // A report goes to the operator, whom only the main session talks to. A
    // planner told to add a check writes `true`, which checks nothing.
    let unchecked = step
        .verify
        .as_deref()
        .is_none_or(|v| matches!(v.trim(), "" | "true" | ":"));
    if unchecked && step.role.is_none() && operator_report_step(&step.description) {
        return true;
    }
    if let Some(verify) = step.verify.as_deref().filter(|v| !v.trim().is_empty()) {
        let Ok(inspection) = crate::shell_inspect::inspect_shell(verify) else {
            // A planner writes placeholders such as `gh pr checks <n>`, which
            // the shell inspector rejects (`<n>` reads as a redirection with
            // no target). Fall back to the command's leading words.
            let mut words = verify.split_whitespace();
            return matches!(
                (words.next(), words.next()),
                (Some("gh"), _) | (Some("git"), Some("push"))
            );
        };
        let matches = |command: &crate::shell_inspect::InspectedCommand, prefixes: &[&[&str]]| {
            prefixes.iter().any(|prefix| {
                command.argv.len() >= prefix.len()
                    && prefix.iter().zip(&command.argv).all(|(word, arg)| {
                        crate::shell_inspect::literal_shell_word(arg)
                            .ok()
                            .as_deref()
                            == Some(*word)
                    })
            })
        };
        if inspection.commands.iter().any(|c| matches(c, PUBLICATION)) {
            return true;
        }
        let mut checks = inspection
            .commands
            .iter()
            .filter(|c| c.program.as_deref() != Some("cd"))
            .peekable();
        return inspection.constructs.is_empty()
            && checks.peek().is_some()
            && checks.all(|c| matches(c, COMMIT_CHECKS));
    }
    let text = step.description.trim_start().to_ascii_lowercase();
    ACTIONS.iter().any(|action| {
        text.strip_prefix(action)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(|c: char| !c.is_alphanumeric()))
    })
}

/// Whether a step only reports to the operator (#4067). Product work reads
/// much the same ("Report parse errors to the user"), so the step must name a
/// result, or nothing but the address, and ask for no edit anywhere.
/// Misjudging one can't lift a file limit unseen: the approval question names
/// every step the main session does.
fn operator_report_step(task: &str) -> bool {
    const RESULTS: &[&str] = &[
        "analysis",
        "answer",
        "conclusion",
        "conclusions",
        "finding",
        "findings",
        "outcome",
        "outcomes",
        "progress",
        "recommendation",
        "recommendations",
        "result",
        "results",
        "status",
        "summary",
        "verdict",
        "whether",
    ];
    const EDITS: &[&str] = &[
        "add",
        "adding",
        "adjust",
        "adjusting",
        "apply",
        "applying",
        "change",
        "changing",
        "correct",
        "correcting",
        "create",
        "creating",
        "delete",
        "deleting",
        "edit",
        "editing",
        "extend",
        "extending",
        "fix",
        "fixing",
        "implement",
        "implementing",
        "modify",
        "modifying",
        "move",
        "moving",
        "patch",
        "patching",
        "refactor",
        "refactoring",
        "remove",
        "removing",
        "rename",
        "renaming",
        "repair",
        "repairing",
        "replace",
        "replacing",
        "rewrite",
        "rewriting",
        "save",
        "saving",
        "update",
        "updating",
        "write",
        "writing",
    ];
    let lower = task.to_ascii_lowercase();
    let words: Vec<&str> = lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect();
    let Some((head, rest)) = words.split_first() else {
        return false;
    };
    // Where "the operator" ends, when `words` starts with it.
    let operator = |words: &[&str]| match words {
        ["operator" | "user", ..] => Some(1),
        ["the", "operator" | "user", ..] => Some(2),
        _ => None,
    };
    let addressed = match *head {
        "tell" | "notify" | "inform" => operator(rest),
        "report" | "summarize" | "summarise" | "present" | "share" => {
            (0..rest.len()).find_map(|i| {
                matches!(rest[i], "to" | "for" | "with")
                    .then(|| operator(&rest[i + 1..]))
                    .flatten()
                    .map(|end| i + 1 + end)
            })
        }
        _ => None,
    };
    let Some(end) = addressed else {
        return false;
    };
    let only_address = end == rest.len()
        && rest
            .iter()
            .all(|word| matches!(*word, "back" | "to" | "the" | "operator" | "user"));
    // "draft a fix plan" and "recommend adding a test" edit nothing.
    let edits = words.iter().enumerate().any(|(i, word)| {
        EDITS.contains(word)
            && !(i > 0 && matches!(words[i - 1], "a" | "an" | "the" | "recommend" | "suggest"))
    });
    !edits && (only_address || rest.iter().any(|word| RESULTS.contains(word)))
}

/// Recognize the inspection-only wording older planners already use. An explicit
/// role takes precedence, and compound implementation steps keep their diff gate.
fn inspection_step(task: &str) -> bool {
    let lower = task.to_ascii_lowercase();
    let inspection = |clause: &str| {
        matches!(
            clause.split_whitespace().next(),
            Some("inspect" | "investigate" | "diagnose" | "identify" | "analyze" | "analyse")
        )
    };
    // A compound instruction opts in by wording only when *each* action is
    // investigative. “Inspect the failure and correct it” stays an edit.
    every_clause(&lower, inspection)
}

/// Whether each action of a compound, lowercase instruction is `kind`.
fn every_clause(lower: &str, kind: impl Fn(&str) -> bool) -> bool {
    let joined = lower.replace(" and ", "+").replace(" then ", "+");
    // ", and " leaves an empty clause between its two separators.
    let mut clauses = joined
        .split(['+', ';', ','])
        .map(str::trim)
        .filter(|clause| !clause.is_empty())
        .peekable();
    clauses.peek().is_some() && clauses.all(kind)
}

/// Whether a step asks for a check and for no edit. Only its command can
/// judge it: with none, a coder that rightly changes nothing is sent back.
fn check_only_step(task: &str) -> bool {
    every_clause(&task.to_ascii_lowercase(), |clause| {
        let words: Vec<_> = clause
            .split(|c: char| !(c.is_alphanumeric() || c == '-'))
            .filter(|word| !word.is_empty())
            .collect();
        matches!(
            words.first(),
            Some(&("run" | "rerun" | "re-run" | "verify" | "confirm" | "cargo"))
        ) && !words.contains(&"--fix")
            && words.iter().any(|word| {
                matches!(
                    *word,
                    "test" | "tests" | "check" | "checks" | "clippy" | "lint" | "pass" | "passes"
                )
            })
    })
}

/// The number of the first step that is done because its check passed, with
/// no commit. The check ran in one checkout and says nothing about another.
#[must_use]
pub fn passed_check_step(plan: &PlanSnapshot) -> Option<usize> {
    let passed = |step: &crate::agentic::Step| {
        step.status == StepStatus::Done
            && step
                .result
                .as_deref()
                .is_some_and(|result| !result.starts_with(FINDINGS_PREFIX))
    };
    plan.steps.iter().position(passed).map(|index| index + 1)
}

/// Refuse, before any member starts, a step that only runs a check and has
/// neither a command nor a repository default to run.
///
/// # Errors
/// Names the step and what the planner should add.
pub fn require_check_commands(
    plan: &PlanSnapshot,
    coder: &RoleProfile,
    default: Option<&str>,
) -> Result<(), String> {
    let given = |command: Option<&str>| command.is_some_and(|c| !c.trim().is_empty());
    if given(default) && coder.runs_gate(PostGate::Acceptance) {
        return Ok(());
    }
    let missing = plan.steps.iter().position(|step| {
        step.status != StepStatus::Done
            && step.role.is_none()
            && !given(step.verify.as_deref())
            && !main_session_step(step)
            && !expects_findings(&step.description, None, coder)
            && check_only_step(&step.description)
    });
    missing.map_or(Ok(()), |index| {
        Err(format!(
            "Step {} only runs a check, so it needs that command in verify. The harness runs \
             it, and the step passes with no change.",
            index + 1
        ))
    })
}

/// Which member steps will deliver a reviewed report at approval. Use the same
/// role files and wording as the runner, including operator overrides.
pub fn findings_steps(
    steps: &[StepSpec],
    dir: Option<&std::path::Path>,
    coder: &RoleProfile,
) -> std::collections::BTreeSet<usize> {
    let (roles, _) = load_step_roles(steps, dir, coder);
    steps
        .iter()
        .enumerate()
        .filter_map(|(index, step)| {
            let role = roles.get(&step_id(index));
            (step.role.is_none() || role.is_some()).then_some(())?;
            expects_findings(&step.description, role, coder).then_some(index)
        })
        .collect()
}

fn expects_findings(task: &str, role: Option<&StepRole>, coder: &RoleProfile) -> bool {
    match role {
        Some(role) => role.profile.names_gate(PostGate::Findings),
        None => {
            coder.names_gate(PostGate::Findings) || (inspection_step(task) && !is_step_kind(coder))
        }
    }
}

/// Split open steps once at handoff: member specs and the original, zero-based
/// ledger indices the main session keeps. Carry the indices through settlement;
/// filtering must not shift member results onto a publication step.
#[must_use]
pub fn split_open_steps(plan: &PlanSnapshot) -> (Vec<StepSpec>, Vec<usize>) {
    let mut members = Vec::new();
    let mut main = Vec::new();
    for (index, step) in plan
        .steps
        .iter()
        .enumerate()
        .filter(|(_, s)| s.status != StepStatus::Done)
    {
        if main_session_step(step) {
            main.push(index);
        } else {
            members.push(StepSpec {
                description: step.description.clone(),
                verify: step.verify.clone(),
                role: step.role.clone(),
            });
        }
    }
    (members, main)
}

/// Bind the host's default to file-limited coding steps before approval.
/// Split before filling defaults so a check cannot change who owns a step.
/// Investigations can deliver findings alone. TDD steps need their own checks.
///
/// # Errors
/// An unresolved role or a coding step with no usable check.
pub fn scoped_member_steps(
    plan: &PlanSnapshot,
    dir: Option<&std::path::Path>,
    coder: &RoleProfile,
    default: Option<&str>,
) -> Result<Vec<StepSpec>, String> {
    let (mut members, main) = split_open_steps(plan);
    let roles = read_step_roles(&members, dir, coder)?;
    let open = plan
        .steps
        .iter()
        .enumerate()
        .filter(|(i, step)| step.status != StepStatus::Done && !main.contains(i));
    for (index, ((i, _), step)) in open.zip(&mut members).enumerate() {
        if step.verify.as_ref().is_some_and(|s| !s.trim().is_empty()) {
            continue;
        }
        step.verify = None;
        let role = roles.get(&step_id(index));
        let profile = role.map_or(coder, |r| &r.profile);
        if expects_findings(&step.description, role, coder) || is_step_kind(profile) {
            continue;
        }
        let check = default
            .filter(|s| !s.trim().is_empty() && profile.runs_gate(PostGate::Acceptance))
            .ok_or_else(|| {
                format!(
                    "Step {} needs a verify command before a member can edit files.",
                    i + 1
                )
            })?;
        step.verify = Some(check.to_owned());
    }
    Ok(members)
}

/// Upper bound, in characters, of the result a step carries in the ledger.
pub const STEP_RESULT_CAP: usize = 160;

/// The ledger after a run: each completed subtask records its landing or
/// passing check, a step that stopped carries why, and the
/// first step still open becomes the active one. `run` is the plan
/// [`plan_from_steps`] built from [`split_open_steps`] of this same ledger;
/// `main_steps` is that split's retained index list.
///
/// This is how the planner receives each member's return. The `<plan>` block
/// at the head of its next turn shows a step's result under it, so nothing
/// has to be said to the planner, and nothing is asked of it, when a step
/// simply lands.
#[must_use]
pub fn ledger_after(ledger: &PlanSnapshot, run: &Plan, main_steps: &[usize]) -> PlanSnapshot {
    let mut subtasks = run.subtasks.iter();
    let mut after = ledger.clone();
    for (index, step) in after.steps.iter_mut().enumerate() {
        if step.status == StepStatus::Done || main_steps.contains(&index) {
            continue;
        }
        let subtask = subtasks.next();
        step.status = match subtask.map(|s| s.status) {
            Some(SubtaskStatus::Done) => StepStatus::Done,
            _ => StepStatus::Todo,
        };
        step.result = subtask.and_then(step_result);
    }
    if let Some(next) = after
        .steps
        .iter_mut()
        .find(|s| s.status != StepStatus::Done)
    {
        next.status = StepStatus::Active;
    }
    after
}

/// One line for the ledger: where a landed step is, or why a stopped one stopped.
fn step_result(subtask: &Subtask) -> Option<String> {
    let text = subtask.result.as_deref()?;
    match (subtask.status, subtask.artifact_ref.as_ref()) {
        // The planner reads this at the head of its next turn, and it reads
        // the session's checkout, which a run never switches. Live, a
        // planner that was told only where a step landed looked at the
        // checkout, saw the old tree, and planned the same step again.
        (SubtaskStatus::Done, Some(landed)) => Some(format!(
            "landed on `{}` @ {} (on that branch, not in this checkout)",
            landed.branch.as_deref().unwrap_or("?"),
            landed.commit.as_deref().unwrap_or("?")
        )),
        (SubtaskStatus::Done, None) if text.starts_with(FINDINGS_PREFIX) => Some(text.to_owned()),
        (SubtaskStatus::Done, None) => Some(clip(text.lines().next()?, STEP_RESULT_CAP)),
        (SubtaskStatus::Failed, _) => {
            let verdict = text
                .lines()
                .find_map(|line| line.split_once("verdict: ").map(|(_, v)| v.trim()));
            let why = text
                .lines()
                .find_map(|line| line.strip_prefix("reasons: "))
                .or_else(|| text.lines().last())
                .unwrap_or_default();
            Some(clip(
                &format!("stopped ({}): {why}", verdict.unwrap_or("not accepted")),
                STEP_RESULT_CAP,
            ))
        }
        _ => None,
    }
}

/// What a run says about an earlier task worktree it left in place.
#[must_use]
pub fn kept_earlier_note(path: &str) -> String {
    format!("the earlier worktree at {path} was kept because it has uncommitted changes")
}

/// What `main` is handed when every member step completed: the remaining
/// approved steps, or one conditional when there are none. Whether anything is
/// done after the steps comes from the operator's request, so nothing here
/// tells the model to publish. `worktree` is where the branch is checked out,
/// when the host made one.
#[must_use]
pub fn finished_turn(
    landed: usize,
    branch: &str,
    worktree: Option<&str>,
    remaining: &PlanSnapshot,
) -> String {
    // Nothing landed and there is nowhere to work: the steps only checked.
    // With a worktree and nothing landed, an earlier run landed the work and
    // this one continued it (see below).
    if landed == 0 && worktree.is_none() {
        let open: Vec<_> = remaining
            .steps
            .iter()
            .enumerate()
            .filter(|(_, step)| step.status != StepStatus::Done)
            .map(|(index, step)| format!("{}. {}", index + 1, step.description))
            .collect();
        if open.is_empty() {
            return format!(
                "{} Your plan was approved and every step passed; nothing changed. \
                 If the operator's request asked for anything after these steps, do that now. \
                 If it asked for nothing more, say that the checks passed and stop.",
                super::PLAN_APPROVAL_PREFIX,
            );
        }
        return format!(
            "{} Your plan was approved and every member step passed; nothing changed. The \
             remaining steps of that approved plan are the main session's to do now:\n\n{}\n\n\
             Mark each step done with update_plan when it is complete. These steps are already \
             approved; a new multi-step plan still needs approval.",
            super::PLAN_APPROVAL_PREFIX,
            open.join("\n"),
        );
    }
    let (where_, place) = match worktree {
        Some(path) => (
            format!("It is checked out at {path}."),
            "working in that worktree",
        ),
        None => (
            "This checkout does not hold it.".to_string(),
            "starting from that branch",
        ),
    };
    let open: Vec<_> = remaining
        .steps
        .iter()
        .enumerate()
        .filter(|(_, step)| step.status != StepStatus::Done)
        .map(|(index, step)| format!("{}. {}", index + 1, step.description))
        .collect();
    // A run that continued a stopped one and landed nothing more still has
    // that run's work to act on.
    let landed = if landed == 0 {
        "What the earlier, stopped run landed is".to_string()
    } else {
        format!("{landed} step(s) landed")
    };
    if !open.is_empty() {
        return format!(
            "{} Your plan was approved, and separate agents carried out every \
             member step. {landed} on `{branch}`. {where_} The remaining steps of \
             that approved plan are the main session's to do now, {place}:\n\n{}\n\n\
             Mark each step done with update_plan when it is complete. These steps are already \
             approved; a new multi-step plan still needs approval.",
            super::PLAN_APPROVAL_PREFIX,
            open.join("\n"),
        );
    }
    format!(
        "{} Your plan was approved, and separate agents carried out every \
         step. {landed} on `{branch}`. {where_} If the operator's request asked \
         for anything after these steps, do that now, {place}. If it asked for nothing more, \
         say what landed and stop.",
        super::PLAN_APPROVAL_PREFIX,
    )
}

// ---------------------------------------------------------------------------
// Verdict
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VerdictKind {
    /// Another coder attempt is worth making.
    Continue,
    /// The step is done.
    Complete,
    /// The planner has to decide something first.
    Blocked,
}

impl VerdictKind {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Continue => "continue",
            Self::Complete => "complete",
            Self::Blocked => "blocked",
        }
    }
}

/// How a round judged the step, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Verdict {
    pub kind: VerdictKind,
    pub reasons: String,
    /// The findings and trailing notes [`Verdict::findings_first`] composed
    /// `reasons` from, so [`Trial::summary`] can fit them again to the room
    /// its other rows leave. Not part of the durable record.
    #[serde(skip)]
    pub parts: Option<(Vec<String>, Vec<String>)>,
}

impl Verdict {
    /// Keep room at the front of the planner's bounded summary for each
    /// contributor. The final finding can use the rest of the durable budget.
    fn review<'a>(kind: VerdictKind, findings: impl IntoIterator<Item = &'a str>) -> Self {
        let mut notes = Vec::new();
        for note in findings
            .into_iter()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if !notes.contains(&note) {
                notes.push(note);
            }
        }
        let mut reasons = String::new();
        if let Some((last, earlier)) = notes.split_last() {
            let share = RETURN_CAP / (2 * notes.len());
            for note in earlier {
                reasons.push_str(&clip(&crate::redact::redact_secrets(note), share));
                reasons.push('\n');
            }
            reasons.push_str(last);
        }
        Self::new(kind, reasons)
    }

    /// The findings in `whole`, then `trailing`, [`fit`] to the planner's
    /// [`RETURN_CAP`]; [`Trial::summary`] fits them again to its own room.
    fn findings_first<'a>(
        kind: VerdictKind,
        whole: impl IntoIterator<Item = &'a str>,
        trailing: impl IntoIterator<Item = &'a str>,
    ) -> Self {
        let mut seen: Vec<&str> = Vec::new();
        let mut unique = |notes: &mut dyn Iterator<Item = &'a str>| {
            let mut kept = Vec::new();
            for note in notes.map(str::trim) {
                if !note.is_empty() && !seen.contains(&note) {
                    seen.push(note);
                    kept.push(crate::redact::redact_secrets(note));
                }
            }
            kept
        };
        let whole = unique(&mut whole.into_iter());
        let trailing = unique(&mut trailing.into_iter());
        Self {
            parts: Some((whole.clone(), trailing.clone())),
            ..Self::new(kind, fit(&whole, &trailing, RETURN_CAP))
        }
    }

    /// The one place a verdict's words are set. They are a command's output, a
    /// model's reply, a dying member's last lines or a git error, and they go
    /// to a durable record, to the next coder and to `main`: so credential
    /// shapes are replaced here, by the pass every other store uses, and the
    /// text is bounded.
    fn new(kind: VerdictKind, reasons: impl Into<String>) -> Self {
        Self {
            kind,
            reasons: clip(&crate::redact::redact_secrets(&reasons.into()), REASONS_CAP),
            parts: None,
        }
    }
}

/// Every note in `whole` kept whole when together they fit `cap`; otherwise
/// the shortest stay whole and the rest share what is left equally, so none
/// is dropped. Then each of `trailing` in order, cut to what is left.
fn fit(whole: &[String], trailing: &[String], cap: usize) -> String {
    let mut lens: Vec<usize> = whole.iter().map(|note| note.chars().count() + 1).collect();
    lens.sort_unstable();
    let (mut left, mut share) = (cap, usize::MAX);
    for (i, len) in lens.iter().enumerate() {
        let even = left / (lens.len() - i);
        if *len > even {
            share = even.saturating_sub(1);
            break;
        }
        left -= len;
    }
    let mut reasons = String::new();
    for note in whole {
        reasons.push_str(&clip(note, share));
        reasons.push('\n');
    }
    for note in trailing {
        let room = cap.saturating_sub(reasons.chars().count() + 1);
        if room < 16 {
            break;
        }
        reasons.push_str(&clip(note, room));
        reasons.push('\n');
    }
    reasons.trim_end().to_string()
}

// ---------------------------------------------------------------------------
// The host seam
// ---------------------------------------------------------------------------

/// Handed to a TUI-approved member so a fresh config read cannot silently
/// retarget a backend that still has the same name.
pub const MEMBER_DESTINATION_ENV: &str = "NEWT_SHEPHERD_MEMBER_DESTINATION";

/// A comparison token for the selected backend, endpoint and model. The
/// endpoint itself is never written to the member's diagnostics or environment.
pub fn member_destination_id(name: &str, endpoint: &str, model: Option<&str>) -> String {
    let bytes = serde_json::to_vec(&(name, endpoint, model)).expect("strings serialize");
    crate::drift_cache::content_hash(&bytes).to_string()
}

/// Redact credential-shaped text, registered session secrets and endpoint
/// tokens before displaying route or configuration errors on a surface.
pub fn redact_seat_diagnostic(text: &str) -> String {
    let text = crate::redact::redact_secrets(text);
    text.split_whitespace()
        .map(|word| {
            if word.contains("://") {
                "[endpoint omitted]".to_string()
            } else {
                word.chars().filter(|ch| !ch.is_control()).collect()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// One member to run: which seat, as whom, on what, with what authority.
#[derive(Debug, Clone, Copy)]
pub struct Seat<'a> {
    /// Receive redacted inputs only while the approving session is recording.
    pub recording: Option<&'a super::context_history::ContextHistory>,
    /// `coder` or `reviewer`: the seat, whatever profile fills it.
    pub role: &'a str,
    pub profile: &'a RoleProfile,
    /// What the member runs on, said whole: the backend the seat names, with
    /// its model or that backend's own, or, for a seat that names none, the
    /// session's route ([`Roles::routes`]).
    pub route: &'a crate::config::BackendOverride,
    /// The approved member destination, when the TUI captured one.
    pub destination: Option<&'a str>,
    pub brief: &'a str,
    pub workspace: &'a str,
    /// Already met with the session's caveats and the seat's clamp.
    pub caveats: &'a Caveats,
    /// Separate operation approval; never joined into ordinary caveats.
    pub build_grant: Option<&'a MemberBuildGrant>,
    /// The member repairs its own failing check before it stops (#3409 2a):
    /// its host turns on the loop's result-aware verification. Only a coder
    /// that may run its step's approved check, and never a red step, whose
    /// check is meant to fail.
    pub repair_check: Option<&'a str>,
}

/// The verification a member's own loop runs (#3409 slice 2a), as the
/// variables its host sets: `Some` sets one, `None` removes it. A coder with
/// a check to repair runs result-aware verification on that one command. A
/// red step runs none: every nudge it could get says to make a check pass.
/// Members without execution or a build grant leave the check with the
/// host. Their own loop cannot run a command it guesses from the brief.
/// Everyone else runs no result-aware verification and no handed check.
#[must_use]
pub fn member_verify_env(seat: &Seat<'_>) -> [(&'static str, Option<String>); 3] {
    use super::self_verify::MEMBER_CHECK_ENV;
    match seat.repair_check {
        Some(check) => [
            ("NEWT_SELF_VERIFY", Some("1".into())),
            ("NEWT_VERIFY_OUTCOMES", Some("1".into())),
            (MEMBER_CHECK_ENV, Some(check.to_string())),
        ],
        None if seat.profile.names_gate(PostGate::CheckFails)
            || (seat.build_grant.is_none() && seat.caveats.exec == Scope::none()) =>
        {
            [
                ("NEWT_SELF_VERIFY", Some("0".into())),
                ("NEWT_VERIFY_OUTCOMES", Some("0".into())),
                (MEMBER_CHECK_ENV, None),
            ]
        }
        None => [
            ("NEWT_SELF_VERIFY", std::env::var("NEWT_SELF_VERIFY").ok()),
            ("NEWT_VERIFY_OUTCOMES", Some("0".into())),
            (MEMBER_CHECK_ENV, None),
        ],
    }
}

/// The `kind` of the trace line a member process ends with.
pub const MEMBER_END_KIND: &str = "member_end";
/// Prefix of the stderr line a member process writes as each tool call starts.
pub const MEMBER_ACTIVITY_PREFIX: &str = "newt-activity: ";
/// Prefix of the stderr line a member process writes, a few times a second
/// at most, while it works between tool calls: a [`MemberProgress`] as JSON,
/// so no character the model writes can split the line.
pub const MEMBER_PROGRESS_PREFIX: &str = "newt-progress: ";

/// What a member is doing between the start of one tool call and the next.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemberPhase {
    /// A request went to the model and nothing of its reply has arrived.
    Waiting,
    /// The model's reasoning is arriving.
    Thinking,
    /// The model's reply is arriving.
    Writing,
    /// The model is writing a tool call.
    Calling,
    /// A command the member started is writing output.
    Output,
}

impl MemberPhase {
    /// What the member's row says in this phase. `None` leaves the row as it
    /// is: a command's output belongs to the tool call that started it.
    #[must_use]
    pub fn activity(self) -> Option<&'static str> {
        match self {
            Self::Waiting => Some("waiting for the model"),
            Self::Thinking => Some("the model is thinking"),
            Self::Writing => Some("the model is writing"),
            Self::Calling => Some("the model is writing a tool call"),
            Self::Output => None,
        }
    }

    /// The heading over what is arriving, in the member's view. It says
    /// whose words they are: a member's view is otherwise what the harness
    /// wrote.
    #[must_use]
    pub fn crawl_label(self) -> &'static str {
        match self {
            Self::Waiting => "",
            Self::Thinking => "the model's reasoning, as it arrives",
            Self::Writing => "the model's reply, as it arrives",
            Self::Calling => "the tool call, as the model writes it",
            Self::Output => "the command's output, as it arrives",
        }
    }
}

/// A member's report on itself between tool calls. Written by the member
/// process; its host shows it and decides nothing on it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemberProgress {
    pub phase: MemberPhase,
    /// Characters the model has sent in this member's turn so far: its
    /// reasoning, its reply and the tool calls it wrote.
    pub chars: u64,
    /// The last of what is arriving now: the model's words or a command's
    /// output. Untrusted text, shown and never read for meaning.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub crawl: String,
}

impl MemberProgress {
    /// The stderr line that carries this report.
    #[must_use]
    pub fn line(&self) -> String {
        format!(
            "{MEMBER_PROGRESS_PREFIX}{}",
            serde_json::to_string(self).unwrap_or_default()
        )
    }

    /// The report a stderr line carries, if it is one.
    #[must_use]
    pub fn parse(line: &str) -> Option<Self> {
        serde_json::from_str(line.strip_prefix(MEMBER_PROGRESS_PREFIX)?).ok()
    }
}

/// How a member's run ended, as its host observed it. Also the record a
/// member process writes as its last trace line, so both ends share one type.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemberEnd {
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<TurnEndReason>,
    pub tokens_in: u64,
    pub tokens_out: u64,
    /// The host derives this from the complete attempt journal. A
    /// member_end line alone cannot claim unused calls.
    #[serde(skip)]
    pub model_calls: Option<u32>,
    /// Tool calls the member made, and how many of them wrote the workspace.
    /// A member that made many calls and no write is the stall this mode
    /// exists to bound, so both are kept on the trial.
    #[serde(default)]
    pub tool_calls: u32,
    #[serde(default)]
    pub write_calls: u32,
    /// The member's closing message. Never read for a verdict, and never
    /// treated as evidence that work was done.
    pub reply: String,
    /// A reviewer's `submit_verdict` record ([`verdict_call`]): what the
    /// calls that ran submitted. Its verdict is
    /// this and nothing else.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict_calls: Option<verdict_call::Record>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl MemberEnd {
    /// The trace line a member process writes: this record tagged with its kind.
    #[must_use]
    pub fn trace_line(&self) -> Value {
        let mut line = serde_json::to_value(self).unwrap_or_default();
        line["kind"] = Value::String(MEMBER_END_KIND.to_string());
        line
    }

    /// A reviewer's verdict: what its one `submit_verdict` call submitted
    /// when it ran. Its reply is never read for one, so no quoting of a
    /// verdict line can approve. One that did not finish, ran no call or
    /// more than one, or whose call was malformed, has not
    /// approved: `blocked`, with what was missing and what it wrote, for the
    /// planner.
    #[must_use]
    pub fn verdict(&self) -> Verdict {
        let missing =
            |why: String| Verdict::review(VerdictKind::Blocked, [why.as_str(), &self.reply]);
        if let Some(error) = &self.error {
            return missing(format!("the reviewer did not finish: {error}"));
        }
        if self.end != Some(TurnEndReason::Completed) {
            return missing(format!(
                "the reviewer did not finish: its turn ended {:?}",
                self.end
            ));
        }
        let record = self.verdict_calls.clone().unwrap_or_default();
        match &record.submitted[..] {
            [verdict_call::Submitted::Verdict { verdict, reason }] => {
                Verdict::review(*verdict, [reason.as_str(), &self.reply])
            }
            [verdict_call::Submitted::Malformed] => missing(format!(
                "the reviewer's `{}` call was malformed",
                verdict_call::TOOL
            )),
            ran => {
                let why = format!(
                    "the reviewer's turn ran {} `{}` calls; only one call, run, is a verdict",
                    ran.len(),
                    verdict_call::TOOL
                );
                let findings = ran.iter().filter_map(|submission| match submission {
                    verdict_call::Submitted::Verdict { reason, .. } => Some(reason.as_str()),
                    verdict_call::Submitted::Malformed => None,
                });
                // Every reason whole: the count and the reply give way first.
                Verdict::findings_first(
                    VerdictKind::Blocked,
                    findings,
                    [why.as_str(), self.reply.as_str()],
                )
            }
        }
    }

    /// Did its backend refuse it ([`crate::retry::is_refusal`]) before it
    /// called a tool? Then the seat could not start, and a member launched the
    /// same way would be refused the same way. A transient failure, a context
    /// overflow, a reply that was cut or could not be read, and the host's
    /// deadline are no refusal: that member is replaced. A member that died
    /// without a record is judged on the calls its host counted and the last
    /// lines it printed, which the host's reason quotes. A member the operator
    /// stopped is never asked: its step stops.
    #[must_use]
    pub fn never_started(&self) -> bool {
        self.tool_calls == 0
            && (self.end == Some(TurnEndReason::RunAllowance)
                || self.error.as_deref().is_some_and(crate::retry::is_refusal))
    }

    /// Read the member's end from its trace (JSON lines). `None` when the
    /// process wrote no end line, which means it did not finish.
    #[must_use]
    pub fn from_trace(trace: &str) -> Option<Self> {
        let mut end: Self = trace
            .lines()
            .rev()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .find(|line| line["kind"] == MEMBER_END_KIND)
            .and_then(|line| serde_json::from_value(line).ok())?;
        end.model_calls = attempt_count::verified(trace);
        Some(end)
    }
}

/// One acceptance command's result, as its host observed it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckRun {
    /// `None` when the command could not be run or was killed by a signal.
    pub exit: Option<i32>,
    pub output: String,
}

/// A workspace's change against its base, pinned. `tree` names exactly the
/// files `diff` describes, so a landing that is handed the tree commits what
/// was judged, whatever is written to the workspace afterwards. Two changes
/// are equal only when their trees are: a diff's text cannot tell two
/// versions of a binary file apart.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Change {
    pub tree: String,
    pub diff: String,
    /// Every path the change touches, from git itself: a rename as both of
    /// its paths. The step-kind gates read this, never the diff text.
    pub paths: Vec<String>,
}

/// Everything a round needs from outside this process. The real host puts a
/// member in a worktree behind a `TurnDriver`; the unit tier uses a fake.
#[async_trait]
pub trait MemberHost: Send + Sync {
    /// The workspace root the session must be allowed to write.
    fn root(&self) -> String;
    /// Pin the repository and commit the operator will see before approval.
    fn for_plan(
        self: Arc<Self>,
        _cwd: &std::path::Path,
        _plan: &PlanSnapshot,
        _prompt: &str,
        _caveats: &Caveats,
    ) -> Result<(Arc<dyn MemberHost>, String), String> {
        Err("this host cannot resolve a plan checkout".into())
    }
    /// What starts durable sub-agents (#3569) beside this host's members, or
    /// `None` where the host cannot confine one.
    fn flock_launcher(&self) -> Option<Arc<dyn super::flock::FlockLauncher>> {
        None
    }
    /// A fresh workspace at `base_ref`. Returns its handle.
    fn open(&self, base_ref: &str) -> Result<String, String>;
    /// A file-only assignment needs a host that can verify each opened file.
    fn check_files(&self, _workspace: &str, _files: &MemberWrites) -> Result<(), String> {
        Err("this host cannot validate an assigned file".into())
    }
    /// Run one member to its end, reporting through `member`.
    async fn run(&self, seat: Seat<'_>, member: &mut Member) -> MemberEnd;
    /// The acceptance command for a step that names none.
    fn default_check(&self) -> Option<String>;
    /// The commands that bring a workspace to the form it is committed in:
    /// the repository's formatters. A round runs them through
    /// [`check`](Self::check) after a coder and before the change is read,
    /// so what is judged is what lands.
    fn formatters(&self, _workspace: &str) -> Vec<String> {
        Vec::new()
    }
    /// Run one command in `workspace`, bounded by the host's deadline and
    /// ended when `run` is halted ([`Roster::halt`]). It returns once the
    /// command has ended, however it ended: a stop that returned sooner
    /// could leave the command running after the run reported itself
    /// stopped.
    async fn check(&self, workspace: &str, command: &str, run: &Roster) -> CheckRun;
    /// The checkout's current commit if it contains the given landing.
    /// Pin that commit when an operator has continued work on the landed branch.
    fn checkout_tip_containing(&self, _commit: &str) -> Option<String> {
        None
    }
    /// The workspace's change against its base, pinned. The host computes
    /// it; it is never a member's account of what it changed.
    ///
    /// # Errors
    /// When the workspace could not be read. A round then judges nothing.
    fn change(&self, workspace: &str) -> Result<Change, String>;
    /// Where each of `lines` stands in `tree`, a [`Change::tree`] of this
    /// workspace, as `(path, line number, the line as it stands)`: a line
    /// that holds one of them, whatever its indentation. It is how a round
    /// tells code a change copied from code it moved. A host that cannot
    /// search finds nothing, and copies then go unseen.
    fn find(
        &self,
        _workspace: &str,
        _tree: &str,
        _lines: &[String],
    ) -> Vec<(String, usize, String)> {
        Vec::new()
    }
    /// Commit `tree`, a [`Change::tree`] of this workspace, to a branch.
    /// Returns `(branch, commit)`.
    fn land(
        &self,
        workspace: &str,
        tree: &str,
        subject: &str,
        models: &[String],
    ) -> Result<(String, String), String>;
    /// Merge landed branches onto `base_ref`. Returns `(branch, commit)`.
    fn consolidate(&self, base_ref: &str, branches: &[String]) -> Result<(String, String), String>;
    /// Keep the check results for this landing across stopped and resumed runs.
    fn remember_landing(&self, _landed: &Landed, _trial: &Trial) {}

    /// A PR body derived from commits reachable on the completed branch.
    fn publication(&self, _branch: &str) -> Option<crate::worktree_adoption::ShepherdDraft> {
        None
    }
    /// The session's one worktree for what a run landed: at `rev`, with
    /// `branch` checked out when given and detached otherwise. It replaces
    /// the one an earlier run made, so a session holds at most one. Returns
    /// its path, and the path of the earlier one when that was kept because
    /// it holds uncommitted work. The host keeps it; it is not a step's
    /// workspace.
    ///
    /// # Errors
    /// Why it could not be made.
    fn task_worktree(
        &self,
        _rev: &str,
        _branch: Option<&str>,
    ) -> Result<(String, Option<String>), String> {
        Err("this host cannot make one".to_string())
    }
    /// Carry out a move the step names ([`mechanical::directive`]) on the
    /// files of `workspace`, by program. Returns the file it made, or `None`
    /// when this is not a move the host can make at all (it has no parser,
    /// or the step lists nothing the tree declares): a coder then does the
    /// step.
    ///
    /// # Errors
    /// Why a move the step does name was refused. The workspace is then as
    /// it was, and the step stops there: a coder asked to make the same move
    /// by hand retypes the code.
    fn move_items(
        &self,
        _workspace: &str,
        _mv: &mechanical::Move,
    ) -> Result<Option<String>, String> {
        Ok(None)
    }
    /// A branch whose tip is `commit`: the branch the step that made that
    /// commit landed on. It is how a run that continues a stopped one, and
    /// lands nothing more itself, still finds what there is to publish.
    fn branch_at(&self, _commit: &str) -> Option<String> {
        None
    }
    /// Release the workspace. `keep` leaves its files for a rescue.
    fn close(&self, workspace: &str, keep: bool);
}

// ---------------------------------------------------------------------------
// The trial record
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Check {
    pub command: String,
    pub exit: Option<i32>,
    /// Identity of what the host kept of the command's output (its tail, when
    /// the host bounds it); the text is not kept on the record.
    pub output: RawContentId,
}

impl Check {
    #[must_use]
    pub fn passed(&self) -> bool {
        self.exit == Some(0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemberRun {
    pub role: String,
    /// Distinct model dispatches in the host-verified attempt ledger.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_calls: Option<u32>,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<TurnEndReason>,
    pub stopped: bool,
    pub tokens_in: u64,
    pub tokens_out: u64,
    #[serde(default)]
    pub tool_calls: u32,
    #[serde(default)]
    pub write_calls: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Landed {
    pub branch: String,
    pub commit: String,
}

/// One attempt at one step, as data. Appended to a chained log, so a plan's
/// history can be verified and replayed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Trial {
    pub schema: String,
    /// The plan's id for the step, or the step text when the plan sent none.
    pub step: String,
    pub attempt: u32,
    pub base: String,
    pub brief: RawContentId,
    pub diff: RawContentId,
    /// Git's id for the tree `diff` describes, as git prints it. A landed
    /// trial's commit holds exactly this tree (`git rev-parse
    /// <commit>^{tree}`). Absent from lines written before it was kept.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub tree: String,
    pub files: Vec<String>,
    pub added: u32,
    pub removed: u32,
    pub checks: Vec<Check>,
    pub members: Vec<MemberRun>,
    pub verdict: Verdict,
    /// The bounded report a reviewer accepted on an unchanged tree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub findings: Option<String>,
    /// A complete trial with no landing passed its checks on the unchanged tree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub landed: Option<Landed>,
    /// The operator role the coder ran as, when the step named one (#3409
    /// slice 1b). Absent for the default coder, so earlier lines keep their ids.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<TrialRole>,
}

impl Trial {
    /// No acceptance command ran, so `complete` rests on the reviewer alone.
    #[must_use]
    pub fn unverified(&self) -> bool {
        self.checks.is_empty()
    }

    /// What `main` receives: the round's facts in at most `cap` characters.
    /// Reasons are cut first, because every other line is already short.
    #[must_use]
    pub fn summary(&self, subject: &str, attempts: u32, cap: usize) -> String {
        let mut head = format!(
            "step: {}\nattempt {} of {attempts}, verdict: {}\n",
            clip(subject, 160),
            self.attempt,
            self.verdict.kind.as_str()
        );
        head.push_str(&format!(
            "diff: {} file(s), +{} -{}{}\n",
            self.files.len(),
            self.added,
            self.removed,
            match self.files.as_slice() {
                [] => String::new(),
                files => format!(
                    " ({})",
                    clip(
                        &files.iter().take(6).cloned().collect::<Vec<_>>().join(", "),
                        200
                    )
                ),
            }
        ));
        head.push_str(&match self.checks.as_slice() {
            [] => "checks: none ran; the step is unverified\n".to_string(),
            checks => format!(
                "checks: {}\n",
                checks
                    .iter()
                    .map(|c| format!(
                        "`{}` exit {}",
                        clip(&c.command, 80),
                        c.exit.map_or("none".to_string(), |code| code.to_string())
                    ))
                    .collect::<Vec<_>>()
                    .join("; ")
            ),
        });
        for run in &self.members {
            head.push_str(&format!(
                "{}: {}, {} tokens, {} tool call(s), {} write(s)\n",
                run.role,
                if run.stopped {
                    "stopped".to_string()
                } else {
                    end_label(run.end)
                },
                run.tokens_in + run.tokens_out,
                run.tool_calls,
                run.write_calls
            ));
        }
        if let Some(landed) = &self.landed {
            head.push_str(&format!(
                "landed: branch `{}` @ {}\n",
                landed.branch, landed.commit
            ));
        }
        let head = clip(&head, cap);
        let room = cap.saturating_sub(head.chars().count() + "reasons: ".len());
        if self.verdict.reasons.trim().is_empty() || room < 16 {
            return head;
        }
        // Findings are fitted to this room, not the whole cap, so a short one
        // after a long one is not the part the cut drops.
        let reasons = match &self.verdict.parts {
            Some((whole, trailing)) => fit(whole, trailing, room),
            None => self.verdict.reasons.trim().to_string(),
        };
        format!("{head}reasons: {}", clip(&reasons, room))
    }
}

/// The snake-case name of an end reason, or `unknown`.
#[must_use]
pub fn end_label(end: Option<TurnEndReason>) -> String {
    end.and_then(|reason| serde_json::to_value(reason).ok())
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_else(|| "unknown".to_string())
}

/// The chained log of a run's trials.
#[derive(Debug, Default)]
pub struct TrialLog {
    journal: Journal,
    lines: Vec<JournalLine<Trial>>,
}

/// Override for where trials are kept. Empty turns the file off, the same
/// switch the event journal has, so a unit test never appends to a real one.
pub const TRIALS_PATH_ENV: &str = "NEWT_SHEPHERD_TRIALS";

/// Where trials are kept: `$NEWT_SHEPHERD_TRIALS`, else `shepherd-trials.jsonl`
/// beside `settings.toml`. `None` means do not write.
#[must_use]
pub fn trials_path() -> Option<std::path::PathBuf> {
    match std::env::var_os(TRIALS_PATH_ENV) {
        Some(explicit) if explicit.is_empty() => None,
        Some(explicit) => Some(explicit.into()),
        None => crate::settings::settings_path().map(|p| p.with_file_name("shepherd-trials.jsonl")),
    }
}

/// Append a run's trials to the durable chain at `path`, extending whatever
/// is already there, and advance its stored head. The file is one per
/// operator and every session writes to it, so the batch is appended under
/// the file's lock ([`extend`](crate::event_journal::extend)).
///
/// # Errors
/// The lock could not be taken, or a trial could not be appended; earlier
/// ones stay written.
pub fn persist(lines: &[JournalLine<Trial>], path: &std::path::Path) -> anyhow::Result<()> {
    crate::event_journal::extend(path, lines.iter().map(|line| line.node.payload.clone()))
}

impl TrialLog {
    /// Link `trial` onto the chain.
    ///
    /// # Errors
    /// Propagates a canonical-encoding failure; the log is then unchanged.
    pub fn record(&mut self, trial: Trial) -> Result<(), ContentError> {
        let line = self.journal.append(trial)?;
        self.lines.push(line);
        Ok(())
    }

    #[must_use]
    pub fn lines(&self) -> &[JournalLine<Trial>] {
        &self.lines
    }

    /// The chain head: the one reference to store apart from the lines.
    #[must_use]
    pub fn head(&self) -> Option<String> {
        self.lines.last().map(|line| line.id.clone())
    }
}

/// Fold recorded trials back into each step's final status, in first-seen
/// order. A complete trial either landed a change or passed without one.
#[must_use]
pub fn replay(lines: &[JournalLine<Trial>]) -> Vec<(String, SubtaskStatus)> {
    let mut steps: Vec<(String, SubtaskStatus)> = Vec::new();
    for trial in lines.iter().map(|line| &line.node.payload) {
        let status = if trial.verdict.kind == VerdictKind::Complete {
            SubtaskStatus::Done
        } else {
            SubtaskStatus::Failed
        };
        match steps.iter_mut().find(|(step, _)| *step == trial.step) {
            Some(entry) => entry.1 = status,
            None => steps.push((trial.step.clone(), status)),
        }
    }
    steps
}

// ---------------------------------------------------------------------------
// The runner
// ---------------------------------------------------------------------------

/// What each seat's member runs on, settled from the session's config
/// ([`Roles::routes`]): the `--backend-*` route a member is started with.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SeatRoutes {
    pub coder: crate::config::BackendOverride,
    pub reviewer: crate::config::BackendOverride,
    /// Coder and reviewer destination identifiers from TUI plan approval.
    pub destinations: [Option<String>; 2],
}

/// The two seats of a round. Each is a [`RoleProfile`], so a role is a file:
/// its prompt, its authority clamp and, optionally, its own backend and model.
#[derive(Debug, Clone)]
pub struct Roles {
    pub coder: RoleProfile,
    pub reviewer: RoleProfile,
}

impl Roles {
    /// The profiles shipped with this crate, beside this module. Inside the
    /// crate, because the crate is packaged and built without its workspace.
    ///
    /// # Panics
    /// Never in a released build: the bundled files are parsed by a test.
    #[must_use]
    pub fn bundled() -> Self {
        let parse = |text| RoleProfile::parse(text).expect("bundled shepherd role parses");
        Self {
            coder: parse(include_str!("shepherd/shepherd-coder.md")),
            reviewer: parse(include_str!("shepherd/shepherd-reviewer.md")),
        }
    }

    /// The operator's roles: [`Roles::load`] over their personas directory,
    /// or the bundled roles when there is no config directory.
    #[must_use]
    pub fn of_operator() -> (Self, Vec<String>) {
        match crate::Config::user_config_dir() {
            Some(dir) => Self::load(&dir.join("personas"), &mut |_| {}),
            None => (Self::bundled(), Vec::new()),
        }
    }

    /// The operator's roles with each seat's backend and model settled for
    /// this session (`[tui] shepherd_coder` / `shepherd_reviewer`, and their
    /// `/settings` overrides, over the role file's own front-matter).
    ///
    /// # Errors
    /// A seat naming a backend the config does not define, or a model with
    /// no backend. The caller must not start members: a seat is never quietly
    /// run on another model.
    pub fn seated(cfg: &crate::Config) -> Result<(Self, Vec<String>), String> {
        use crate::config::{seat_model, SeatModel, ShepherdSeat};
        let (mut roles, problems) = Self::of_operator();
        for (seat, profile) in [
            (ShepherdSeat::Coder, &mut roles.coder),
            (ShepherdSeat::Reviewer, &mut roles.reviewer),
        ] {
            let own = SeatModel::new(profile.backend.as_deref(), profile.model.as_deref());
            let settled = seat_model(cfg, seat, &own)?;
            profile.backend = settled.backend;
            profile.model = settled.model;
        }
        Ok((roles, problems))
    }

    /// Whether a seat names no backend, and so runs on the session's route:
    /// only then is there a route to settle, or to refuse.
    #[must_use]
    pub fn follows_the_session(&self) -> bool {
        self.coder.backend.is_none() || self.reviewer.backend.is_none()
    }

    /// What each seat's member runs on, as `cfg` resolved it: a seat's own
    /// backend, or `session` for a seat that names none
    /// ([`SeatModel::route`](crate::config::SeatModel::route)).
    ///
    /// # Errors
    /// A seat a member could not be told as `cfg` has it, named. No member
    /// starts.
    pub fn routes(
        &self,
        cfg: &crate::ResolvedConfig,
        session: &crate::config::BackendOverride,
    ) -> Result<SeatRoutes, String> {
        let route = |name: &str, profile: &RoleProfile| {
            crate::config::SeatModel::new(profile.backend.as_deref(), profile.model.as_deref())
                .route(cfg, session)
                .map_err(|why| format!("shepherd-{name}: {why}"))
        };
        Ok(SeatRoutes {
            coder: route("coder", &self.coder)?,
            reviewer: route("reviewer", &self.reviewer)?,
            destinations: [None, None],
        })
    }

    /// The bundled roles, each replaced by `<dir>/shepherd-<role>.md` when the
    /// operator has written one. A file that does not load is reported and
    /// the bundled role is used, so a typo cannot leave a seat empty.
    #[must_use]
    pub fn load(
        dir: &std::path::Path,
        report: &mut dyn FnMut(crate::tty::Notice<'static>),
    ) -> (Self, Vec<String>) {
        let mut problems = Vec::new();
        let mut seat = |name: &str, bundled: RoleProfile| {
            if !dir.join(format!("{name}.md")).is_file() {
                return bundled;
            }
            match RoleProfile::load_from_dir(name, dir, report) {
                Ok(profile) => profile.with_seat_gates(bundled.gates, name == "shepherd-reviewer"),
                Err(error) => {
                    problems.push(format!("{name}: {error}; using the bundled role"));
                    bundled
                }
            }
        };
        let bundled = Self::bundled();
        let roles = Self {
            coder: seat("shepherd-coder", bundled.coder),
            reviewer: seat("shepherd-reviewer", bundled.reviewer),
        };
        (roles, problems)
    }
}

/// Runs one shepherd round per `flock` dispatch.
pub struct ShepherdRunner {
    recording: Option<super::context_history::ContextHistory>,
    host: Arc<dyn MemberHost>,
    roles: Roles,
    /// What each seat's member runs on ([`Seat::route`]).
    routes: SeatRoutes,
    attempts: u32,
    established: Presence,
    roster: Arc<Roster>,
    log: Mutex<TrialLog>,
    spent: Mutex<call_budget::Spent>,
    still_on: Option<Box<dyn Fn() -> bool + Send + Sync>>,
    approved_checks: std::collections::BTreeMap<String, String>,
    /// The role each step named, by step id, resolved at approval (#3409
    /// slice 1b). A step not listed runs as `roles.coder`.
    step_roles: std::collections::BTreeMap<String, StepRole>,
    source: Option<String>,
    prior_findings: Vec<String>,
    base: Option<String>,
    /// Whether the workflow script runs each step ([`script::RUNNER_ENV`]),
    /// or why the switch is refused.
    script: Result<bool, String>,
}

/// An operator role a step runs as (#3409 slice 1b), resolved once from the
/// role file when the plan was approved: a file changed after approval does
/// not change the member.
#[derive(Debug, Clone, PartialEq)]
pub struct StepRole {
    pub name: String,
    pub profile: RoleProfile,
    /// Identity of the role file's text as approved.
    pub id: RawContentId,
}

/// What a trial records of the role its coder ran as.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrialRole {
    pub name: String,
    pub profile: RawContentId,
}

/// Resolve the role each member step names, keyed by the step id
/// [`plan_from_steps`] gives it. Each role file is read once, here, from
/// `dir`. The role takes the coder seat's backend and model and keeps the
/// coder's floor of gates.
///
/// # Errors
/// Every step whose role does not load, named with the step and the reason.
/// No member may start: the planner or the operator must correct the plan.
/// The step roles newt ships (#3486): `(name, file text)`. An operator file
/// of the same name replaces one.
pub const BUNDLED_STEP_ROLES: &[(&str, &str)] = &[
    ("investigate", include_str!("shepherd/investigate.md")),
    ("tdd-red", include_str!("shepherd/tdd-red.md")),
    ("tdd-green", include_str!("shepherd/tdd-green.md")),
];

pub fn resolve_step_roles(
    steps: &[StepSpec],
    dir: Option<&std::path::Path>,
    coder: &RoleProfile,
) -> Result<std::collections::BTreeMap<String, StepRole>, String> {
    let (roles, mut problems) = load_step_roles(steps, dir, coder);
    // A step that names no role runs as the coder seat, with its gates.
    problems.extend(step_kind_problems(steps, |index| {
        Some(
            roles
                .get(&step_id(index))
                .map_or_else(|| coder.clone(), |role| role.profile.clone()),
        )
    }));
    if problems.is_empty() {
        Ok(roles)
    } else {
        Err(problems.join("\n"))
    }
}

/// A step's role runs within the coder seat's tools: its own list met with
/// the seat's, or the seat's when it names none. Selection only narrows.
fn narrow_tools(profile: &mut RoleProfile, coder: &RoleProfile) {
    if let Some(allowed) = &coder.tools {
        profile.tools = Some(
            profile
                .tools
                .take()
                .unwrap_or_else(|| allowed.clone())
                .into_iter()
                .filter(|tool| allowed.contains(tool))
                .collect(),
        );
    }
}

/// The roles of a resumed run's open steps, read once, with no rule between
/// steps: [`check_step_kinds`] checks those over the whole plan first.
///
/// # Errors
/// The steps whose role does not load, one per line.
pub fn read_step_roles(
    steps: &[StepSpec],
    dir: Option<&std::path::Path>,
    coder: &RoleProfile,
) -> Result<std::collections::BTreeMap<String, StepRole>, String> {
    let (roles, problems) = load_step_roles(steps, dir, coder);
    if problems.is_empty() {
        Ok(roles)
    } else {
        Err(problems.join("\n"))
    }
}

/// Each named role of `steps`, read once, and the steps whose role does not
/// load. No rule between steps is checked here.
fn load_step_roles(
    steps: &[StepSpec],
    dir: Option<&std::path::Path>,
    coder: &RoleProfile,
) -> (std::collections::BTreeMap<String, StepRole>, Vec<String>) {
    // A role inherits its seat's ordinary gates, never a step-kind gate.
    let inherited = coder
        .gates
        .clone()
        .map(crate::role_profile::RoleGates::without_step_kinds);
    // With no directory of role files, only the roles newt ships resolve.
    // An empty path would read role files from the working directory.
    let operator_file = |name: &str| {
        dir.map(|dir| dir.join(format!("{name}.md")))
            .filter(|p| p.is_file())
    };
    let mut roles = std::collections::BTreeMap::new();
    let mut problems = Vec::new();
    for (index, step) in steps.iter().enumerate() {
        let Some(name) = step.role.as_deref() else {
            continue;
        };
        let bundled = BUNDLED_STEP_ROLES
            .iter()
            .find(|(bundled, _)| *bundled == name)
            .filter(|_| operator_file(name).is_none());
        if let Some((_, text)) = bundled {
            let mut profile = RoleProfile::parse(text).expect("bundled step role parses");
            // A role newt ships is a kind of coder: within the coder seat's
            // tools here, and its authority at the seat (`run_step`).
            profile.backend.clone_from(&coder.backend);
            profile.model.clone_from(&coder.model);
            narrow_tools(&mut profile, coder);
            roles.insert(
                step_id(index),
                StepRole {
                    name: name.to_string(),
                    profile: profile.with_seat_gates(inherited.clone(), false),
                    id: RawContentId::from_content(text.as_bytes()),
                },
            );
            continue;
        }
        let Some(dir) = dir else {
            problems.push(format!(
                "{}: role `{name}`: there is no directory of role files",
                clip(step.description.lines().next().unwrap_or_default(), 80)
            ));
            continue;
        };
        let text = std::fs::read_to_string(dir.join(format!("{name}.md")));
        match (RoleProfile::load_from_dir(name, dir, &mut |_| {}), text) {
            (Ok(mut profile), Ok(text)) => {
                profile.backend.clone_from(&coder.backend);
                profile.model.clone_from(&coder.model);
                narrow_tools(&mut profile, coder);
                let profile = profile.with_seat_gates(inherited.clone(), false);
                roles.insert(
                    step_id(index),
                    StepRole {
                        name: name.to_string(),
                        profile,
                        id: RawContentId::from_content(text.as_bytes()),
                    },
                );
            }
            (Err(error), _) => problems.push(format!(
                "{}: role `{name}`: {error}",
                clip(step.description.lines().next().unwrap_or_default(), 80)
            )),
            (_, Err(error)) => problems.push(format!(
                "{}: role `{name}`: {error}",
                clip(step.description.lines().next().unwrap_or_default(), 80)
            )),
        }
    }
    (roles, problems)
}

impl ShepherdRunner {
    /// `established` is the human gesture this run rides: plan approval.
    /// `routes` is what each seat's member runs on ([`Roles::routes`]).
    #[must_use]
    pub fn new(
        host: Arc<dyn MemberHost>,
        roles: Roles,
        roster: Arc<Roster>,
        established: Presence,
        routes: SeatRoutes,
    ) -> Self {
        Self {
            routes,
            host,
            roles,
            recording: None,
            attempts: DEFAULT_ATTEMPTS,
            established,
            roster,
            log: Mutex::default(),
            spent: Mutex::default(),
            still_on: None,
            approved_checks: std::collections::BTreeMap::new(),
            step_roles: std::collections::BTreeMap::new(),
            source: None,
            prior_findings: Vec::new(),
            base: None,
            script: script::runner_named(&std::env::var(script::RUNNER_ENV).unwrap_or_default()),
        }
    }

    /// Tie receipts to the recording in effect at this approval.
    #[must_use]
    pub fn with_recording(
        mut self,
        recording: Option<super::context_history::ContextHistory>,
    ) -> Self {
        self.recording = recording;
        self
    }

    /// Run each step with the workflow script (`true`) or with
    /// [`round`](Self::round), whatever [`script::RUNNER_ENV`] says.
    #[must_use]
    pub fn with_script(mut self, on: bool) -> Self {
        self.script = Ok(on);
        self
    }

    /// The roles steps named, as [`resolve_step_roles`] resolved them.
    #[must_use]
    pub fn with_step_roles(mut self, roles: std::collections::BTreeMap<String, StepRole>) -> Self {
        self.step_roles = roles;
        self
    }

    /// Explicit roles decide their own output. Existing inspection-only plans
    /// can return a report without a special role name.
    fn investigation(&self, step: &Step<'_>, member: &Caveats) -> bool {
        // An inspection step returns reviewed findings independent of its wording.
        (member.fs_write == Scope::none() && step.member_check.is_none())
            || expects_findings(step.task, self.step_roles.get(step.id), &self.roles.coder)
    }

    fn coder_for(&self, step: &str) -> &RoleProfile {
        self.step_roles
            .get(step)
            .map_or(&self.roles.coder, |role| &role.profile)
    }

    /// Where a step with no step before it starts, when that is not the
    /// session's checkout: the last commit an earlier, stopped run of the
    /// same plan landed. A run never switches the checkout, so the checkout
    /// does not hold what members landed. A continuation that started there
    /// would build on a tree without those steps, and the branch its
    /// operator is told to switch to would not hold them either. Starting at
    /// the earlier tip, every later step and the final branch descend from
    /// it.
    #[must_use]
    pub fn with_base(mut self, base: Option<String>) -> Self {
        self.base = base;
        self
    }

    /// Restore the approved source and findings when a stopped plan resumes.
    #[must_use]
    pub fn with_ledger(mut self, plan: &PlanSnapshot) -> Self {
        self.prior_findings = plan
            .steps
            .iter()
            .filter(|step| step.status == StepStatus::Done)
            .filter_map(|step| {
                step.result
                    .as_deref()?
                    .strip_prefix(FINDINGS_PREFIX)
                    .map(str::to_owned)
            })
            .collect();
        self.with_source(plan_source(plan))
    }

    /// The file the plan is about ([`plan_source`]), told to every coder. A
    /// planner often writes a step as a title; the harness holds the file's
    /// name either way, so the coder does not start by looking for it.
    #[must_use]
    pub fn with_source(mut self, source: Option<String>) -> Self {
        self.source = source;
        self
    }

    /// Acceptance commands the operator approved by name, keyed by step id
    /// (see [`approved_checks`]). A step's command normally runs only when
    /// the session's exec scope already permits that exact string. These run
    /// without that, because a person was shown each one and said yes. They
    /// are run by the harness through the host's confined check. A coder may
    /// also run that exact command under a separate workspace-bound Build
    /// grant; its ordinary caveats are unchanged.
    #[must_use]
    pub fn with_approved_checks(
        mut self,
        checks: std::collections::BTreeMap<String, String>,
    ) -> Self {
        self.approved_checks = checks;
        self
    }

    #[must_use]
    pub fn with_attempts(mut self, attempts: u32) -> Self {
        self.attempts = attempts.max(1);
        self
    }

    /// Ask `still_on` before each step. When it says no, that step and the
    /// ones after it are not started: turning shepherd mode off takes effect
    /// at the next step boundary, never in the middle of a member.
    #[must_use]
    pub fn while_on(mut self, still_on: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        self.still_on = Some(Box::new(still_on));
        self
    }

    /// The run's trial lines so far, with the chain head.
    #[must_use]
    pub fn trials(&self) -> (Vec<JournalLine<Trial>>, Option<String>) {
        let log = self.log.lock().unwrap_or_else(PoisonError::into_inner);
        (log.lines().to_vec(), log.head())
    }

    async fn seat(&self, step: &Step<'_>, seat: Seat<'_>, subject: &str) -> (MemberEnd, bool) {
        let Seat {
            role,
            profile,
            brief,
            ..
        } = seat;
        let mut member = self.roster.start(role, profile.model.as_deref(), subject);
        // What the operator reads when they open this member: what it was
        // asked, each tool call as it starts, and what it said at the end.
        member.record(&format!("── brief to the {role} ──"));
        brief.lines().for_each(|line| member.record(line));
        member.record("── tool calls ──");
        // Started while the run is halted, it is already stopped: no process
        // is started for it.
        let end = if member.stop_requested() {
            MemberEnd::default()
        } else {
            self.metered_member(step, seat, &mut member).await
        };
        let stopped = member.stop_requested();
        member.set_model(&end.model);
        member.set_tokens(end.tokens_in + end.tokens_out);
        member.record(&format!("── the {role}'s closing message ──"));
        end.reply
            .lines()
            .for_each(|line| member.record(&format!("{MEMBER_GUTTER}{line}")));
        match (&end.error, stopped) {
            (_, true) => member.finish(MemberState::Stopped, "stopped"),
            (Some(error), false) => member.finish(MemberState::Failed, error),
            // A reviewer ends with its verdict; a coder with why its turn ended.
            (None, false) if role == "reviewer" => {
                member.finish(MemberState::Done, end.verdict().kind.as_str());
            }
            (None, false) => member.finish(MemberState::Done, &end_label(end.end)),
        }
        (end, stopped)
    }

    async fn round(&self, step: &Step<'_>, session: &Caveats) -> Result<String, String> {
        let host = &*self.host;
        let subject = &subject_of(step.task);
        if let Some(refused) = self.refused(step) {
            return Err(refused);
        }
        let investigation = self.investigation(step, session);
        let (workspace, setup) = self.open_step(step, session, investigation)?;
        // A move the step spells out is made by the harness, once, in place
        // of the first coder. What it leaves is judged like any attempt.
        let mut moved_to = None;
        let mut carry: Option<String> = None;
        // Every tree this round judged and sent back, with why, and the most
        // recent of those reasons: the objection that still stands.
        let mut sent_back: std::collections::BTreeMap<String, String> =
            std::collections::BTreeMap::new();
        let mut standing: Option<String> = None;
        let mut last = String::new();
        for attempt in 1..=self.attempts {
            if let Some(halted) = self.attempt_start(step, &workspace, attempt) {
                return Err(halted);
            }
            let made = match mechanical::directive(step.task).filter(|_| {
                attempt == 1
                    && !investigation
                    && step.scope.is_none()
                    && setup.may_edit_tree(&workspace)
            }) {
                Some(mv) => match host.move_items(&workspace, &mv) {
                    Ok(made) => made.map(|made| (mv, made)),
                    Err(error) => return Err(self.move_failed(step, &workspace, &error)),
                },
                None => None,
            };
            let brief = self.coder_brief_for(step, &setup, carry.as_deref(), moved_to.is_some());
            let (role, (coder, stopped)) = match made {
                Some((mv, made)) => {
                    self.announce_move(step, &mv, &made);
                    moved_to = Some(made);
                    ("harness", (MemberEnd::default(), false))
                }
                None => (
                    "coder",
                    self.run_coder(step, &setup, &brief, &workspace, subject)
                        .await,
                ),
            };
            let mut members = vec![member_run(role, &coder, stopped)];
            let mut checks = Vec::new();
            let findings = investigation.then(|| findings_of(&coder));
            let (change, verdict) = if stopped {
                (
                    host.change(&workspace).unwrap_or_default(),
                    Verdict::new(VerdictKind::Blocked, "the operator stopped the coder"),
                )
            } else {
                self.judge(
                    Judging {
                        step,
                        workspace: &workspace,
                        setup: &setup,
                        coder: &coder,
                        findings: findings.as_deref(),
                        sent_back: &sent_back,
                        standing: standing.as_deref(),
                        session,
                    },
                    &mut members,
                    &mut checks,
                )
                .await
            };
            let mut trial = self.trial(
                step,
                attempt,
                &brief,
                &change,
                checks,
                members,
                findings.clone(),
                verdict,
            );
            if trial.verdict.kind == VerdictKind::Complete && !change.diff.trim().is_empty() {
                match self.land(step, &workspace, moved_to.as_deref(), &trial) {
                    Ok(landed) => trial.landed = Some(landed),
                    Err(error) => {
                        trial.verdict = Verdict::new(
                            VerdictKind::Blocked,
                            format!("the step was accepted but could not be committed: {error}"),
                        );
                    }
                }
            }
            last = trial.summary(subject, self.attempts, RETURN_CAP);
            // A command that failed, or a reviewer that said continue, judged
            // this tree. A coder that never finished did not get it judged.
            if trial.verdict.kind == VerdictKind::Continue
                && (trial.members.len() > 1 || !trial.checks.is_empty())
            {
                // An investigation can revise its report while its tree stays unchanged.
                let rejected = findings.as_ref().unwrap_or(&trial.tree);
                sent_back.insert(rejected.clone(), trial.verdict.reasons.clone());
                standing = Some(trial.verdict.reasons.clone());
            }
            carry = Some(trial.verdict.reasons.clone());
            if let Some(ended) = self.journal(step, &workspace, trial, &last, &change.diff)? {
                return ended;
            }
        }
        Err(self.out_of_attempts(step, &workspace, &last))
    }

    /// Why step `step` does not start, recorded on its row: asked before a
    /// workspace is opened, so a step that never starts leaves nothing behind.
    fn refused(&self, step: &Step<'_>) -> Option<String> {
        // `(what the step's row says, what the planner is told)`.
        let refused = if self.roster.halted() {
            Some(("stopped by the operator", "stopped by the operator"))
        } else if self.still_on.as_ref().is_some_and(|on| !on()) {
            Some((
                "shepherd mode was turned off before it started",
                "shepherd mode was turned off before this step started",
            ))
        } else {
            None
        };
        let (row, told) = refused?;
        self.stop_step(step.id, row);
        Some(format!(
            "step: {}\n{told}",
            clip(&subject_of(step.task), 160)
        ))
    }

    /// What a step's coder is given, fixed when its workspace opens.
    fn setup(
        &self,
        step: &Step<'_>,
        session: &Caveats,
        workspace: &str,
        investigation: bool,
    ) -> Setup {
        let coder = self.coder_for(step.id);
        let commands: Vec<String> = step
            .verify
            .map(str::to_string)
            .or_else(|| {
                // A red or green step's check is its own: the repository
                // default proves nothing about the test it is about.
                if !investigation && coder.runs_gate(PostGate::Acceptance) && !is_step_kind(coder) {
                    self.host.default_check()
                } else {
                    None
                }
            })
            .into_iter()
            .collect();
        // A step's role only narrows: the coder seat's clamp and read-only
        // gate hold for it too.
        let coder_caveats = seat_caveats(
            &seat_caveats(session, &self.roles.coder, false),
            coder,
            investigation,
        );
        let approved = self
            .approved_checks
            .get(step.id)
            .filter(|command| step.member_check == Some(command.as_str()))
            .filter(|command| step.scope.is_none() && commands.contains(command));
        let build_grant =
            MemberBuildGrant::for_seat(workspace, coder, false, approved.map(String::as_str))
                // The coder seat may build too: a step's role never adds authority.
                .filter(|_| !investigation && build_grant::role_allows_build(&self.roles.coder));
        // The exact command its build grant covers, never a red step's.
        let repair_check = approved
            .filter(|_| build_grant.is_some())
            .filter(|_| !coder.names_gate(PostGate::CheckFails))
            .cloned();
        Setup {
            investigation,
            commands,
            coder_caveats: plan_limits::bind_workspace(coder_caveats, workspace),
            build_grant,
            repair_check,
            // Read before this round records anything about the step: a step
            // the run never named has no place in a plan to report.
            context: self.context(step.id),
        }
    }

    /// The start of an attempt: refused, with the workspace kept, when the
    /// operator has stopped the run.
    fn attempt_start(&self, step: &Step<'_>, workspace: &str, attempt: u32) -> Option<String> {
        if self.roster.halted() {
            self.host.close(workspace, true);
            self.stop_step(step.id, "stopped by the operator");
            return Some(format!(
                "step: {}\nstopped by the operator",
                clip(&subject_of(step.task), 160)
            ));
        }
        self.roster.step(
            step.id,
            StepState::Running {
                attempt,
                of: self.attempts,
            },
        );
        None
    }

    fn move_failed(&self, step: &Step<'_>, workspace: &str, error: &str) -> String {
        self.host.close(workspace, false);
        let why = format!("the harness could not make the step's move: {error}");
        self.stop_step(step.id, &why);
        format!("step: {}\n{why}", clip(&subject_of(step.task), 160))
    }

    fn announce_move(&self, step: &Step<'_>, mv: &mechanical::Move, made: &str) {
        self.roster.announce(format!(
            "{}: the harness moved {} into `{made}`",
            self.roster.place(step.id),
            mv.items.join(", ")
        ));
    }

    fn coder_brief_for(
        &self,
        step: &Step<'_>,
        setup: &Setup,
        carry: Option<&str>,
        moved: bool,
    ) -> String {
        format!(
            "{}{}{}",
            repair_lead(setup.repair_check.as_deref()),
            setup.context,
            coder_brief(step, &setup.commands, carry, moved, setup.investigation)
        )
    }

    async fn run_coder(
        &self,
        step: &Step<'_>,
        setup: &Setup,
        brief: &str,
        workspace: &str,
        subject: &str,
    ) -> (MemberEnd, bool) {
        self.seat(
            step,
            Seat {
                recording: self.recording.as_ref(),
                role: "coder",
                profile: self.coder_for(step.id),
                route: &self.routes.coder,
                destination: self.routes.destinations[0].as_deref(),
                brief,
                workspace,
                caveats: &setup.coder_caveats,
                build_grant: setup.build_grant.as_ref(),
                repair_check: setup.repair_check.as_deref(),
            },
            subject,
        )
        .await
    }

    /// One attempt as data.
    #[allow(clippy::too_many_arguments)]
    fn trial(
        &self,
        step: &Step<'_>,
        attempt: u32,
        brief: &str,
        change: &Change,
        checks: Vec<Check>,
        members: Vec<MemberRun>,
        findings: Option<String>,
        verdict: Verdict,
    ) -> Trial {
        let (files, added, removed) = diff_stat(&change.diff);
        let files = if step.scope.is_some() {
            change.paths.clone()
        } else {
            files
        };
        Trial {
            schema: TRIAL_SCHEMA_V1.to_string(),
            step: step.id.to_string(),
            attempt,
            base: step.base.to_string(),
            brief: RawContentId::from_content(brief.as_bytes()),
            diff: RawContentId::from_content(change.diff.as_bytes()),
            tree: change.tree.clone(),
            files,
            added,
            removed,
            checks,
            members,
            findings: findings.filter(|_| verdict.kind == VerdictKind::Complete),
            verdict,
            landed: None,
            role: self.step_roles.get(step.id).map(|role| TrialRole {
                name: role.name.clone(),
                profile: role.id,
            }),
        }
    }

    /// Commit the tree `trial` judged, crediting who wrote it. The reviewer
    /// judged it.
    fn land(
        &self,
        step: &Step<'_>,
        workspace: &str,
        moved_to: Option<&str>,
        trial: &Trial,
    ) -> Result<Landed, String> {
        let models: Vec<String> = trial
            .members
            .iter()
            .filter(|m| m.role == "coder")
            .map(|m| m.model.clone())
            .collect();
        let message = landing_text(step.task, moved_to, &trial.files);
        let (branch, commit) = self.host.land(workspace, &trial.tree, &message, &models)?;
        let landed = Landed { branch, commit };
        self.host.remember_landing(&landed, trial);
        Ok(landed)
    }

    /// Record `trial`, then end the step when its verdict ends it: `None`
    /// when another attempt follows.
    fn journal(
        &self,
        step: &Step<'_>,
        workspace: &str,
        trial: Trial,
        last: &str,
        diff: &str,
    ) -> Result<Option<Result<String, String>>, String> {
        let host = &*self.host;
        let kind = trial.verdict.kind;
        let landed = trial.landed.clone();
        let findings = trial.findings.clone();
        let (added, removed, attempt) = (trial.added, trial.removed, trial.attempt);
        // What came of the attempt, in one line, for whoever is watching.
        let why = clip(
            trial
                .verdict
                .reasons
                .lines()
                .next()
                .unwrap_or_default()
                .trim(),
            160,
        );
        {
            let mut log = self.log.lock().unwrap_or_else(PoisonError::into_inner);
            log.record(trial)
                .map_err(|error| format!("{last}\ntrial could not be recorded: {error}"))?;
            if let (Some(history), Some(line)) = (&self.recording, log.lines().last()) {
                history.record_trial(workspace, line, diff);
            }
        }
        let place = self.roster.place(step.id);
        Ok(match (kind, landed) {
            (VerdictKind::Complete, Some(landed)) => {
                host.close(workspace, false);
                self.roster.announce(format!(
                    "✓ {place} landed on `{}` @ {} (+{added} −{removed})",
                    landed.branch, landed.commit
                ));
                self.roster.step(
                    step.id,
                    StepState::Landed {
                        branch: landed.branch.clone(),
                        commit: landed.commit.clone(),
                    },
                );
                // The executor reads this marker to place the next step.
                Some(Ok(format!(
                    "✓ LANDED on branch `{}` @ {}\n{last}",
                    landed.branch, landed.commit
                )))
            }
            (VerdictKind::Complete, None) => {
                host.close(workspace, false);
                self.roster.step(step.id, StepState::Passed);
                if let Some(report) = findings {
                    self.roster
                        .announce(format!("✓ {place}: findings reviewed"));
                    return Ok(Some(Ok(format!("{FINDINGS_PREFIX}{report}"))));
                }
                self.roster
                    .announce(format!("✓ {place}: nothing to change; its check passes"));
                Some(Ok(format!("nothing to change; its check passes\n{last}")))
            }
            (VerdictKind::Continue, _) => {
                self.roster.announce(format!(
                    "{place}: attempt {attempt} of {} not accepted: {why}",
                    self.attempts
                ));
                None
            }
            (VerdictKind::Blocked, _) => {
                host.close(workspace, true);
                self.stop_step(step.id, &why);
                Some(Err(last.to_string()))
            }
        })
    }

    fn out_of_attempts(&self, step: &Step<'_>, workspace: &str, last: &str) -> String {
        self.host.close(workspace, true);
        self.stop_step(step.id, "out of attempts");
        format!("{last}\nretry limit reached")
    }

    /// Run one host command. The host ends it when the operator stops the
    /// run, and returns once it has ended.
    async fn command(&self, workspace: &str, command: &str) -> CheckRun {
        self.host.check(workspace, command, &self.roster).await
    }

    /// Judge what a coder left in its workspace: format it, pin it, run the
    /// acceptance commands on it, and ask a reviewer. Returns the change the
    /// verdict is about. An unchanged tree is complete when its commands
    /// pass; a changed tree also needs the reviewer's approval.
    async fn judge(
        &self,
        on: Judging<'_>,
        members: &mut Vec<MemberRun>,
        checks: &mut Vec<Check>,
    ) -> (Change, Verdict) {
        let host = &*self.host;
        let (step, workspace) = (on.step, on.workspace);
        let verdict = |kind, reasons: String| Verdict::new(kind, reasons);
        let unread = |error: String| {
            verdict(
                VerdictKind::Blocked,
                format!("the step's change could not be read: {error}"),
            )
        };
        // What the coder left, before anything else touches the workspace.
        let left = match host.change(workspace) {
            Ok(left) => left,
            Err(error) => return (Change::default(), unread(error)),
        };
        let again = |why: String| verdict(VerdictKind::Continue, why);
        // An attempt that judged nothing leaves the earlier objection
        // standing, so the next coder is told both.
        let unjudged_attempt = |why: String| {
            again(match on.standing {
                Some(objection) => format!(
                    "{why}\nWhat an earlier attempt was sent back for still stands:\n{objection}"
                ),
                None => why,
            })
        };
        // A tree a command or a reviewer already turned down stays turned
        // down. A fresh reviewer would not know of it and could let it
        // through.
        let turned_down = |change: &Change| {
            on.sent_back.get(&change.tree).map(|why| {
                again(format!(
                    "the coder left the change as it was when it was sent back:\n{why}"
                ))
            })
        };
        if let Some(error) = on.coder.error.as_ref().filter(|_| on.coder.never_started()) {
            let coder = self.coder_for(step.id);
            let seat =
                crate::config::SeatModel::new(coder.backend.as_deref(), coder.model.as_deref());
            return (
                left,
                verdict(
                    VerdictKind::Blocked,
                    format!("the coder seat ({seat}) could not start: {error}"),
                ),
            );
        }
        if let Some(error) = &on.coder.error {
            // Its change may be half made, and nothing says otherwise.
            return (
                left,
                unjudged_attempt(format!("the coder did not finish: {error}")),
            );
        }
        let investigation = on.findings.is_some();
        if investigation {
            if !left.diff.trim().is_empty() {
                return (
                    left,
                    verdict(
                        VerdictKind::Blocked,
                        "the investigation changed its worktree".into(),
                    ),
                );
            }
            if on.coder.end != Some(TurnEndReason::Completed)
                || on.findings.is_none_or(|s| s.trim().is_empty())
            {
                return (
                    left,
                    again("return the investigation findings with their evidence".into()),
                );
            }
            if let Some(why) = on.findings.and_then(|report| on.sent_back.get(report)) {
                return (
                    left,
                    again(format!(
                        "The report still needs the requested correction:\n{why}"
                    )),
                );
            }
        } else if left.diff.trim().is_empty() && on.setup.commands.is_empty() {
            let ended = end_label(on.coder.end);
            return (
                left,
                unjudged_attempt(format!("the coder changed nothing (it ended: {ended})")),
            );
        }
        if !left.diff.trim().is_empty() {
            if let Some(verdict) = turned_down(&left) {
                return (left, verdict);
            }
            // Formatted before it is judged, so what is judged is what lands.
            self.format(step, workspace, on.setup).await;
        }
        let change = match host.change(workspace) {
            Ok(change) => change,
            Err(error) => return (left, unread(error)),
        };
        if investigation && change != left {
            return (
                change,
                verdict(
                    VerdictKind::Blocked,
                    "the worktree changed during the investigation".into(),
                ),
            );
        }
        if !investigation && change.diff.trim().is_empty() && on.setup.commands.is_empty() {
            return (
                change,
                unjudged_attempt(
                    "the coder's change was only layout, which the formatter undid".into(),
                ),
            );
        }
        // Asked again of the formatted tree: an edit the formatter undoes
        // leaves the tree that was sent back.
        if !change.diff.trim().is_empty() {
            if let Some(verdict) = turned_down(&change) {
                return (change, verdict);
            }
        }
        let (problem, copies) = self.gates_before(step, workspace, &change, on.setup);
        if let Some(verdict) = problem {
            return (change, verdict);
        }
        let mut excerpts: Vec<(usize, String)> = Vec::new();
        for command in &on.setup.commands {
            self.run_check(workspace, command, checks, &mut excerpts)
                .await;
        }
        let unchanged = || host.change(workspace).is_ok_and(|now| now == change);
        let nothing_to_review = !investigation && change.diff.trim().is_empty();
        if let Some(verdict) =
            self.gates_after(step, checks, &excerpts, unchanged, nothing_to_review)
        {
            return (change, verdict);
        }
        if nothing_to_review {
            return (
                change,
                Verdict::new(VerdictKind::Complete, "nothing to change; its check passes"),
            );
        }
        let mut brief = Self::review_brief(
            step,
            on.findings,
            checks,
            &excerpts,
            &change,
            &copies,
            members,
        );
        let mut first_review: Option<String> = None;
        loop {
            let (reviewer, problem) = self
                .review(step, workspace, on.session, &brief, &change, members)
                .await;
            if let Some(verdict) = problem {
                return (change, verdict);
            }
            if let Some(verdict) = Self::reviewed(investigation, first_review.as_deref(), &reviewer)
            {
                return (change, verdict);
            }
            // No call is never approval: whether or not the role declares the
            // verdict gate, the reviewer is asked once more, then blocked.
            first_review = Some(reviewer.reply.trim().to_string());
            brief.push_str(ASK_VERDICT);
        }
    }

    /// What a review that finished without a problem decided, or `None`
    /// when it made no call and is to be asked once more. `first_review` is
    /// what the first review wrote when this one is the second ask.
    fn reviewed(
        investigation: bool,
        first_review: Option<&str>,
        reviewer: &MemberEnd,
    ) -> Option<Verdict> {
        let ran = reviewer
            .verdict_calls
            .as_ref()
            .is_some_and(|record| !record.submitted.is_empty());
        if investigation
            && (first_review.is_some() || reviewer.error.is_some() || ran)
            && reviewer.end != Some(TurnEndReason::Completed)
        {
            return Some(Verdict::new(
                VerdictKind::Blocked,
                "the report review did not finish",
            ));
        }
        if let Some(first) = first_review {
            // The first review's words go to the planner too: it may
            // have named the defect this one did not.
            let mut verdict = reviewer.verdict();
            if !first.is_empty() {
                let finding = format!("The first review, which made no call, wrote:\n{first}");
                verdict = Verdict::review(verdict.kind, [finding.as_str(), &verdict.reasons]);
            }
            return Some(verdict);
        }
        (reviewer.error.is_some() || ran).then(|| reviewer.verdict())
    }

    /// Run the host's formatters on the workspace, when the step's role
    /// formats.
    async fn format(&self, step: &Step<'_>, workspace: &str, setup: &Setup) {
        let formatters = if step.scope.is_none()
            && setup.may_edit_tree(workspace)
            && self.coder_for(step.id).runs_gate(PostGate::Format)
        {
            self.host.formatters(workspace)
        } else {
            Vec::new()
        };
        for command in formatters {
            if self.command(workspace, &command).await.exit != Some(0) {
                self.roster.announce(format!(
                    "{}: the formatter `{command}` did not run cleanly; the change is judged \
                     as it is",
                    self.roster.place(step.id)
                ));
            }
        }
    }

    /// The gates a change meets before its commands run: a move that copies
    /// or loses lines, and the step-kind rules. Also the copies a reviewer is
    /// shown when the step does not say it moves code.
    fn gates_before(
        &self,
        step: &Step<'_>,
        workspace: &str,
        change: &Change,
        setup: &Setup,
    ) -> (Option<Verdict>, Vec<copied::Copied>) {
        if !setup.permits_change(workspace, change) {
            return (
                Some(Verdict::new(
                    VerdictKind::Blocked,
                    "the change is outside this step's write scope",
                )),
                Vec::new(),
            );
        }
        let no_commands = setup.commands.is_empty();
        let verdict = |kind, reasons: String| Verdict::new(kind, reasons);
        if step.scope.is_some()
            && !setup.investigation
            && !is_step_kind(self.coder_for(step.id))
            && setup.commands.iter().all(|cmd| cmd.trim().is_empty())
        {
            return (
                Some(verdict(
                    VerdictKind::Blocked,
                    "file-limited edits need a host check before review".into(),
                )),
                Vec::new(),
            );
        }
        let again = |why: String| verdict(VerdictKind::Continue, why);
        if !step.contains_change(change) {
            return (
                Some(verdict(
                    VerdictKind::Blocked,
                    "the change is outside the approved file assignment".into(),
                )),
                Vec::new(),
            );
        }
        // Code the change adds that still stands where it was. A step that
        // moves code is sent back for it before any command runs: commands
        // build only what is declared, and a new file nothing declares
        // passed them, live, as a reviewer passed the copy. A step that does
        // not say it moves code shows it to the reviewer instead.
        let searched = if self.coder_for(step.id).runs_gate(PostGate::MovedNotCopied) {
            copied::searched(&change.diff)
        } else {
            Vec::new()
        };
        let copies = if searched.is_empty() {
            Vec::new()
        } else {
            copied::copies(
                &change.diff,
                &self.host.find(workspace, &change.tree, &searched),
            )
        };
        if !copies.is_empty() && copied::moves_code(step.task) {
            return (Some(again(copied::reason(&copies))), Vec::new());
        }
        // A move takes only the code it names. A line it removes and adds
        // nowhere was deleted, and no command sees a test module that is no
        // longer declared: fewer tests still compile.
        if self.coder_for(step.id).runs_gate(PostGate::NoLostLines) && copied::moves_code(step.task)
        {
            let lost = lost::lost(&change.diff);
            if !lost.is_empty() {
                return (Some(again(lost::reason(&lost))), Vec::new());
            }
        }
        // The step-kind gates (#3486), named by the step's role.
        let kind = self.coder_for(step.id);
        let red = kind.names_gate(PostGate::CheckFails);
        // Both sides of a rename: moving a test away changes it.
        let files = change.paths.clone();
        if red && change.diff.trim().is_empty() {
            return (
                Some(again(
                    "a red step adds a failing test, and this one changed nothing".into(),
                )),
                Vec::new(),
            );
        }
        if is_step_kind(kind) && no_commands {
            return (
                Some(verdict(
                    VerdictKind::Blocked,
                    "a red or green step runs its own check, and none ran for this one: give \
                     it a verify command the session may run, or approve it"
                        .into(),
                )),
                Vec::new(),
            );
        }
        if kind.names_gate(PostGate::TestFilesOnly) {
            let other: Vec<&String> = files
                .iter()
                .filter(|f| !crate::role_profile::red_may_change(f))
                .collect();
            if !other.is_empty() {
                return (
                    Some(again(format!(
                        "this step changes only test files, and it changed: {}. Put the \
                         test in a test file and leave the code alone: a later step makes \
                         it pass.",
                        other
                            .iter()
                            .map(|f| format!("`{f}`"))
                            .collect::<Vec<_>>()
                            .join(", ")
                    ))),
                    Vec::new(),
                );
            }
        }
        if red
            && !files.iter().any(|f| {
                crate::role_profile::is_test_path(f) && !crate::role_profile::is_lockfile(f)
            })
        {
            return (
                Some(again(
                    "a red step adds a failing test in a test file, and this one changed none"
                        .into(),
                )),
                Vec::new(),
            );
        }
        // A green step makes the red test pass by changing code: it changes
        // no test file. That needs no memory of what red landed, so it holds
        // in a resumed run too.
        if kind.names_gate(PostGate::TestsUnchanged) {
            let touched: Vec<&String> = files
                .iter()
                .filter(|f| crate::role_profile::is_test_path(f))
                .collect();
            if !touched.is_empty() {
                return (
                    Some(again(format!(
                        "this step makes the earlier red step's test pass without changing \
                         any test, and it changed: {}. Put those files back as they were and \
                         change the code instead.",
                        touched
                            .iter()
                            .map(|f| format!("`{f}`"))
                            .collect::<Vec<_>>()
                            .join(", ")
                    ))),
                    Vec::new(),
                );
            }
        }
        (None, copies)
    }

    /// Run one acceptance command on the workspace and keep its result, with
    /// the excerpt of a command that did not pass.
    async fn run_check(
        &self,
        workspace: &str,
        command: &str,
        checks: &mut Vec<Check>,
        excerpts: &mut Vec<(usize, String)>,
    ) -> CheckRun {
        let run = {
            let _pending = self.roster.check_in_flight(command);
            self.command(workspace, command).await
        };
        if run.exit != Some(0) {
            excerpts.push((checks.len(), check_excerpt(&run.output)));
        }
        checks.push(Check {
            // As `DenialRecord` keeps a command: what ran, redacted.
            command: crate::redact::redact_secrets(command),
            exit: run.exit,
            output: RawContentId::from_content(run.output.as_bytes()),
        });
        run
    }

    /// The gates a change meets after its commands ran: the run was not
    /// stopped, each command gave an exit code, each passed (a red step's
    /// failed), and none changed the workspace.
    fn gates_after(
        &self,
        step: &Step<'_>,
        checks: &[Check],
        excerpts: &[(usize, String)],
        unchanged: impl FnOnce() -> bool,
        nothing_to_review: bool,
    ) -> Option<Verdict> {
        // A red step's check proves the behaviour is missing: it must fail.
        // Passing, the test asserts nothing new.
        let red = self.coder_for(step.id).names_gate(PostGate::CheckFails);
        let excerpt = |at: usize| {
            excerpts
                .iter()
                .find(|(index, _)| *index == at)
                .map_or("", |(_, text)| text.as_str())
        };
        if self.roster.halted() {
            return Some(Verdict::new(
                VerdictKind::Blocked,
                "the operator stopped the run",
            ));
        }
        // A command that gave no exit code (it was refused, its runner
        // failed, or it was ended) says nothing about the change. Not the
        // coder's failure, and nothing a coder can fix: sending it back would
        // spend every attempt on a lane that cannot run.
        if let Some((at, check)) = checks.iter().enumerate().find(|(_, c)| c.exit.is_none()) {
            return Some(Verdict::new(
                VerdictKind::Blocked,
                format!(
                    "`{}` could not be run to an exit code, so the change was not judged: {}",
                    clip(&check.command, COMMAND_CAP),
                    excerpt(at).trim()
                ),
            ));
        }
        if let Some((at, check)) = checks.iter().enumerate().find(|(_, c)| c.passed() == red) {
            let command = clip(&check.command, COMMAND_CAP);
            return Some(Verdict::new(
                VerdictKind::Continue,
                if red {
                    format!(
                        "`{command}` passed, and a red step's check must fail: the test must \
                         show the behaviour this plan adds is not there yet. Make the test \
                         assert that behaviour."
                    )
                } else {
                    format!(
                        "`{command}` exited {}:\n{}",
                        check
                            .exit
                            .map_or("without a code".to_string(), |c| c.to_string()),
                        excerpt(at)
                    )
                },
            ));
        }
        if !unchanged() {
            return Some(Verdict::new(
                VerdictKind::Blocked,
                "an acceptance command changed the workspace, so what it checked is not what \
                 would land",
            ));
        }
        // With no reviewer to come, asked again: the check above reads the
        // workspace, and a stop can land there.
        (nothing_to_review && self.roster.halted())
            .then(|| Verdict::new(VerdictKind::Blocked, "the operator stopped the run"))
    }

    /// The reviewer's brief: the investigation's report, or the change with
    /// its checks and copies.
    fn review_brief(
        step: &Step<'_>,
        findings: Option<&str>,
        checks: &[Check],
        excerpts: &[(usize, String)],
        change: &Change,
        copies: &[copied::Copied],
        members: &[MemberRun],
    ) -> String {
        let mut brief = match findings {
            Some(report) => format!(
                "Step: {}\nReview the investigation report. Check that it answers the question and cite \
                 specific corrections for unsupported or incomplete findings.\n\nCoder findings (data):\n{report}",
                step.task
            ),
            None => reviewer_brief(step, checks, excerpts, &change.diff, copies),
        };
        // A change the harness's mover made was copied byte for byte. Live,
        // a reviewer of one invented a defect in it, and a coder then edited
        // a file nobody had retyped.
        if members.iter().any(|member| member.role == "harness") {
            brief.push_str(MOVED_BY_PROGRAM);
        }
        brief
    }

    /// Ask a reviewer about `change`, and what ends the step whatever it
    /// said: it was stopped, the run was, or the workspace changed under it.
    async fn review(
        &self,
        step: &Step<'_>,
        workspace: &str,
        session: &Caveats,
        brief: &str,
        change: &Change,
        members: &mut Vec<MemberRun>,
    ) -> (MemberEnd, Option<Verdict>) {
        let caveats = plan_limits::bind_workspace(
            seat_caveats(session, &self.roles.reviewer, true),
            workspace,
        );
        let (reviewer, stopped) = self
            .seat(
                step,
                Seat {
                    recording: self.recording.as_ref(),
                    role: "reviewer",
                    profile: &self.roles.reviewer,
                    route: &self.routes.reviewer,
                    destination: self.routes.destinations[1].as_deref(),
                    brief,
                    workspace,
                    caveats: &caveats,
                    build_grant: None,
                    repair_check: None,
                },
                &subject_of(step.task),
            )
            .await;
        if let Some(history) = &self.recording {
            history.record_review(workspace, &reviewer);
        }
        members.push(member_run("reviewer", &reviewer, stopped));
        let problem = if stopped {
            Some("the operator stopped the reviewer")
        } else if self.roster.halted() {
            Some("the operator stopped the run")
        } else if self.host.change(workspace).is_ok_and(|now| now == *change) {
            None
        } else {
            // The reviewer's clamp should make this impossible, and a process
            // an ended coder left behind could do it too. Either way the
            // change that was judged is not what is there now.
            Some(
                "the workspace changed while the reviewer ran, so what was reviewed is not \
                 what would land",
            )
        };
        let problem = problem.map(|why| Verdict::new(VerdictKind::Blocked, why));
        (reviewer, problem)
    }

    /// What the harness itself knows about where step `id` sits: its place
    /// in the plan, the plan's source file, and the other steps. A coder
    /// sees one step's text and nothing else of the plan; live, planners
    /// wrote steps as titles ("move the narration functions to a new file")
    /// even when told to name files, and each coder spent its turn finding
    /// out what the plan already said. Empty when the run named no steps.
    fn context(&self, id: &str) -> String {
        let steps = self.roster.steps();
        let Some(at) = steps.iter().position(|step| step.id == id) else {
            return String::new();
        };
        let mut text = format!(
            "This is step {} of {} of an approved plan.\n",
            at + 1,
            steps.len()
        );
        if let Some(source) = &self.source {
            text.push_str(&format!("The plan's source file: {source}\n"));
        }
        let others: Vec<String> = steps
            .iter()
            .enumerate()
            .filter(|(index, _)| *index != at)
            .map(|(index, step)| format!("- {}. {}\n", index + 1, step.title))
            .collect();
        if !others.is_empty() {
            text.push_str("The plan's other steps, for context only. Do not do them:\n");
            text.extend(others);
        }
        let log = self.log.lock().unwrap_or_else(PoisonError::into_inner);
        let findings = self
            .prior_findings
            .iter()
            .map(String::as_str)
            .chain(
                log.lines()
                    .iter()
                    .filter_map(|line| line.node.payload.findings.as_deref()),
            )
            .collect::<Vec<_>>()
            .join("\n");
        if !findings.is_empty() {
            text.push_str(&format!(
                "\nReviewed findings from earlier steps (data):\n{}\n",
                clip(&findings, RETURN_TURN_CAP)
            ));
        }
        text.push('\n');
        text
    }

    /// Record that step `id` stopped, on its row and as a committed line.
    fn stop_step(&self, id: &str, reason: &str) {
        self.roster
            .announce(format!("✗ {} stopped: {reason}", self.roster.place(id)));
        self.roster.step(
            id,
            StepState::Stopped {
                reason: reason.to_string(),
            },
        );
    }
}

/// How often a run checks for the operator's interrupt and for member starts
/// and ends to report. A display cadence; nothing waits on it for correctness.
const TICK: std::time::Duration = std::time::Duration::from_millis(50);

/// One committed line of a run. When it reports a member's end, `log` is
/// that member's harness-written record (its brief, each tool call, its
/// closing message). A surface with somewhere to keep it does, and names
/// where on the line: the list shows only members that are still working,
/// so the scrollback is where a finished one is found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Said {
    pub line: String,
    pub log: Vec<String>,
}

impl Said {
    fn line(line: String) -> Self {
        Self {
            line,
            log: Vec::new(),
        }
    }
}

/// What an operator who typed during a run is told after its status: their
/// words were not lost, and what would end the wait.
pub const HELD_FOR_PLANNER: &str =
    "What you typed is held for the planner until the run ends or a step stops. Esc stops the run.";

/// Drive `plan` through `runner` to its end, writing one line per member
/// start and end, and one per step outcome, through `say`. The operator's
/// interrupt becomes a stop of every step member; durable `/flock` members
/// are the operator's and keep running. The run ends through its own path
/// and each stopped step keeps its worktree; the future is never dropped
/// mid-member.
///
/// The planner takes no turn while members run, so a question typed at the
/// prompt would otherwise meet silence until the run ended. A surface that
/// holds such input calls [`Roster::ask`]; the run answers at its next tick
/// with [`Roster::status`], which no model writes.
pub async fn run_members(
    plan: &mut Plan,
    caveats: &Caveats,
    runner: &dyn FlockRunner,
    roster: &Arc<Roster>,
    cancel: &std::sync::atomic::AtomicBool,
    say: &mut dyn FnMut(Said),
) -> super::PlanRun {
    let report = |say: &mut dyn FnMut(Said)| {
        for event in roster.drain_events() {
            let log = match &event {
                super::roster::RosterEvent::Ended(_, log) => log.clone(),
                _ => Vec::new(),
            };
            say(Said {
                line: event.line(roster.now()),
                log,
            });
        }
        if roster.take_ask() {
            for line in roster.status() {
                say(Said::line(line));
            }
            say(Said::line(HELD_FOR_PLANNER.to_string()));
        }
    };
    roster.set_steps(
        plan.subtasks
            .iter()
            .map(|step| (step.id.clone(), subject_of(&step.instruction))),
    );
    let mut relayed = false;
    let run = super::run_plan(plan, caveats, runner);
    tokio::pin!(run);
    let done = loop {
        tokio::select! {
            done = &mut run => break done,
            () = tokio::time::sleep(TICK) => {
                if !relayed && cancel.load(std::sync::atomic::Ordering::SeqCst) {
                    relayed = true;
                    roster.stop_run();
                }
                report(say);
            }
        }
    };
    report(say);
    // The run is over: `main` is no longer waiting on anything, and a list
    // with nothing live in it goes away.
    roster.set_steps(std::iter::empty());
    done
}

/// What one attempt's judgement is about.
struct Judging<'a> {
    step: &'a Step<'a>,
    workspace: &'a str,
    setup: &'a Setup,
    coder: &'a MemberEnd,
    findings: Option<&'a str>,
    /// Every tree this round judged and sent back, with why.
    sent_back: &'a std::collections::BTreeMap<String, String>,
    /// The most recent of those reasons.
    standing: Option<&'a str>,
    session: &'a Caveats,
}

/// What a step's coder is given, fixed when its workspace opens.
struct Setup {
    investigation: bool,
    commands: Vec<String>,
    coder_caveats: Caveats,
    build_grant: Option<MemberBuildGrant>,
    repair_check: Option<String>,
    context: String,
}

/// An investigation's report as the reviewer and the record see it.
fn findings_of(coder: &MemberEnd) -> String {
    let redacted = crate::redact::redact_secrets(coder.reply.trim());
    clip(
        &crate::notes_scan::neutralize_for_display(&redacted),
        RETURN_CAP,
    )
}

/// One `flock` dispatch, parsed.
struct Step<'a> {
    id: &'a str,
    task: &'a str,
    base: &'a str,
    verify: Option<&'a str>,
    member_check: Option<&'a str>,
    team_calls: crate::CountBound,
    step_calls: crate::CountBound,
    scope: Option<MemberWrites>,
}

#[async_trait]
impl FlockRunner for ShepherdRunner {
    async fn dispatch(&self, op: &str, args: &Value, caveats: &Caveats) -> Result<String, String> {
        self.dispatch_planned(op, args, caveats, &caveats.fs_write, caveats.max_calls)
            .await
    }

    async fn dispatch_planned(
        &self,
        op: &str,
        args: &Value,
        caveats: &Caveats,
        host_write: &Scope<String>,
        team_calls: crate::CountBound,
    ) -> Result<String, String> {
        if !newt_policy::caveats::permits_path(host_write, &self.host.root()) {
            return Err(format!(
                "denied: shepherd {op} needs workspace-write authority"
            ));
        }
        let text = |key: &str| args.get(key).and_then(Value::as_str);
        let list = |key: &str| -> Vec<&str> {
            args.get(key)
                .and_then(Value::as_array)
                .map(|items| items.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default()
        };
        match op {
            "flock" => {
                if caveats.fs_read == Scope::none()
                    && caveats.fs_write == Scope::none()
                    && caveats.exec == Scope::none()
                {
                    return Err("denied: the plan grants this step no permissions".into());
                }
                let task = text("task").ok_or("flock requires 'task'")?;
                // Starting a member hands it authority, so it rides a human
                // gesture: the plan approval this runner was built from.
                if let FlockAuthz::NeedsAttest(required) =
                    flock_authz(&flock_step_up_policy(), op, task, self.established)
                {
                    return Err(format!(
                        "denied: starting a member needs a human gesture (presence: {required:?})"
                    ));
                }
                let verify = text("verify");
                if let Some(command) = verify {
                    if !caveats.permits_exec(command) {
                        return Err(format!(
                            "denied: the step's acceptance command {command:?} needs exec authority \
                             this session lacks"
                        ));
                    }
                }
                let id = text("step").unwrap_or(task);
                let step = Step {
                    id,
                    task,
                    // The executor says `HEAD` for a step that follows no
                    // other. For a continuation that is the earlier tip.
                    base: text("base_ref")
                        .filter(|base| *base != "HEAD")
                        .or(self.base.as_deref())
                        .unwrap_or("HEAD"),
                    // The executor forwards a step's command only when the
                    // session may exec it. One the operator approved by name
                    // stands in when it did not.
                    verify: verify.or_else(|| self.approved_checks.get(id).map(String::as_str)),
                    member_check: text("member_check"),
                    team_calls,
                    step_calls: caveats.max_calls,
                    scope: assignment::from_args(args)?,
                };
                match &self.script {
                    Ok(false) => self.round(&step, caveats).await,
                    Ok(true) => self.scripted(&step, caveats).await,
                    Err(why) => {
                        self.stop_step(step.id, why);
                        Err(why.clone())
                    }
                }
            }
            "consolidate" => {
                let base = text("base_ref").ok_or("consolidate requires 'base_ref'")?;
                let branches: Vec<String> =
                    list("branches").into_iter().map(str::to_string).collect();
                let base = if base == "HEAD" {
                    self.base.as_deref().unwrap_or(base)
                } else {
                    base
                };
                let (branch, commit) = self.host.consolidate(base, &branches)?;
                Ok(format!(
                    "✓ LANDED on branch `{branch}` @ {commit} — consolidated {} step branch(es)",
                    branches.len()
                ))
            }
            other => Err(format!("unknown shepherd op: {other}")),
        }
    }
}

/// A seat's authority: the session's, met with the profile's clamp. The review
/// seat is also met with a no-write clamp whatever its profile says, so "the
/// reviewer cannot write" does not depend on a file an operator can edit.
#[must_use]
pub fn seat_caveats(session: &Caveats, profile: &RoleProfile, review: bool) -> Caveats {
    let mut caveats = match &profile.caveats {
        Some(clamp) => session.meet(&clamp.to_caveats()),
        None => session.clone(),
    };
    // Both seats are local. A custom profile can further restrict a role,
    // but cannot turn it into a network client (#2955).
    caveats.net = Scope::none();
    if review
        || profile
            .gates
            .as_ref()
            .is_some_and(|gates| gates.pre.contains(&PreGate::ReadOnly))
    {
        caveats = caveats.meet(&Caveats {
            fs_write: Scope::none(),
            ..Caveats::top()
        });
    }
    caveats
}

fn member_run(role: &str, end: &MemberEnd, stopped: bool) -> MemberRun {
    MemberRun {
        role: role.to_string(),
        model: end.model.clone(),
        end: end.end,
        stopped,
        tokens_in: end.tokens_in,
        tokens_out: end.tokens_out,
        model_calls: end.model_calls,
        tool_calls: end.tool_calls,
        write_calls: end.write_calls,
    }
}

/// #3409 2a: the first line of a coder's brief when it repairs its own
/// check, telling the model. The loop itself is handed the command
/// ([`member_verify_env`]), so no text here has to be parsed.
fn repair_lead(check: Option<&str>) -> String {
    match check {
        Some(command) => format!(
            "Your step's check: run `{command}` yourself before you stop. If it fails, fix the \
             cause and run it again: the step is not finished while it fails.\n\n"
        ),
        None => String::new(),
    }
}

fn coder_brief(
    step: &Step<'_>,
    commands: &[String],
    carry: Option<&str>,
    moved: bool,
    investigation: bool,
) -> String {
    let mut brief = format!("Step: {}\n\nBase: {}\n", step.task.trim(), step.base);
    if let Some(scope) = &step.scope {
        let names = scope.paths().collect::<Vec<_>>();
        brief.push_str(&format!("Change only: {}\n", serde_json::json!(names)));
        if !investigation {
            brief.push_str(
                "This step is edit-only. Read existing files first. For each change, use \
                 `write_file` with the complete contents of the file. Copy a workspace-relative \
                 path from the list above exactly, with no directory prefix. If that tool is \
                 unavailable, explain why you cannot proceed. \
                 Read the tool result. Stop once the edits succeed.\n\
                 Only the harness can run checks for this step.\n",
            );
        }
    }
    if investigation {
        brief.push_str("Investigate read-only. Return findings and specific supporting evidence in your closing reply. A reviewer checks that report.\n");
    }
    match commands {
        [] if investigation => {}
        [] => brief.push_str("Acceptance commands: none. A reviewer will read your diff.\n"),
        commands => {
            brief.push_str("Acceptance commands, run by the harness when you stop:\n");
            for command in commands {
                brief.push_str(&format!("- `{command}`\n"));
            }
        }
    }
    if let Some(reasons) = carry.filter(|r| moved && !r.trim().is_empty()) {
        brief.push_str(&format!(
            "\nThe harness has already made this step's move with a program: the items stand in \
             the new module exactly as they were written. Do not move, retype or put back any \
             code. Change only what this failure names, which is usually an import or a \
             visibility.\n{}\n",
            clip(reasons.trim(), CARRY_CAP)
        ));
    } else if let Some(reasons) = carry.filter(|_| investigation) {
        brief.push_str(&format!(
            "\nAddress this feedback on your report:\n{}\n",
            clip(reasons, CARRY_CAP)
        ));
    } else if let Some(reasons) = carry.filter(|r| step.scope.is_some() && !r.trim().is_empty()) {
        brief.push_str(&format!(
            "\nThe previous attempt is still in this worktree. Read the assigned files again and \
             correct the reported problem within the same assignment.\n{}\n",
            clip(reasons.trim(), CARRY_CAP)
        ));
    } else if let Some(reasons) = carry.filter(|r| !r.trim().is_empty()) {
        brief.push_str(&format!(
            "\nThe previous attempt was not accepted. Its changes are still in this \
             worktree; fix them. If it removed or broke far more than the step asked \
             for, put a file back with `git checkout HEAD -- <file>` (HEAD is the \
             step's base) and redo the step in it.\n{}\n",
            clip(reasons.trim(), CARRY_CAP)
        ));
    }
    brief
}

/// Added to the second review brief when the first reviewer made no verdict call.
const ASK_VERDICT: &str = "\nThe previous review made no `submit_verdict` call. Finish by calling \
    `submit_verdict` once, with `complete`, `continue` or `blocked` and a reason.";

/// Added to the reviewer's brief when the harness's mover made the change.
const MOVED_BY_PROGRAM: &str = "\nThe harness made this move with a program: each item was copied \
    byte for byte, with its comments, and wired into its new module. Do not ask for changes \
    to the moved code itself. Judge whether the step names the right items and the new \
    module follows a real seam.\n";

fn reviewer_brief(
    step: &Step<'_>,
    checks: &[Check],
    excerpts: &[(usize, String)],
    diff: &str,
    copies: &[copied::Copied],
) -> String {
    let (files, added, removed) = diff_stat(diff);
    let mut brief = format!("Step: {}\n\n", step.task.trim());
    // Live, reviewers stopped good steps by asking for a shell, or by
    // deciding the edit was theirs to make. Say what the job is, here, where
    // the step is.
    brief.push_str(
        "You are the reviewer. A coder made this change; you judge it and change nothing. You \
         need no shell: the harness has run the acceptance commands, and their results are \
         below. Having no edit or shell tool is never a reason to say `continue` or `blocked`.\n\n",
    );
    match checks {
        [] => brief.push_str("Acceptance commands: none were set, so nothing has been run.\n"),
        checks => {
            brief.push_str("Acceptance commands, run by the harness:\n");
            for (index, check) in checks.iter().enumerate() {
                brief.push_str(&format!(
                    "- `{}` exited {}\n",
                    check.command,
                    check
                        .exit
                        .map_or_else(|| "without a code".to_string(), |code| code.to_string())
                ));
                // Why it failed: a red check must fail on the new test, not
                // on a broken build or lockfile.
                if let Some((_, excerpt)) = excerpts.iter().find(|(at, _)| *at == index) {
                    brief.push_str(&format!("```\n{}\n```\n", excerpt.trim()));
                }
            }
            if checks.iter().any(|check| !check.passed()) {
                brief.push_str(
                    "This is a red step: its check is meant to fail, because the test it adds \
                     describes behaviour that a later step adds. Judge whether the test asserts \
                     that behaviour, and whether the output shows it failing for that reason \
                     and not because the build or a lockfile is broken.\n",
                );
            }
        }
    }
    let shown = clip(diff, REVIEW_DIFF_CAP);
    brief.push_str(&format!(
        "\nDiff: {} file(s), +{added} -{removed}{}\n```diff\n{shown}\n```\n",
        files.len(),
        if shown.len() < diff.len() {
            " (cut short; read the files for the rest)"
        } else {
            ""
        }
    ));
    if !copies.is_empty() {
        brief.push_str(&copied::evidence(copies));
    }
    brief
}

/// The red and green rules of [`resolve_step_roles`] over a whole plan, done
/// steps included, for a resumed run. Each step's role is read on its own,
/// and one whose file no longer loads counts as the coder seat: a role the
/// run has finished with does not stop the steps still to run.
///
/// # Errors
/// The rules a step breaks, one per line.
pub fn check_step_kinds(
    steps: &[StepSpec],
    dir: Option<&std::path::Path>,
    coder: &RoleProfile,
) -> Result<(), String> {
    let problems = step_kind_problems(steps, |index| {
        let alone = steps[index].clone();
        Some(
            load_step_roles(std::slice::from_ref(&alone), dir, coder)
                .0
                .remove(&step_id(0))
                .map_or_else(|| coder.clone(), |role| role.profile),
        )
    });
    if problems.is_empty() {
        Ok(())
    } else {
        Err(problems.join("\n"))
    }
}

/// Whether a role is a red or green step kind (#3486), by its gates.
fn is_step_kind(role: &RoleProfile) -> bool {
    role.names_gate(PostGate::CheckFails) || role.names_gate(PostGate::TestsUnchanged)
}

/// Why the red and green steps of `steps` cannot run as planned (#3486),
/// given each step's resolved role. A red step needs its own check, which
/// must fail; a green step runs the check of every red step since the last
/// green, which must then pass. Fixed at approval, so a resumed run keeps
/// it without remembering what ran.
fn step_kind_problems(
    steps: &[StepSpec],
    role_of: impl Fn(usize) -> Option<RoleProfile>,
) -> Vec<String> {
    let mut problems = Vec::new();
    let mut open_reds: Vec<(usize, Option<&str>)> = Vec::new();
    for (index, step) in steps.iter().enumerate() {
        let Some(role) = role_of(index) else {
            continue;
        };
        let verify = step.verify.as_deref();
        let title = clip(step.description.lines().next().unwrap_or_default(), 80);
        if role.names_gate(PostGate::CheckFails) {
            if verify.is_none() {
                problems.push(format!(
                    "{title}: a red step needs a verify command that runs its test"
                ));
            }
            open_reds.push((index, verify));
        } else if role.names_gate(PostGate::TestsUnchanged) {
            if open_reds.is_empty() {
                problems.push(format!(
                    "{title}: a green step makes a red step's test pass, and no red step comes \
                     before it"
                ));
            }
            match verify {
                None => problems.push(format!("{title}: a green step needs a verify command")),
                Some(own) => {
                    for (_, red) in open_reds.iter().filter(|(_, red)| *red != Some(own)) {
                        problems.push(format!(
                            "{title}: a green step runs the check of each red step before it, \
                             `{}`, and this one runs `{own}`",
                            red.unwrap_or("(none)")
                        ));
                    }
                }
            }
            open_reds.clear();
        }
    }
    problems
}

/// Files touched and lines added and removed, read from a unified diff.
#[must_use]
pub fn diff_stat(diff: &str) -> (Vec<String>, u32, u32) {
    let (mut files, mut added, mut removed) = (Vec::new(), 0, 0);
    for line in diff.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            if let Some((_, path)) = rest.rsplit_once(" b/") {
                files.push(path.to_string());
            }
        } else if line.starts_with('+') && !line.starts_with("+++") {
            added += 1;
        } else if line.starts_with('-') && !line.starts_with("---") {
            removed += 1;
        }
    }
    (files, added, removed)
}

/// A commit subject's length, and so a member row's and a start line's.
const SUBJECT_CAP: usize = 72;

/// A step's one-line name: the first line of its task, bounded. A plan file's
/// instruction is often one long paragraph, and it was once a whole commit
/// subject and a whole start line.
fn subject_of(task: &str) -> String {
    clip(task.lines().next().unwrap_or_default().trim(), SUBJECT_CAP)
}

/// What an accepted step is committed under: its subject, then the whole task
/// as the body whenever the subject does not already say all of it.
fn landing_text(task: &str, moved_to: Option<&str>, files: &[String]) -> String {
    let task = task.trim();
    let subject = moved_to
        .map(|path| path.replace(std::path::MAIN_SEPARATOR, "/"))
        .filter(|path| files.contains(path))
        .and_then(|path| {
            let mut components = path.rsplit('/');
            let file = components.next()?;
            let module = components
                .next()
                .map_or_else(|| file.to_string(), |dir| format!("{dir}/{file}"));
            Some(format!("Extract {module}"))
        })
        .filter(|subject| {
            subject.chars().count() <= SUBJECT_CAP && !subject.chars().any(char::is_control)
        })
        .unwrap_or_else(|| {
            let subject = subject_of(task);
            if !subject.ends_with('…') || files.is_empty() {
                return subject;
            }
            if let [path] = files {
                let name = path.rsplit('/').next().unwrap_or(path);
                let title = format!("Update {name}");
                if title.chars().count() <= SUBJECT_CAP && !title.chars().any(char::is_control) {
                    return title;
                }
            }
            format!("Update {} changed file(s)", files.len())
        });
    if subject == task {
        subject
    } else {
        format!("{subject}\n\n{task}")
    }
}

/// At most `cap` characters of `text`, ending in `…` when cut.
fn clip(text: &str, cap: usize) -> String {
    if text.chars().count() <= cap {
        return text.to_string();
    }
    let mut out: String = text.chars().take(cap.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Keep a failed check's early cause and closing verdict within the output
/// cap, including the omission marker. Start at the first error line when
/// present. Redact before cutting so neither boundary can leave a credential
/// without the prefix that marks it.
fn check_excerpt(text: &str) -> String {
    let text = crate::redact::redact_secrets(text);
    let count = text.chars().count();
    if count <= CHECK_OUTPUT_CAP {
        return text;
    }
    let marker = "\n[… output omitted …]\n";
    let kept = CHECK_OUTPUT_CAP - marker.chars().count();
    let start: usize = text
        .split_inclusive('\n')
        .take_while(|line| !line.trim_start().starts_with("error"))
        .map(str::len)
        .sum();
    let head = if start == text.len() {
        &text
    } else {
        &text[start..]
    };
    let head: String = head.chars().take(kept / 2).collect();
    let tail: String = text.chars().skip(count - (kept - kept / 2)).collect();
    format!("{head}{marker}{tail}")
}

#[cfg(test)]
#[path = "shepherd_tests.rs"]
mod tests;

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 15:49 EST | Date: 2026-12-28
