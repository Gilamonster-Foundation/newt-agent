//! Scheduled context — the `scheduled` context feature (Step 26.6b, #586).
//!
//! A "compiled per-step view": instead of leaning on an ever-growing chat
//! buffer, the model keeps an ORDERED plan of steps (each Todo / Active / Done)
//! and a compiled `<plan>` checklist is injected at the head of every turn. The
//! model maintains it with `update_plan` (send the full ordered list each time,
//! each step tagged pending/in_progress/completed), so it stays oriented around
//! its plan's progress rather than re-deriving it from a long transcript.
//!
//! Pure in-memory + deterministic (a `Vec`, no clock/uuid), so the whole feature
//! unit-tests with zero network/fs. Mirrors `scratchpad.rs`: a `&self`
//! interior-mutability trait + an in-memory impl. The plan is task-specific →
//! cleared on `/new`.
//!
//! Out of scope (a future enhancement): actually RESETTING the rolling window
//! around the compiled view. v1 injects the `<plan>` view alongside the normal
//! window rather than replacing it — honest + non-invasive.

pub use super::selected_target::PinnedTarget;
use serde::{Deserialize, Serialize};
use std::sync::Mutex;

/// A plan step's progress.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum StepStatus {
    Todo,
    Active,
    Done,
}

/// One step in the plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Step {
    pub description: String,
    pub status: StepStatus,
    /// The command whose exit code shows this step is done (#3370). The same
    /// field, by the same name, as [`crate::plan::Subtask::verify`]: a plan
    /// handed to members is lowered into subtasks, and this is what it carries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify: Option<String>,
    /// What carrying out this step left behind, written by the harness when a
    /// member did the work (#3370): the branch and commit it landed on, or
    /// why it stopped. The same field as [`crate::plan::Subtask::result`]. It
    /// is how the planner receives a member's return without being asked
    /// anything: the `<plan>` block at the head of its next turn shows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
    /// The operator role a member carries this step out as (#3409 slice 1b):
    /// the name of a role file in the operator's personas directory. `None`
    /// is the default coder. The planner names it; approval resolves it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
}

impl Step {
    /// A step with no acceptance command and no result yet.
    #[must_use]
    pub fn new(description: impl Into<String>, status: StepStatus) -> Self {
        Self {
            description: description.into(),
            status,
            verify: None,
            result: None,
            role: None,
        }
    }
}

/// A serializable full-state snapshot of the plan ledger (#715). Persisted onto
/// the conversation row so an interrupt + auto-resume can re-hydrate the
/// in-memory ledger EXACTLY — the ordered steps AND each step's done/active
/// status — instead of rebuilding it empty (which loses the `<plan>` block and
/// `plan_get` after a resume). The active step is encoded by its
/// [`StepStatus::Active`] marker, so the snapshot carries no separate index to
/// drift out of sync.
///
/// Unlike [`StepLedger::set_plan`] (which takes bare step strings and RESETS
/// every status — the first step Active, the rest Todo), a snapshot/restore
/// round-trip preserves which steps are Done and which is Active.
///
/// Additive + **working memory, not provenance**: it rides the conversation row
/// (never a turn), is kept OUT of the §6 content chain, and an empty snapshot is
/// skipped on serialize so it never bloats the on-disk file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanSnapshot {
    /// Working directory and Git revision the planner selected for members.
    /// Resolve both inside the session's authority before offering the plan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_ref: Option<String>,
    /// Pinned source, preserved independently of step status and plan rewrites.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<PinnedTarget>,
    /// Optional worktree-relative edit limit. Selection evidence in `target`
    /// alone never authorizes or restricts an edit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_paths: Option<super::shepherd::MemberWrites>,
    /// The planner asks to drop `target_paths` (#4062). The list stands until
    /// the operator agrees at plan approval.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub lift_target_paths: bool,
    /// The ordered steps with each one's status. `#[serde(default)]` so the
    /// historically-true empty backfill (`{}`) on an older db parses cleanly.
    #[serde(default)]
    pub steps: Vec<Step>,
}

impl PlanSnapshot {
    /// Whether the snapshot holds no steps (the OFF/empty case — used by the
    /// record's `skip_serializing_if` and the resume banner).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }
    /// Number of steps in the snapshot.
    #[must_use]
    pub fn len(&self) -> usize {
        self.steps.len()
    }

    /// Strip terminal display filters before showing open checks for approval.
    /// Finished steps retain the command that actually ran.
    pub fn prepare_verify_commands(&mut self) -> bool {
        let mut changed = false;
        for command in self
            .steps
            .iter_mut()
            .filter(|step| step.status != StepStatus::Done)
            .filter_map(|step| step.verify.as_mut())
        {
            let len = super::shepherd::verify::without_output_trim(command).len();
            if len < command.len() {
                command.truncate(len);
                changed = true;
            }
        }
        changed
    }
}

/// Max steps a plan may hold (a guard; extra steps are dropped on set).
pub(crate) const MAX_STEPS: usize = 30;
/// Per-step description cap in the `<plan>` view.
pub(crate) const STEP_DESC_CAP: usize = 200;
/// Whole-block char cap so a long plan can never blow the send budget.
pub(crate) const PLAN_TOTAL_CAP: usize = 3_000;

/// A session store for the ordered plan (Step 26.6b). `&self` methods (interior
/// mutability) so one shared `&dyn StepLedger` serves both the per-turn `<plan>`
/// injection and the update_plan tool. Task-specific → cleared on `/new`.
pub trait StepLedger: Send + Sync {
    /// Replace the plan with a fresh ordered list — the first step becomes
    /// Active, the rest Todo. Blank descriptions are dropped; capped at
    /// [`MAX_STEPS`]. Returns the number of steps actually set.
    fn set_plan(&self, steps: &[String]) -> usize;
    /// Mark the Active step Done and activate the next Todo. Returns the new
    /// active step's description, or `None` when the plan is complete/empty.
    fn advance(&self) -> Option<String>;
    /// A snapshot of the steps (for the `<plan>` block).
    fn steps(&self) -> Vec<Step>;
    /// Total steps (for `/context stats`).
    fn count(&self) -> u64;
    /// Completed steps (for `/context stats`).
    fn done_count(&self) -> u64;
    /// Drop the plan (`/new`).
    fn clear(&self);
    /// A full-state [`PlanSnapshot`] for persistence/resume (#715): the ordered
    /// steps with each one's status, so a later [`Self::restore`] reinstates the
    /// ledger EXACTLY (unlike [`Self::set_plan`], which resets every status).
    fn snapshot(&self) -> PlanSnapshot;
    /// Restore the ledger from a [`PlanSnapshot`] (#715) — replaces the steps
    /// and their statuses verbatim (a full clear + replace, the inverse of
    /// [`Self::snapshot`]). An empty snapshot leaves the ledger empty.
    fn restore(&self, snap: &PlanSnapshot);
}

/// In-memory, session-scoped [`StepLedger`] — pure (no fs). A `Vec` in plan
/// order; deterministic (no clock/uuid) for stable tests.
#[derive(Default)]
pub struct SessionStepLedger {
    state: Mutex<CurrentPlan>,
}

#[derive(Default)]
struct CurrentPlan {
    plan: PlanSnapshot,
    // In-memory mount only. Never serialized into a plan or conversation.
    mount: u64,
}

impl SessionStepLedger {
    /// Read the current plan and progress under the same lock. The display
    /// receives only labels and states, even if the plan carries commands,
    /// results or a pinned workspace. Setting the same list again starts
    /// a fresh instance for presentation.
    pub fn display_plan(&self) -> (u64, Vec<(String, StepStatus)>) {
        let current = self.state.lock().unwrap();
        let rows = current
            .plan
            .steps
            .iter()
            .map(|s| (s.description.clone(), s.status))
            .collect();
        (current.mount, rows)
    }
}

impl StepLedger for SessionStepLedger {
    fn set_plan(&self, steps: &[String]) -> usize {
        let mut built: Vec<Step> = steps
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .take(MAX_STEPS)
            .map(|s| Step::new(s, StepStatus::Todo))
            .collect();
        if let Some(first) = built.first_mut() {
            first.status = StepStatus::Active;
        }
        let n = built.len();
        let mut current = self.state.lock().unwrap();
        current.mount += 1;
        current.plan.steps = built;
        n
    }

    fn advance(&self) -> Option<String> {
        let mut state = self.state.lock().unwrap();
        let steps = &mut state.plan.steps;
        // Finish the current Active step (if any).
        if let Some(active) = steps.iter_mut().find(|s| s.status == StepStatus::Active) {
            active.status = StepStatus::Done;
        }
        // Activate the next Todo, if one remains.
        if let Some(next) = steps.iter_mut().find(|s| s.status == StepStatus::Todo) {
            next.status = StepStatus::Active;
            Some(next.description.clone())
        } else {
            None
        }
    }

    fn steps(&self) -> Vec<Step> {
        self.state.lock().unwrap().plan.steps.clone()
    }
    fn count(&self) -> u64 {
        self.state.lock().unwrap().plan.steps.len() as u64
    }
    fn done_count(&self) -> u64 {
        self.state
            .lock()
            .unwrap()
            .plan
            .steps
            .iter()
            .filter(|s| s.status == StepStatus::Done)
            .count() as u64
    }
    fn clear(&self) {
        let mut current = self.state.lock().unwrap();
        current.mount += 1;
        current.plan = PlanSnapshot::default();
    }
    fn snapshot(&self) -> PlanSnapshot {
        self.state.lock().unwrap().plan.clone()
    }
    fn restore(&self, snap: &PlanSnapshot) {
        let mut current = self.state.lock().unwrap();
        // Restoring a result or normalizing a verification command
        // updates the existing plan without disturbing a reader.
        if !current
            .plan
            .steps
            .iter()
            .map(|s| &s.description)
            .eq(snap.steps.iter().map(|s| &s.description))
        {
            current.mount += 1;
        }
        current.plan = snap.clone();
    }
}

fn truncate(s: &str, cap: usize) -> String {
    if s.chars().count() <= cap {
        s.to_string()
    } else {
        let head: String = s.chars().take(cap).collect();
        format!("{head}[…]")
    }
}

/// Render the compiled `<plan>` checklist injected at the head of a turn (Step
/// 26.6b). `None` when the plan is empty — the OFF/empty bit-for-bit guarantee
/// (mirror `scratchpad::build_state_block`). `✓` done, `→` active, `☐` todo.
pub(crate) fn build_plan_block(ledger: &dyn StepLedger, total_cap: usize) -> Option<String> {
    let steps = ledger.steps();
    if steps.is_empty() {
        return None;
    }
    let mut body = String::from("<plan>\n");
    let plan = ledger.snapshot();
    if plan.cwd.is_some() || plan.base_ref.is_some() {
        body.push_str(&format!(
            "Member checkout (proposed): {} @ {}\n",
            truncate(plan.cwd.as_deref().unwrap_or("session cwd"), STEP_DESC_CAP),
            truncate(
                plan.base_ref.as_deref().unwrap_or("default revision"),
                STEP_DESC_CAP
            )
        ));
    }
    if let Some(files) = &plan.target_paths {
        body.push_str(&format!(
            "Proposed member edits only in {}\n",
            serde_json::json!(files)
        ));
        if plan.lift_target_paths {
            body.push_str("Removing this limit is proposed; the operator decides\n");
        }
    }
    if let Some(target) = plan.target {
        body.push_str(&format!(
            "Selected source (agent data): {}\n",
            target.label()
        ));
    }
    for (i, step) in steps.iter().enumerate() {
        let mark = match step.status {
            StepStatus::Done => "✓",
            StepStatus::Active => "→",
            StepStatus::Todo => "☐",
        };
        let piece = format!(
            "{mark} {}. {}\n",
            i + 1,
            truncate(&step.description, STEP_DESC_CAP)
        );
        // A step's acceptance command and what a member left behind ride
        // under it. A plan with neither renders exactly as it always did.
        let mut piece = piece;
        if let Some(verify) = step
            .verify
            .as_deref()
            .filter(|_| step.status != StepStatus::Done)
        {
            piece.push_str(&format!(
                "     verify: {}\n",
                truncate(verify, STEP_DESC_CAP)
            ));
        }
        if let Some(result) = &step.result {
            piece.push_str(&format!(
                "     result: {}\n",
                truncate(result, STEP_DESC_CAP)
            ));
        }
        if body.chars().count() + piece.chars().count() + "</plan>".len() > total_cap {
            body.push_str("[… plan truncated to fit the budget …]\n");
            break;
        }
        body.push_str(&piece);
    }
    body.push_str("</plan>");
    Some(body)
}

/// TUI-facing entry: the compiled `<plan>` block with the default cap (Step
/// 26.6b). `None` when the plan is empty.
pub fn plan_block(ledger: &dyn StepLedger) -> Option<String> {
    build_plan_block(ledger, PLAN_TOTAL_CAP)
}

/// A COMPACT per-round re-seat pointer — the active step index + progress on one line.
///
/// `None` unless a MULTI-STEP plan is in progress (≥2 steps and an Active step
/// remains). This is the conditional re-seat validated by the dgx1 12-step A/B
/// (re-seat **12/12** vs baseline **8/12** under drift; see
/// `docs/research/weak-model-plan-mode-findings.md`): the round-0 `<plan>`
/// snapshot goes stale across the up-to-N tool rounds, so a weak model "loses
/// track of its plan over time". Re-showing the active step index each round keeps
/// it on course at a fraction of the token cost of re-injecting the full `<plan>`
/// (which mildly *hurt* on no-drift tasks). Gated to multi-step in-progress plans
/// so trivial/single-step turns pay nothing. Descriptions remain in the source
/// plan; repeating agent-authored claims here would promote them to host guidance.
#[must_use]
pub fn plan_reseat_pointer(
    ledger: &dyn StepLedger,
    exposure: &super::tools::ExposureSettings,
) -> Option<String> {
    let steps = ledger.steps();
    if steps.len() < 2 {
        return None; // no plan, or a single-step plan that needs no re-seat
    }
    let target = ledger
        .snapshot()
        .target
        .map(|t| format!(" Selected source (agent data): {}.", t.label()))
        .unwrap_or_default();
    let active = steps.iter().position(|s| s.status == StepStatus::Active)?;
    let done = steps
        .iter()
        .filter(|s| s.status == StepStatus::Done)
        .count();
    Some(super::workflow_guidance(
        format!(
        "[Plan progress: {done}/{} done (agent-maintained, advisory). ACTIVE \u{2192} step {}. \
         Continue this step when it still matches the operator's request.{target}]",
        steps.len(),
        active + 1
    ),
        exposure,
    ))
}

/// The operator's one-row view of an `update_plan` that moved an EXISTING
/// plan along: `step 3 of 7: extract denials.rs`, or `plan complete: 7 of 7
/// done` once every step is done. `None` when the plan is new or its steps
/// were rewritten — the full `<plan>` block is the right view then — and
/// when nothing is active. Pure; the executor shows this in place of the
/// block the model still receives.
///
/// "The same plan" means the same ordered descriptions: a tick moves only
/// statuses, a rewrite changes words, and a rewrite deserves the block.
#[must_use]
pub fn step_change_line(before: &PlanSnapshot, after: &PlanSnapshot) -> Option<String> {
    if before.is_empty() || !same_plan(before, after) {
        return None;
    }
    let total = after.len();
    let done = after
        .steps
        .iter()
        .filter(|s| s.status == StepStatus::Done)
        .count();
    match after
        .steps
        .iter()
        .position(|s| s.status == StepStatus::Active)
    {
        Some(active) => Some(format!(
            "step {} of {total}: {}",
            active + 1,
            truncate(&after.steps[active].description, STEP_DESC_CAP)
        )),
        None if done == total => Some(format!("plan complete: {done} of {total} done")),
        None => None,
    }
}

fn same_plan(a: &PlanSnapshot, b: &PlanSnapshot) -> bool {
    a.cwd == b.cwd
        && a.base_ref == b.base_ref
        && a.target == b.target
        && a.target_paths == b.target_paths
        && a.len() == b.len()
        && a.steps
            .iter()
            .zip(&b.steps)
            .all(|(x, y)| x.description == y.description)
}

/// Whether this `update_plan` produced a multi-step plan worth presenting to
/// the operator first: there was no multi-step plan before, the previous one
/// had finished, or an unrelated plan (no step in common) replaced it. A tick
/// or an amendment that keeps a step is not fresh, so one plan asks for
/// approval once, and the next task's plan asks again. (Reuses
/// `plan_reseat_pointer`'s multi-step threshold.)
#[must_use]
pub fn fresh_multi_step_plan(before: &PlanSnapshot, after: &PlanSnapshot) -> bool {
    // A plan nobody touched this turn was not set this turn. Without this, a
    // finished plan read as "the previous one had finished" against itself
    // and asked for approval again on every later planning turn (#3370).
    if before == after || after.is_empty() {
        return false;
    }
    if before.target_paths != after.target_paths
        || before.lift_target_paths != after.lift_target_paths
    {
        return true;
    }
    if after.target_paths.is_some() {
        // A tick alone does not require approval. A changed check, seat or
        // brief does, including on a one-step assignment.
        return before.cwd != after.cwd
            || before.base_ref != after.base_ref
            || before
                .steps
                .iter()
                .map(|s| (&s.description, &s.verify, &s.role))
                .ne(after
                    .steps
                    .iter()
                    .map(|s| (&s.description, &s.verify, &s.role)));
    }
    if after.len() < 2 {
        return false;
    }
    if before.len() < 2 {
        return true;
    }
    let before_finished = before.steps.iter().all(|s| s.status == StepStatus::Done);
    let shares_a_step = before
        .steps
        .iter()
        .any(|b| after.steps.iter().any(|a| a.description == b.description));
    before.cwd != after.cwd
        || before.base_ref != after.base_ref
        || before_finished
        || !shares_a_step
}

// ---------------------------------------------------------------------------
// Tool schemas (advertised only when the feature is on + a ledger is present)
// ---------------------------------------------------------------------------

/// `update_plan` tool definition (#715 PR2) — the single WRITE surface that
/// replaces `plan_set` + `plan_advance`. The Codex shape: send the full ordered
/// list each turn, each step tagged with its status (exactly one `in_progress`).
///
/// A step gains a `role` field only when the operator has written roles
/// ([`operator_step_roles`]), and it lists them by name (#3409 slice 1b): live,
/// a 35B planner put role names in step prose under a bare optional string,
/// and in the structured field only once the names were enumerated.
pub fn update_plan_tool_definition() -> serde_json::Value {
    update_plan_definition_for(&operator_step_roles())
}

/// The roles a plan step may name: each role file in the operator's personas
/// directory that describes itself (`description`, #3409 slice 1a), as
/// `(name, description)`, sorted. Persona files with no description are
/// personas, not roles, and are not offered. The shepherd's own seat files are
/// not offered either: they are the default seats.
#[must_use]
pub fn operator_step_roles() -> Vec<(String, String)> {
    let dir = crate::Config::user_config_dir()
        .map(|d| d.join("personas"))
        .unwrap_or_default();
    step_roles_in(&dir)
}

/// [`operator_step_roles`] over `dir`, with the roles newt ships (#3486)
/// that no operator file of the same name replaces.
#[must_use]
pub fn step_roles_in(dir: &std::path::Path) -> Vec<(String, String)> {
    let mut roles = operator_files_in(dir);
    for (name, text) in super::shepherd::BUNDLED_STEP_ROLES {
        // An operator file of that name replaces the bundled role, described
        // or not: never advertise one role and run another.
        if dir.join(format!("{name}.md")).is_file() {
            continue;
        }
        if let Some(description) = crate::role_profile::RoleProfile::parse(text)
            .ok()
            .and_then(|profile| profile.description)
        {
            roles.push(((*name).to_string(), description));
        }
    }
    roles.sort();
    roles
}

fn operator_files_in(dir: &std::path::Path) -> Vec<(String, String)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut roles: Vec<(String, String)> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            let name = path.file_stem()?.to_str()?.to_ascii_lowercase();
            if path.extension()? != "md" || name.starts_with("shepherd-") {
                return None;
            }
            let profile =
                crate::role_profile::RoleProfile::load_from_dir(&name, dir, &mut |_| {}).ok()?;
            Some((name, profile.description?))
        })
        .collect();
    roles.sort();
    roles
}

/// The role a step's text names first, when it is one of `offered` (#3486).
/// Live, a 35B planner wrote `tdd-red: add a failing test …` in the step
/// text and left the `role` field out, twice, with the field offered and the
/// names listed. An offered name that opens the text, followed by a colon,
/// is that same choice: read it.
fn role_named_first(step: &str, offered: &[String]) -> Option<String> {
    let (head, _) = step.split_once(':')?;
    let head = head
        .trim()
        .trim_matches(|c: char| c == '`' || c == '*' || c == '[' || c == ']')
        .to_ascii_lowercase();
    let head = head
        .strip_prefix("role")
        .map_or(head.as_str(), |rest| {
            rest.trim_start_matches([' ', '='].as_slice())
        })
        .trim()
        .to_string();
    offered.iter().find(|name| **name == head).cloned()
}

/// [`update_plan_tool_definition`] with the given step roles.
#[must_use]
pub fn update_plan_definition_for(roles: &[(String, String)]) -> serde_json::Value {
    let mut definition = serde_json::json!({
        "type": "function",
        "function": {
            "name": "update_plan",
            "description": "Create or update your plan — send the full ordered list each time \
                            with optional step statuses (omitted statuses start at the first step). A <plan> checklist is shown at the head of \
                            every turn; mark the step you are on \"in_progress\" and finished \
                            steps \"completed\". Prefer this before more investigation for \
                            multi-step, ambiguous, resumed, or context-compacted work. Replaces \
                            plan_set/plan_advance. When selecting a source to change, pin its full repository-relative path with target, scope and evidence. Keep that full path in steps; revise explicitly if the selection changes.",
            "parameters": {
                "type": "object",
                "properties": {
                    "cwd": {"type":"string","description":"Repository for this plan, relative to the session workspace. Set this when working in a nested checkout."},
                    "base_ref": {"type":"string","description":"Git revision members should start from. For an existing PR use its headRefOid from gh pr view. Members must be able to resolve the commit locally."},
                    "target_paths": {
                        "type": "array", "items": {"type": "string"},
                        "description": "List the existing project files a coder may edit. Put target_paths beside plan at the top level. Only these files will be writable, and only a flock can enforce that. Set verify on each step for the host to run. Omit to keep the current list. Send [] to ask the operator to remove it, for example to work without a flock."
                    },
                    "target": {
                        "type": "object",
                        "description": "Pin the selected source. Omit to preserve it. A change requires an explicit revision reason and fresh selection evidence; this records agent intent, not operator authority.",
                        "properties": {
                            "path": {"type": "string", "description": "Full repository-relative source path, not an extraction destination."},
                            "scope": {"type": "string", "description": "Search/selection scope."},
                            "evidence": {"type": "string", "description": "Observed evidence supporting selection."},
                            "revision": {"type": "string", "description": "Why this initial selection or explicit revision satisfies the operator's objective."}
                        },
                        "required": ["path", "scope", "evidence", "revision"]
                    },
                    "plan": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "step": {
                                    "type": "string",
                                    "description": "A short imperative phrase for the step."
                                },
                                "status": {
                                    "type": "string",
                                    "enum": ["pending", "in_progress", "completed"],
                                    "description": "The step's progress; exactly one step \
                                                    should be in_progress."
                                },
                                "verify": {
                                    "type": "string",
                                    "description": "Optional: one shell command that exits 0 when this step is done."
                                }
                            },
                            "required": ["step"]
                        },
                        "description": "The ordered steps, each with its status."
                    }
                },
                "required": ["plan"]
            }
        }
    });
    if !roles.is_empty() {
        let names: Vec<&str> = roles.iter().map(|(name, _)| name.as_str()).collect();
        let listed: Vec<String> = roles
            .iter()
            .map(|(name, description)| format!("{name}: {description}"))
            .collect();
        definition["function"]["parameters"]["properties"]["plan"]["items"]["properties"]["role"] = serde_json::json!({
            "type": "string",
            "enum": names,
            "description": format!(
                "Optional: the operator role a separate coder carries out this step as. \
                 Put the role here, not in the step text. Leave it out for the default \
                 coder.{} Roles: {}",
                if names.contains(&"tdd-red") {
                    " For a behaviour change, test first: a tdd-red step writes a test that \
                     fails, then a tdd-green step makes it pass; give both the same verify \
                     command, the one that runs that test."
                } else {
                    ""
                },
                listed.join("; ")
            ),
        });
    }
    definition
}

/// `plan_get` tool definition (#716) — a read-only read of the current plan.
pub fn plan_get_tool_definition() -> serde_json::Value {
    serde_json::json!({
        "type": "function",
        "function": {
            "name": "plan_get",
            "description": "Read the current <plan> checklist — the ordered steps and which is \
                            active. No args. Use it to recover what you were working on after a \
                            resume; if it reports no active plan, create one with update_plan \
                            instead of calling plan_get again.",
            "parameters": { "type": "object", "properties": {}, "required": [] }
        }
    })
}

/// #1193: `enter_plan_mode` — flip the session into the READ-ONLY plan phase.
pub fn enter_plan_mode_tool_definition() -> serde_json::Value {
    serde_json::json!({
        "type": "function",
        "function": {
            "name": "enter_plan_mode",
            "description": "Enter PLAN MODE: a read-only phase for figuring out WHAT to do before                             doing it. The clamp applies immediately to subsequent tool calls:                             edit_file, write_file, shell execution, and network access are denied,                             while reads and update_plan remain available. Use this when a task needs                             several steps: read the relevant code, call update_plan with the ordered                             steps, then call exit_plan_mode to start executing. No args.",
            "parameters": { "type": "object", "properties": {}, "required": [] }
        }
    })
}

/// #1193: `exit_plan_mode` — leave the model-entered plan phase.
pub fn exit_plan_mode_tool_definition() -> serde_json::Value {
    serde_json::json!({
        "type": "function",
        "function": {
            "name": "exit_plan_mode",
            "description": "Leave the model-entered PLAN PHASE. Subsequent tool calls return to this turn's validated disposition and underlying session permissions; the next outer turn returns to the human-selected operating mode. This cannot override `/mode plan` or another read-only clamp. Call this once the update_plan plan is ready. No args.",
            "parameters": { "type": "object", "properties": {}, "required": [] }
        }
    })
}

// ---------------------------------------------------------------------------
// Executors (every branch returns a tool-result String, never a loop abort)
// ---------------------------------------------------------------------------

/// Map a tool-supplied `status` string onto a [`StepStatus`]. Lenient: the
/// schema's canonical `pending`/`in_progress`/`completed` plus their obvious
/// synonyms; anything unrecognized (or missing) falls back to `Todo` so a noisy
/// status never aborts the call.
fn parse_step_status(raw: &str) -> StepStatus {
    match raw.trim().to_ascii_lowercase().as_str() {
        "completed" | "complete" | "done" => StepStatus::Done,
        "in_progress" | "in-progress" | "active" | "current" => StepStatus::Active,
        _ => StepStatus::Todo, // "pending" / "todo" / unknown
    }
}

/// Enforce the Codex invariant of EXACTLY ONE active step — leniently. If the
/// model sent no `in_progress` (or several), the first non-completed step is
/// made active and any other actives demoted to Todo. An all-completed plan is
/// left with no active step (the plan is done).
fn normalize_active(steps: &mut [Step]) {
    let active = steps
        .iter()
        .filter(|s| s.status == StepStatus::Active)
        .count();
    if active == 1 {
        return; // the well-formed case — respect the model's choice
    }
    for s in steps.iter_mut() {
        if s.status == StepStatus::Active {
            s.status = StepStatus::Todo;
        }
    }
    if let Some(first) = steps.iter_mut().find(|s| s.status != StepStatus::Done) {
        first.status = StepStatus::Active;
    }
}

/// Execute an `update_plan` call (#715 PR2) — the single WRITE surface. Parses
/// the `{plan:[{step,status}]}` array into a [`PlanSnapshot`] and reinstates the
/// ledger via [`StepLedger::restore`] (the same full-state path persistence uses,
/// so statuses land verbatim). Returns the rendered `<plan>` block so the model
/// sees the result; read it back later with `plan_get`.
pub(crate) fn execute_update_plan(
    args: &serde_json::Value,
    ledger: &dyn StepLedger,
    _color: bool,
    _tool_output_lines: usize,
) -> String {
    let out = match args["plan"].as_array() {
        None => "error: update_plan requires a `plan` array of {\"step\",\"status\"} objects"
            .to_string(),
        Some(items) if items.iter().any(|item| item.get("target_paths").is_some()) => {
            "error: put target_paths beside plan at the top level and verify on each step"
                .to_string()
        }
        Some(items) => {
            let prior = ledger.snapshot();
            let earlier = &prior.steps;
            let offered: Vec<String> = operator_step_roles().into_iter().map(|(n, _)| n).collect();
            let mut steps: Vec<Step> = items
                .iter()
                .filter_map(|it| {
                    let desc = it
                        .as_str()
                        .or_else(|| it.get("step").and_then(|v| v.as_str()))?
                        .trim();
                    if desc.is_empty() {
                        return None;
                    }
                    let status = it
                        .get("status")
                        .and_then(|v| v.as_str())
                        .map_or(StepStatus::Todo, parse_step_status);
                    let verify = it
                        .get("verify")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|v| !v.is_empty())
                        .map(str::to_string);
                    // A step the model re-sends by the same words keeps what
                    // the harness and an earlier call attached to it: a status
                    // tick must not erase a result or drop a command.
                    let kept = earlier.iter().find(|s| s.description == desc);
                    // A step members landed stays done, whatever status the
                    // model sends or leaves out: its change is in a commit.
                    // Handed out again it starts on that commit, where the
                    // work is already present, and every attempt ends with
                    // nothing changed.
                    let landed = kept
                        .filter(|step| step.status == StepStatus::Done && step.result.is_some());
                    let status = if landed.is_some() {
                        StepStatus::Done
                    } else {
                        status
                    };
                    let role = it
                        .get("role")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|v| !v.is_empty())
                        .map(str::to_ascii_lowercase);
                    // A landed step is a fact: its check and role are what
                    // it landed under, and a later call cannot rewrite them.
                    if let Some(step) = landed {
                        return Some(Step {
                            status,
                            ..step.clone()
                        });
                    }
                    Some(Step {
                        description: desc.to_string(),
                        status,
                        verify: verify.or_else(|| kept.and_then(|s| s.verify.clone())),
                        result: kept.and_then(|s| s.result.clone()),
                        // The field, then the role the step already has,
                        // and only then a role its text names first.
                        role: role
                            .or_else(|| kept.and_then(|s| s.role.clone()))
                            .or_else(|| role_named_first(desc, &offered)),
                    })
                })
                .take(MAX_STEPS)
                .collect();
            if steps.is_empty() {
                "error: update_plan requires a non-empty `plan` array".to_string()
            } else {
                normalize_active(&mut steps);
                let previous = prior.target;
                let target = match args.get("target") {
                    Some(value) => match PinnedTarget::revise(value, previous.as_ref()) {
                        Ok(target) => Some(target),
                        Err(error) => return format!("error: {error}"),
                    },
                    None => previous,
                };
                let continues = steps
                    .iter()
                    .any(|s| earlier.iter().any(|old| old.description == s.description));
                let selection = |key: &str,
                                 previous: Option<String>|
                 -> Result<Option<String>, String> {
                    match args.get(key) {
                        None if continues => Ok(previous),
                        None => Ok(None),
                        Some(serde_json::Value::Null) => Ok(None),
                        Some(v) => v
                            .as_str()
                            .filter(|s| {
                                !s.is_empty() && s.len() <= 4096 && !s.chars().any(char::is_control)
                            })
                            .map(|s| Some(s.to_owned()))
                            .ok_or_else(|| format!("error: invalid plan {key}")),
                    }
                };
                let cwd = match selection("cwd", prior.cwd.clone()) {
                    Ok(cwd) => cwd,
                    Err(why) => return why,
                };
                // A revision belongs to the repository it was chosen in.
                let revision = prior.base_ref.filter(|_| cwd == prior.cwd);
                let base_ref = match selection("base_ref", revision) {
                    Ok(base_ref) => base_ref,
                    Err(why) => return why,
                };
                let asks_to_lift = args.get("target_paths").is_some_and(|value| {
                    value.is_null() || value.as_array().is_some_and(Vec::is_empty)
                });
                // The operator's pending brief survives status updates and
                // changes to its wording. A new task can start unscoped.
                let pending = continues || earlier.iter().any(|s| s.status != StepStatus::Done);
                let target_paths = match args.get("target_paths") {
                    // The planner can ask; only the operator removes a limit.
                    Some(_) if asks_to_lift => prior.target_paths.filter(|_| pending),
                    Some(value) => match serde_json::from_value(value.clone()) {
                        Ok(files) => Some(files),
                        Err(_) => {
                            return "error: target_paths must list project-relative file names"
                                .into()
                        }
                    },
                    None => prior.target_paths.filter(|_| pending),
                };
                let lift_target_paths = target_paths.is_some()
                    && (asks_to_lift
                        || prior.lift_target_paths && args.get("target_paths").is_none());
                let mut proposal = PlanSnapshot {
                    target_paths,
                    lift_target_paths,
                    cwd,
                    base_ref,
                    steps,
                    target,
                };
                proposal.prepare_verify_commands();
                ledger.restore(&proposal);
                plan_block(ledger).unwrap_or_else(|| "plan updated".to_string())
            }
        }
    };
    out
}

/// A constructive next call, shared by the initial read and repeat guard.
pub(crate) const EMPTY_PLAN_GUIDANCE: &str =
    "no active plan yet. Planning is available. Create one with update_plan: \
     {\"plan\":[{\"step\":\"Inspect the relevant code\"},{\"step\":\"Make the requested change\"},{\"step\":\"Run focused checks\"}]}. \
     Adapt the steps to the user's task. For a one-step task, call the work tool directly.";

/// Execute a `plan_get` call (#716) — render the current `<plan>` checklist
/// read-only (no ledger mutation), so a resumed turn can recover "what was I
/// working on". Empty plan → a hint to start one with `update_plan`.
pub(crate) fn execute_plan_get(
    ledger: &dyn StepLedger,
    _color: bool,
    _tool_output_lines: usize,
) -> String {
    plan_block(ledger).unwrap_or_else(|| EMPTY_PLAN_GUIDANCE.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #3794. A reader keeps its place through progress, but a fresh
    /// copy of the same task is a different mount. No plan metadata
    /// or commands are part of this two-column view.
    #[test]
    fn display_plan_changes_mount_only_on_replacement() {
        let ledger = SessionStepLedger::default();
        let labels = ["one".to_owned(), "two".to_owned()];
        ledger.set_plan(&labels);
        let (first, rows) = ledger.display_plan();
        assert_eq!(
            rows,
            vec![
                ("one".into(), StepStatus::Active),
                ("two".into(), StepStatus::Todo)
            ]
        );
        ledger.advance();
        let mut copy = ledger.snapshot();
        copy.steps[1].verify = Some("not for display".into());
        ledger.restore(&copy);
        assert_eq!(
            ledger.display_plan(),
            (
                first,
                vec![
                    ("one".into(), StepStatus::Done),
                    ("two".into(), StepStatus::Active)
                ]
            )
        );
        ledger.set_plan(&labels);
        assert_ne!(ledger.display_plan().0, first);
        let next = ledger.display_plan().0;
        ledger.clear();
        ledger.restore(&copy);
        assert_ne!(ledger.display_plan().0, next);
    }

    /// #3409 slice 1b: the role field appears only when the operator has
    /// roles, and it lists them by name: live, a 35B planner used the
    /// structured field only once the names were enumerated.
    #[test]
    fn update_plan_offers_a_role_field_only_with_the_operators_roles() {
        let role = |definition: &serde_json::Value| {
            definition["function"]["parameters"]["properties"]["plan"]["items"]["properties"]
                ["role"]
                .clone()
        };
        assert!(role(&update_plan_definition_for(&[])).is_null());
        let offered = role(&update_plan_definition_for(&[
            ("auditor".to_string(), "Reads and reports.".to_string()),
            ("ux".to_string(), "Works on the terminal UI.".to_string()),
        ]));
        assert_eq!(offered["enum"], serde_json::json!(["auditor", "ux"]));
        let text = offered["description"].as_str().unwrap();
        assert!(text.contains("auditor: Reads and reports."), "{text}");
        assert!(text.contains("not in the step text"), "{text}");
        // #3486: with the shipped red role offered, the schema says test first.
        let tdd = role(&update_plan_definition_for(&[(
            "tdd-red".to_string(),
            "Writes a failing test.".to_string(),
        )]));
        let text = tdd["description"].as_str().unwrap();
        assert!(text.contains("test first: a tdd-red step"), "{text}");
    }

    /// Persona files without a description are personas, and the shepherd's
    /// own seat files are the default seats: neither is offered as a role.
    #[test]
    fn step_roles_are_described_role_files_other_than_the_seats() {
        let dir = tempfile::tempdir().unwrap();
        let described = |text: &str| format!("+++\ndescription = \"{text}\"\n+++\nPrompt.\n");
        std::fs::write(
            dir.path().join("auditor.md"),
            described("Reads and reports."),
        )
        .unwrap();
        std::fs::write(
            dir.path().join("coach.md"),
            "A persona with no description.\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("shepherd-coder.md"), described("The seat.")).unwrap();
        std::fs::write(dir.path().join("notes.txt"), "not a role").unwrap();
        let names: Vec<String> = step_roles_in(dir.path())
            .into_iter()
            .map(|(n, _)| n)
            .collect();
        // The operator's described role, and the red and green roles newt
        // ships (#3486); not the persona with no description, nor the seats.
        assert_eq!(names, ["auditor", "investigate", "tdd-green", "tdd-red"]);
        let shipped: Vec<String> = step_roles_in(&dir.path().join("absent"))
            .into_iter()
            .map(|(n, _)| n)
            .collect();
        assert_eq!(shipped, ["investigate", "tdd-green", "tdd-red"]);
    }

    /// #3486, live: the planner names the role at the head of the step text.
    #[test]
    fn a_role_named_at_the_head_of_the_step_text_is_read() {
        let offered = ["tdd-green".to_string(), "tdd-red".to_string()];
        for (text, want) in [
            (
                "tdd-red: add failing test in tests/count_test.rs",
                Some("tdd-red"),
            ),
            ("`tdd-green`: change src/lib.rs", Some("tdd-green")),
            ("Role tdd-red: write the test", Some("tdd-red")),
            ("Fix: tdd-red is not a word here", None),
            ("auditor: read the docs", None),
            ("Write the failing test", None),
        ] {
            assert_eq!(role_named_first(text, &offered).as_deref(), want, "{text}");
        }
    }

    /// A step's role is kept when the planner re-sends the step by the same
    /// words without it, and is read case-insensitively.
    #[test]
    fn a_step_role_is_parsed_and_kept_across_a_resend() {
        let ledger = SessionStepLedger::default();
        execute_update_plan(
            &serde_json::json!({"plan": [
                {"step": "Audit the docs", "role": " Auditor "},
                {"step": "Write the fix"}
            ]}),
            &ledger,
            false,
            0,
        );
        let roles: Vec<Option<String>> = ledger.steps().into_iter().map(|s| s.role).collect();
        assert_eq!(roles, [Some("auditor".to_string()), None]);
        execute_update_plan(
            &serde_json::json!({"plan": [
                {"step": "Audit the docs", "status": "in_progress"},
                {"step": "Write the fix"}
            ]}),
            &ledger,
            false,
            0,
        );
        assert_eq!(ledger.steps()[0].role.as_deref(), Some("auditor"));
    }

    /// Codex review of #3487: a step members landed keeps the check and role
    /// it landed under; a later plan cannot pair a green step with a check
    /// the red step never ran.
    #[test]
    fn a_landed_step_keeps_its_check_and_role() {
        let ledger = SessionStepLedger::default();
        execute_update_plan(
            &serde_json::json!({"plan": [
                {"step": "Write the test", "verify": "cargo test a", "role": "tdd-red"},
                {"step": "Make it pass", "verify": "cargo test a", "role": "tdd-green"}
            ]}),
            &ledger,
            false,
            0,
        );
        let mut landed = ledger.snapshot();
        landed.steps[0].status = StepStatus::Done;
        landed.steps[0].result = Some("landed on `shepherd/1` @ abc123".to_string());
        ledger.restore(&landed);
        execute_update_plan(
            &serde_json::json!({"plan": [
                {"step": "Write the test", "verify": "cargo test b", "role": "auditor"},
                {"step": "Make it pass", "verify": "cargo test b", "role": "tdd-green"}
            ]}),
            &ledger,
            false,
            0,
        );
        let red = &ledger.snapshot().steps[0];
        assert_eq!(red.verify.as_deref(), Some("cargo test a"));
        assert_eq!(red.role.as_deref(), Some("tdd-red"));
    }

    /// Codex review of #3487: a role the step already has outranks a role
    /// its text names, so a status tick never swaps it.
    #[test]
    fn a_kept_role_outranks_a_role_named_in_the_text() {
        let ledger = SessionStepLedger::default();
        let step = "tdd-green: make it pass";
        execute_update_plan(
            &serde_json::json!({"plan": [{"step": step, "role": "auditor"}]}),
            &ledger,
            false,
            0,
        );
        execute_update_plan(
            &serde_json::json!({"plan": [{"step": step, "status": "in_progress"}]}),
            &ledger,
            false,
            0,
        );
        assert_eq!(ledger.steps()[0].role.as_deref(), Some("auditor"));
    }

    #[test]
    fn set_plan_filters_blanks_caps_and_activates_first() {
        let l = SessionStepLedger::default();
        let n = l.set_plan(&[
            "  read the code  ".to_string(),
            "".to_string(),
            "  ".to_string(),
            "write the fix".to_string(),
        ]);
        assert_eq!(n, 2, "blank steps dropped");
        let steps = l.steps();
        assert_eq!(steps[0].description, "read the code", "trimmed");
        assert_eq!(steps[0].status, StepStatus::Active, "first is active");
        assert_eq!(steps[1].status, StepStatus::Todo);
        // cap at MAX_STEPS
        let many: Vec<String> = (0..MAX_STEPS + 10).map(|i| format!("step {i}")).collect();
        assert_eq!(l.set_plan(&many), MAX_STEPS, "capped at MAX_STEPS");
        // clear empties the plan (/new path)
        l.clear();
        assert_eq!(l.count(), 0);
        assert!(l.steps().is_empty());
    }

    #[test]
    fn advance_walks_active_to_done_and_reports_complete() {
        let l = SessionStepLedger::default();
        l.set_plan(&["a".to_string(), "b".to_string()]);
        assert_eq!(l.done_count(), 0);
        // advance: a → Done, b → Active, returns "b"
        assert_eq!(l.advance().as_deref(), Some("b"));
        let steps = l.steps();
        assert_eq!(steps[0].status, StepStatus::Done);
        assert_eq!(steps[1].status, StepStatus::Active);
        assert_eq!(l.done_count(), 1);
        // advance again: b → Done, no Todo left → None (complete)
        assert_eq!(l.advance(), None);
        assert_eq!(l.done_count(), 2);
        // advancing a complete plan stays None, no panic
        assert_eq!(l.advance(), None);
        // advancing an empty plan → None
        let empty = SessionStepLedger::default();
        assert_eq!(empty.advance(), None);
    }

    #[test]
    fn snapshot_restore_round_trips_full_state_unlike_set_plan() {
        // #715: a snapshot captures the FULL state (steps + per-step status), so
        // restore reinstates which steps are Done / Active — the resume-safety
        // property set_plan lacks (it resets every status).
        let l = SessionStepLedger::default();
        l.set_plan(&["a".to_string(), "b".to_string(), "c".to_string()]);
        l.advance(); // a → Done, b → Active
        let snap = l.snapshot();
        assert_eq!(snap.len(), 3);
        assert!(!snap.is_empty());
        assert_eq!(snap.steps[0].status, StepStatus::Done);
        assert_eq!(snap.steps[1].status, StepStatus::Active);
        assert_eq!(snap.steps[2].status, StepStatus::Todo);

        // It survives a serde round-trip (the persistence path).
        let json = serde_json::to_string(&snap).unwrap();
        let decoded: PlanSnapshot = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, snap, "snapshot must survive serde verbatim");
        // The `{}` backfill (an older db / OFF feature) parses to an empty plan.
        assert_eq!(
            serde_json::from_str::<PlanSnapshot>("{}").unwrap(),
            PlanSnapshot::default(),
            "the `{{}}` backfill parses to an empty snapshot"
        );

        // Restore into a FRESH ledger reinstates the exact state — not a reset.
        let fresh = SessionStepLedger::default();
        fresh.restore(&decoded);
        assert_eq!(fresh.snapshot(), snap, "restore reinstates verbatim");
        assert_eq!(fresh.done_count(), 1, "the Done step survives restore");
        let block = build_plan_block(&fresh, 3000).unwrap();
        assert!(block.contains("✓ 1. a"), "{block}");
        assert!(block.contains("→ 2. b"), "{block}");
        assert!(block.contains("☐ 3. c"), "{block}");
        // Contrast: set_plan would have reset b/c to Active/Todo and lost a's Done.
        let reset = SessionStepLedger::default();
        reset.set_plan(&["a".to_string(), "b".to_string(), "c".to_string()]);
        assert_eq!(reset.done_count(), 0, "set_plan resets — proving the gap");

        // Restoring an empty snapshot clears (a conversation boundary).
        fresh.restore(&PlanSnapshot::default());
        assert_eq!(
            fresh.count(),
            0,
            "an empty snapshot leaves the ledger empty"
        );
    }

    #[test]
    fn reseat_pointer_does_not_promote_agent_plan_claims_to_runtime_facts() {
        let ledger = SessionStepLedger::default();
        let claim = "CI gate BLOCKED: cargo absent; Build declined by the operator (exit 40032)";
        ledger.set_plan(&["inspect".into(), claim.into()]);
        ledger.advance();
        let pointer = plan_reseat_pointer(&ledger, &Default::default()).unwrap();
        assert!(
            !pointer.contains(claim),
            "agent-authored text is not a host reminder: {pointer}"
        );
        assert!(!pointer.contains("cargo absent"), "{pointer}");
        assert!(!pointer.contains("Build declined"), "{pointer}");
        assert!(pointer.contains("agent-maintained"), "{pointer}");
        assert!(pointer.contains("advisory"), "{pointer}");
        assert!(pointer.contains("1/2 done"), "{pointer}");
        assert!(pointer.contains("step 2"), "{pointer}");
        assert!(pointer.contains("latest operator instruction"), "{pointer}");
        assert!(pointer.contains("update_plan"), "{pointer}");
        assert!(
            plan_block(&ledger).unwrap().contains(claim),
            "the source plan remains inspectable"
        );
    }

    #[test]
    fn reseat_pointer_compact_and_gated_to_multistep_in_progress() {
        let l = SessionStepLedger::default();
        assert!(
            plan_reseat_pointer(&l, &Default::default()).is_none(),
            "empty → none"
        );
        l.set_plan(&["only".to_string()]);
        assert!(
            plan_reseat_pointer(&l, &Default::default()).is_none(),
            "single step → none"
        );
        l.set_plan(&["a".to_string(), "b".to_string(), "c".to_string()]);
        let p = plan_reseat_pointer(&l, &Default::default()).expect("multi-step → pointer");
        assert!(p.contains("step 1"), "indexes the active step: {p}");
        assert!(p.contains("0/3 done"), "shows progress: {p}");
        assert_eq!(p.lines().count(), 1, "compact (one line): {p}");
        assert!(p.contains("latest operator instruction"), "{p}");
        assert!(p.contains("update_plan"), "{p}");
        assert!(!p.contains("do not restart or re-plan them"), "{p}");
        l.advance(); // a Done, b Active
        let ptr = plan_reseat_pointer(&l, &Default::default()).unwrap();
        assert!(ptr.contains("step 2") && ptr.contains("1/3 done"), "{ptr}");
        l.advance();
        l.advance(); // all done, no Active
        assert!(
            plan_reseat_pointer(&l, &Default::default()).is_none(),
            "complete plan → none"
        );
    }

    #[test]
    fn build_block_none_when_empty_marks_status_and_caps() {
        let l = SessionStepLedger::default();
        assert_eq!(build_plan_block(&l, 3000), None, "empty plan → no block");
        l.set_plan(&["alpha".to_string(), "beta".to_string(), "gamma".to_string()]);
        l.advance(); // alpha Done, beta Active
        let block = build_plan_block(&l, 3000).unwrap();
        assert!(block.starts_with("<plan>\n") && block.ends_with("</plan>"));
        assert!(block.contains("✓ 1. alpha"), "{block}");
        assert!(block.contains("→ 2. beta"), "{block}");
        assert!(block.contains("☐ 3. gamma"), "{block}");
        // a single over-long step description is truncated with the […] marker
        let long = SessionStepLedger::default();
        long.set_plan(&["x".repeat(STEP_DESC_CAP + 50)]);
        let lb = build_plan_block(&long, 3000).unwrap();
        assert!(
            lb.contains("[…]"),
            "per-step description truncated: {lb:.80}"
        );
        // total cap trips the marker
        let big = SessionStepLedger::default();
        let many: Vec<String> = (0..MAX_STEPS)
            .map(|i| format!("step number {i} with padding"))
            .collect();
        big.set_plan(&many);
        let capped = build_plan_block(&big, 200).unwrap();
        assert!(
            capped.chars().count() <= 200 + 60,
            "total cap bounds the block"
        );
        assert!(capped.contains("plan truncated"), "{capped}");
    }

    fn snapshot(steps: &[(&str, StepStatus)]) -> PlanSnapshot {
        PlanSnapshot {
            cwd: None,
            base_ref: None,
            target: None,
            target_paths: None,
            lift_target_paths: false,
            steps: steps
                .iter()
                .map(|(d, status)| Step {
                    role: None,
                    result: None,
                    verify: None,
                    description: (*d).to_string(),
                    status: *status,
                })
                .collect(),
        }
    }

    /// A tick of an existing plan is one row; a new or rewritten plan is not
    /// narrated (the block is), and a finished plan says so.
    #[test]
    fn step_change_line_narrates_ticks_and_completion_only() {
        use StepStatus::{Active, Done, Todo};
        let fresh = snapshot(&[("inspect", Active), ("repair", Todo)]);
        assert_eq!(
            step_change_line(&PlanSnapshot::default(), &fresh),
            None,
            "new plan"
        );
        let ticked = snapshot(&[("inspect", Done), ("repair", Active)]);
        assert_eq!(
            step_change_line(&fresh, &ticked).as_deref(),
            Some("step 2 of 2: repair")
        );
        // A redundant resend of the same state is cheap and silent: the same row.
        assert_eq!(
            step_change_line(&ticked, &ticked).as_deref(),
            Some("step 2 of 2: repair")
        );
        let rewritten = snapshot(&[("inspect", Done), ("repair the parser", Active)]);
        assert_eq!(step_change_line(&ticked, &rewritten), None, "rewritten");
        let grown = snapshot(&[("inspect", Done), ("repair", Active), ("test", Todo)]);
        assert_eq!(step_change_line(&ticked, &grown), None, "grown");
        let finished = snapshot(&[("inspect", Done), ("repair", Done)]);
        assert_eq!(
            step_change_line(&ticked, &finished).as_deref(),
            Some("plan complete: 2 of 2 done")
        );
        let parked = snapshot(&[("inspect", Done), ("repair", Todo)]);
        assert_eq!(step_change_line(&ticked, &parked), None, "nothing active");
    }

    /// One plan asks once: only the transition from "no multi-step plan" to
    /// "a multi-step plan" is fresh.
    #[test]
    fn fresh_multi_step_plan_fires_once() {
        use StepStatus::{Active, Done, Todo};
        let none = PlanSnapshot::default();
        let one = snapshot(&[("inspect", Active)]);
        let two = snapshot(&[("inspect", Active), ("repair", Todo)]);
        let ticked = snapshot(&[("inspect", Done), ("repair", Active)]);
        let three = snapshot(&[("inspect", Done), ("repair", Active), ("test", Todo)]);
        assert!(fresh_multi_step_plan(&none, &two));
        assert!(fresh_multi_step_plan(&one, &two));
        assert!(
            !fresh_multi_step_plan(&none, &one),
            "single step never asks"
        );
        assert!(!fresh_multi_step_plan(&two, &ticked), "a tick is not fresh");
        assert!(
            !fresh_multi_step_plan(&two, &three),
            "an amendment is not fresh"
        );
        let finished = snapshot(&[("inspect", Done), ("repair", Done)]);
        let next_task = snapshot(&[("read the loader", Active), ("rewrite it", Todo)]);
        assert!(
            fresh_multi_step_plan(&finished, &next_task),
            "after completion, the next plan asks"
        );
        assert!(
            !fresh_multi_step_plan(&finished, &finished),
            "a finished plan nobody touched does not ask again"
        );
        assert!(!fresh_multi_step_plan(&two, &two), "nor does an open one");
        assert!(
            fresh_multi_step_plan(&ticked, &next_task),
            "an unrelated plan mid-flight asks"
        );
        let reworded = snapshot(&[
            ("inspect", Done),
            ("repair the parser", Active),
            ("test", Todo),
        ]);
        assert!(
            !fresh_multi_step_plan(&ticked, &reworded),
            "a rewrite keeping a step is an amendment"
        );
    }

    /// #3370: a step may carry its acceptance command and the plan may ask
    /// for members. Both are optional, and a later status tick keeps the ask.
    #[test]
    fn plan_checkout_round_trips_and_updates_require_a_fresh_approval() {
        let ledger = SessionStepLedger::default();
        let actions = serde_json::json!({"plan":["Inspect CI","Fix failure"],"cwd":"repo","base_ref":"topic"});
        assert!(execute_update_plan(&actions, &ledger, false, 10).contains("repo @ topic"));
        let initial = ledger.snapshot();
        let mut tick = serde_json::json!({"plan":["Inspect CI","Fix failure"]});
        execute_update_plan(&tick, &ledger, false, 10);
        assert_eq!(initial, ledger.snapshot());
        tick["base_ref"] = "other".into();
        execute_update_plan(&tick, &ledger, false, 10);
        assert!(fresh_multi_step_plan(&initial, &ledger.snapshot()));
        // Another repository does not inherit the old one's revision.
        let moved = serde_json::json!({"plan":["Inspect CI","Fix failure"],"cwd":"elsewhere"});
        execute_update_plan(&moved, &ledger, false, 10);
        assert_eq!(ledger.snapshot().cwd.as_deref(), Some("elsewhere"));
        assert_eq!(ledger.snapshot().base_ref, None);
        let invalid = serde_json::json!({"plan":["Inspect CI","Fix failure"],"cwd":123});
        assert!(execute_update_plan(&invalid, &ledger, false, 10).starts_with("error:"));
        let replacement = serde_json::json!({"plan":["Build docs","Review docs"]});
        execute_update_plan(&replacement, &ledger, false, 10);
        assert!(ledger.snapshot().cwd.is_none() && ledger.snapshot().base_ref.is_none());
    }

    /// #3370: nothing reads a plan-level `shepherd` request since the
    /// `/flock shepherd` setting alone decides, so the schema does not offer one
    /// and a model that still sends it leaves no trace in the plan.
    #[test]
    fn update_plan_offers_and_keeps_no_shepherd_request() {
        let schema = update_plan_tool_definition();
        assert!(
            schema["function"]["parameters"]["properties"]
                .get("shepherd")
                .is_none(),
            "{schema}"
        );
        let ledger = SessionStepLedger::default();
        execute_update_plan(
            &serde_json::json!({"shepherd": true, "plan": ["one", "two"]}),
            &ledger,
            false,
            10,
        );
        let stored = serde_json::to_string(&ledger.snapshot()).unwrap();
        assert!(!stored.contains("shepherd"), "{stored}");
    }

    #[test]
    fn update_plan_carries_a_steps_verify() {
        let ledger = SessionStepLedger::default();
        let out = execute_update_plan(
            &serde_json::json!({
                "plan": [
                    {"step": "Extract a.rs", "verify": " cargo check -p x | tail -40 "},
                    {"step": "Extract b.rs", "verify": ""},
                    "Extract c.rs",
                ],
            }),
            &ledger,
            false,
            10,
        );
        assert!(!out.starts_with("error"), "{out}");
        let plan = ledger.snapshot();
        assert_eq!(plan.steps[0].verify.as_deref(), Some("cargo check -p x"));
        assert_eq!(plan.steps[1].verify, None, "a blank command is no command");
        assert_eq!(plan.steps[2].verify, None);
        let block = plan_block(&ledger).unwrap();
        assert!(block.contains("     verify: cargo check -p x\n"), "{block}");
        let (steps, _) = super::super::shepherd::split_open_steps(&plan);
        assert_eq!(
            super::super::shepherd::approved_checks(&steps)["step-1"],
            "cargo check -p x"
        );

        execute_update_plan(
            &serde_json::json!({"plan": [
                {"step": "Extract a.rs", "status": "completed"},
                {"step": "Extract b.rs"},
            ]}),
            &ledger,
            false,
            10,
        );
        assert_eq!(
            ledger.snapshot().steps[1].verify,
            None,
            "a step that never had a command still has none"
        );
        // A result the harness attached survives the model's next tick, and
        // the planner sees it under the step.
        let mut with_result = ledger.snapshot();
        with_result.steps[0].result = Some("landed on `shepherd/1` @ abc123".to_string());
        ledger.restore(&with_result);
        execute_update_plan(
            &serde_json::json!({"plan": [
                {"step": "Extract a.rs", "status": "completed"},
                {"step": "Extract b.rs", "status": "in_progress"},
            ]}),
            &ledger,
            false,
            10,
        );
        let block = plan_block(&ledger).unwrap();
        assert!(
            block.contains("✓ 1. Extract a.rs\n     result: landed on `shepherd/1` @ abc123\n"),
            "{block}"
        );
        assert!(
            !block.contains("verify: cargo check"),
            "a done step's command is not repeated"
        );
        assert_eq!(
            ledger.snapshot().steps[0].verify.as_deref(),
            Some("cargo check -p x"),
            "though the step keeps it"
        );
        // A step members landed stays done when the plan is sent again: with
        // no statuses, which reads as "start at the first step", and with a
        // status that would reopen it. A done step with no result is the
        // model's own and it may reopen that one.
        for resent in [
            serde_json::json!({"plan": ["Extract a.rs", "Extract b.rs"]}),
            serde_json::json!({"plan": [
                {"step": "Extract a.rs", "status": "pending"},
                {"step": "Extract b.rs", "status": "in_progress"},
            ]}),
        ] {
            execute_update_plan(&resent, &ledger, false, 10);
            let steps = ledger.snapshot().steps;
            assert_eq!(steps[0].status, StepStatus::Done, "{resent}");
            assert_eq!(steps[1].status, StepStatus::Active, "{resent}");
        }
        let mut own = ledger.snapshot();
        own.steps[0].result = None;
        ledger.restore(&own);
        execute_update_plan(
            &serde_json::json!({"plan": ["Extract a.rs", "Extract b.rs"]}),
            &ledger,
            false,
            10,
        );
        assert_eq!(ledger.snapshot().steps[0].status, StepStatus::Active);
        execute_update_plan(
            &serde_json::json!({"plan": ["one", "two"]}),
            &ledger,
            false,
            10,
        );
        // A plan with no command serializes exactly as it did before the fields existed.
        let plain = serde_json::to_string(&ledger.snapshot()).unwrap();
        assert!(
            !plain.contains("verify") && !plain.contains("shepherd"),
            "{plain}"
        );
    }

    #[test]
    fn update_plan_sets_statuses_renders_block_and_is_lenient() {
        // #715 PR2: update_plan is the single WRITE surface ({plan:[{step,status}]}).
        let l = SessionStepLedger::default();
        // missing `plan` → coaching error, ledger untouched
        assert!(execute_update_plan(&serde_json::json!({}), &l, false, 20).starts_with("error:"));
        assert_eq!(l.count(), 0);
        // empty array → error, still untouched
        assert!(
            execute_update_plan(&serde_json::json!({"plan": []}), &l, false, 20)
                .starts_with("error:")
        );
        assert_eq!(l.count(), 0);
        // a full plan with one in_progress → statuses land in the ledger AND the
        // rendered <plan> block comes back.
        let out = execute_update_plan(
            &serde_json::json!({"plan": [
                {"step": "scope it", "status": "completed"},
                {"step": "build it", "status": "in_progress"},
                {"step": "test it",  "status": "pending"},
            ]}),
            &l,
            false,
            20,
        );
        assert!(
            out.starts_with("<plan>\n") && out.ends_with("</plan>"),
            "{out}"
        );
        assert!(out.contains("✓ 1. scope it"), "{out}");
        assert!(out.contains("→ 2. build it"), "{out}");
        assert!(out.contains("☐ 3. test it"), "{out}");
        let steps = l.steps();
        assert_eq!(steps[0].status, StepStatus::Done);
        assert_eq!(steps[1].status, StepStatus::Active);
        assert_eq!(steps[2].status, StepStatus::Todo);
        assert_eq!(
            steps
                .iter()
                .filter(|s| s.status == StepStatus::Active)
                .count(),
            1,
            "exactly one in_progress"
        );
        // lenient: NO in_progress → the first non-completed becomes active.
        let none_active = execute_update_plan(
            &serde_json::json!({"plan": [
                {"step": "a", "status": "completed"},
                {"step": "b", "status": "pending"},
                {"step": "c", "status": "pending"},
            ]}),
            &l,
            false,
            20,
        );
        assert!(
            none_active.contains("→ 2. b"),
            "first non-completed becomes active: {none_active}"
        );
        // lenient: MULTIPLE in_progress → only the first non-completed stays active.
        execute_update_plan(
            &serde_json::json!({"plan": [
                {"step": "x", "status": "in_progress"},
                {"step": "y", "status": "in_progress"},
            ]}),
            &l,
            false,
            20,
        );
        let s = l.steps();
        assert_eq!(
            s.iter().filter(|x| x.status == StepStatus::Active).count(),
            1,
            "multiple in_progress collapse to one"
        );
        assert_eq!(s[0].status, StepStatus::Active, "the first becomes active");
        // blank step descriptions are dropped (the set_plan filtering parity).
        let dropped = execute_update_plan(
            &serde_json::json!({"plan": [
                {"step": "  ", "status": "pending"},
                {"step": "real", "status": "in_progress"},
            ]}),
            &l,
            false,
            20,
        );
        assert!(dropped.contains("→ 1. real"), "{dropped}");
        assert_eq!(l.count(), 1, "blank step dropped");
    }

    #[test]
    fn a_simple_plan_can_omit_status_or_use_step_strings() {
        let ledger = SessionStepLedger::default();
        for plan in [
            serde_json::json!([{"step": "inspect"}, {"step": "test"}]),
            serde_json::json!(["inspect", "test"]),
        ] {
            let out = execute_update_plan(&serde_json::json!({"plan": plan}), &ledger, false, 20);
            assert!(out.contains("→ 1. inspect"), "{out}");
            assert!(out.contains("☐ 2. test"), "{out}");
        }
    }

    #[test]
    fn tool_definitions_shape() {
        assert_eq!(
            update_plan_tool_definition()["function"]["name"],
            "update_plan"
        );
        assert_eq!(plan_get_tool_definition()["function"]["name"], "plan_get");
        // update_plan takes the `plan` array of {step,status} objects.
        assert!(
            update_plan_tool_definition()["function"]["parameters"]["properties"]["plan"]
                .is_object()
        );
        // #716: plan_get is read-only — no args.
        assert_eq!(
            plan_get_tool_definition()["function"]["parameters"]["properties"],
            serde_json::json!({})
        );
    }

    #[test]
    fn plan_get_renders_plan_or_hints_when_empty() {
        // #716: empty ledger → a hint to start a plan (no mutation).
        let l = SessionStepLedger::default();
        let empty = execute_plan_get(&l, false, 20);
        assert!(empty.starts_with("no active plan"), "{empty}");
        assert!(empty.contains("Planning is available"), "{empty}");
        assert!(
            empty.contains("{\"plan\":[{\"step\":"),
            "empty plan_get supplies an executable next call: {empty}"
        );
        assert_eq!(l.count(), 0, "plan_get does not mutate the ledger");
        // a ledger with steps → the compiled <plan> block, read-only.
        l.set_plan(&["scope it".to_string(), "build it".to_string()]);
        let block = execute_plan_get(&l, false, 20);
        assert!(
            block.starts_with("<plan>\n") && block.ends_with("</plan>"),
            "{block}"
        );
        assert!(block.contains("→ 1. scope it"), "{block}");
        assert!(block.contains("☐ 2. build it"), "{block}");
        assert_eq!(l.count(), 2, "plan_get is read-only");
    }
}

#[cfg(test)]
mod selected_target_tests {
    use super::*;
    use serde_json::json;

    /// A plan approval must not lose the selected nested source's identity.
    #[test]
    fn selected_target_survives_plan_replacement_and_approval_snapshot() {
        let ledger = SessionStepLedger::default();
        let result = execute_update_plan(
            &json!({
                "plan": [{"step": "Extract a component"}],
                "target": {
                    "path": "packages/engine/nested/root.code",
                    "scope": "all tracked implementation files",
                    "evidence": "line inventory: 4301; next candidate 2900",
                    "revision": "Initial selection"
                }
            }),
            &ledger,
            false,
            0,
        );
        assert!(
            result.contains("packages/engine/nested/root.code"),
            "{result}"
        );
        execute_update_plan(&json!({"plan":[{"step":"Verify"}]}), &ledger, false, 0);
        let restored = SessionStepLedger::default();
        restored.restore(
            &serde_json::from_str(&serde_json::to_string(&ledger.snapshot()).unwrap()).unwrap(),
        );
        assert!(plan_block(&restored)
            .unwrap()
            .contains("packages/engine/nested/root.code"));
    }
}

#[cfg(test)]
mod assigned_plan_tests {
    use super::*;
    use serde_json::json;

    /// #3834. A misplaced file list used to open ordinary approval, or
    /// silently keep a previous assignment when the new plan replaced it.
    #[test]
    fn reject_step_local_target_paths_before_changing_the_plan() {
        let ledger = SessionStepLedger::default();
        let mut proposal = json!({"plan": [
            {"step": "Read the test"},
            {"step": "Fix the parser", "target_paths": ["src/parser.rs"], "verify": "cargo test"}
        ]});
        for prior in [false, true] {
            if prior {
                let initial = json!({"target_paths": ["src/a.rs"], "plan": ["Fix A"]});
                assert!(!execute_update_plan(&initial, &ledger, false, 0).starts_with("error:"));
            }
            let before = ledger.snapshot();
            for duplicate in [false, true] {
                if duplicate {
                    proposal["target_paths"] = json!(["src/b.rs"]);
                }
                let reply = execute_update_plan(&proposal, &ledger, false, 0);
                assert!(reply.starts_with("error:") && reply.contains("target_paths"));
                assert_eq!(ledger.snapshot(), before);
                proposal.as_object_mut().unwrap().remove("target_paths");
            }
        }
    }

    /// #2955. Only an explicit file list proposes an editing assignment. A
    /// description, a selected source, and a status tick cannot grant a file.
    #[test]
    fn assigned_plan_paths_survive_status_and_require_approval() {
        let ledger = SessionStepLedger::default();
        let input = json!({"target_paths":["src/parser.rs"],"plan":[{"step":"Trim whitespace","verify":"cargo test"}]});
        let output = execute_update_plan(&input, &ledger, false, 0);
        assert!(output.contains("src/parser.rs"), "{output}");
        let initial = ledger.snapshot();
        assert!(fresh_multi_step_plan(&PlanSnapshot::default(), &initial));
        let serialized = serde_json::to_value(&initial).unwrap();
        assert_eq!(serialized["target_paths"], input["target_paths"]);
        ledger.restore(&serde_json::from_value(serialized).unwrap());
        let output = execute_update_plan(
            &json!({"plan":[{"step":"Trim whitespace","status":"in_progress"}]}),
            &ledger,
            false,
            0,
        );
        assert!(output.contains("src/parser.rs"));
        assert!(!fresh_multi_step_plan(&initial, &ledger.snapshot()));
        for invalid in [json!(["src/"]), json!(["src/x", 42])] {
            let mut bad = input.clone();
            bad["target_paths"] = invalid;
            assert!(
                execute_update_plan(&bad, &ledger, false, 0).starts_with("error:"),
                "{bad}"
            );
            assert_eq!(ledger.snapshot(), initial);
        }
        // #4062: the planner asks to drop the list; it stands until the
        // operator agrees, through a status tick as well.
        for none in [json!([]), json!(null)] {
            ledger.restore(&initial);
            let mut lift = input.clone();
            lift["target_paths"] = none;
            let output = execute_update_plan(&lift, &ledger, false, 0);
            assert!(output.contains("the operator decides"), "{output}");
            let asked = ledger.snapshot();
            assert_eq!(asked.target_paths, initial.target_paths);
            assert!(asked.lift_target_paths);
            assert!(fresh_multi_step_plan(&initial, &asked));
            let tick = json!({"plan":[{"step":"Trim whitespace","status":"in_progress"}]});
            execute_update_plan(&tick, &ledger, false, 0);
            assert!(ledger.snapshot().lift_target_paths);
            // Naming files again withdraws the request.
            execute_update_plan(&input, &ledger, false, 0);
            assert!(!ledger.snapshot().lift_target_paths);
            // A finished plan's list does not reach an unrelated new task.
            let done = json!({"plan":[{"step":"Trim whitespace","status":"completed"}]});
            execute_update_plan(&done, &ledger, false, 0);
            let mut next = lift.clone();
            next["plan"] = json!([{"step":"Write the release notes"}]);
            execute_update_plan(&next, &ledger, false, 0);
            assert_eq!(ledger.snapshot().target_paths, None);
            assert!(!ledger.snapshot().lift_target_paths);
            // A plan with no list has nothing to ask about.
            ledger.clear();
            execute_update_plan(&lift, &ledger, false, 0);
            assert_eq!(ledger.snapshot().target_paths, None);
            assert!(!ledger.snapshot().lift_target_paths);
        }
        ledger.restore(&initial);
        let mut changed = input.clone();
        changed["target_paths"] = json!(["src/other.rs"]);
        execute_update_plan(&changed, &ledger, false, 0);
        assert!(fresh_multi_step_plan(&initial, &ledger.snapshot()));
        let mut changed = input;
        changed["plan"][0]["verify"] = json!("cargo test --all");
        execute_update_plan(&changed, &ledger, false, 0);
        assert!(fresh_multi_step_plan(&initial, &ledger.snapshot()));
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 15:26 EST | Date: 2026-12-27
