//! The session side of shepherd mode (#3370): run an approved plan through
//! members, keep the operator informed, and hand the planner one bounded turn.
//!
//! The round itself is `newt_core::agentic::shepherd`. This module owns only
//! what a session adds: relaying the operator's interrupt as a stop, writing
//! one committed line when a member starts and one when it ends (all a plain
//! or piped surface ever shows of a member, #3334), updating the plan ledger,
//! and persisting the run's trials.

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use newt_core::agentic::roster::Roster;
use newt_core::agentic::shepherd::{
    approved_checks, finished_turn, kept_earlier_note, ledger_after, persist, plan_from_brief,
    return_turn, run_members, split_open_steps, MemberHost, Roles, SeatRoutes, ShepherdRunner,
};
use newt_core::agentic::{PlanRun, Presence, StepLedger};
use newt_core::config::{seat_model_or_session, BackendOverride, SeatModel, ShepherdSeat};
use newt_core::plan::{Plan, SubtaskStatus};
use newt_core::Caveats;

/// A shepherd run the approval hook queued for the loop head.
pub(crate) struct ShepherdStart {
    /// The host and commit displayed for this approval.
    pub checkout: ApprovedCheckout,
    /// The prompt the plan was approved under; the return turn descends from it.
    pub parent: Box<newt_core::TurnPromptContext>,
    /// The session's authority for acting, before any plan clamp.
    pub caveats: Caveats,
    /// How the plan clamp was reached, for what approval owes when the run ends.
    pub entry: newt_core::agentic::PlanEntry,
    /// A person answered the approval question with the steps' acceptance
    /// commands in front of them, so the harness may run those commands.
    /// False under an automatic approval: nobody looked.
    pub checks_approved: bool,
    /// See [`Stopped::tip`]: where this run starts, when it continues one.
    pub base: Option<String>,
    /// Exact seats and routes shown at approval and carried to launch.
    pub seated: Box<SeatedRoles>,
}

/// A run that stopped at a step and is waiting on the planner.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Stopped {
    /// The starting checkout of the run; a continuation belongs to that target.
    pub checkout: Option<(String, String)>,
    /// The last commit its members landed, when they landed any. A run the
    /// operator approves from here starts there and not at the checkout,
    /// which no run switches and which therefore does not hold those steps.
    pub tip: Option<String>,
    /// The planner has had its one turn to correct a refused plan.
    pub corrected: bool,
}

pub(crate) struct ApprovedCheckout {
    /// The original ledger remains the basis for detecting edits.
    pub plan: Box<newt_core::PlanSnapshot>,
    /// File-limited member steps with exactly the checks shown at approval.
    pub scoped: Option<Vec<newt_core::agentic::shepherd::StepSpec>>,
    /// The bound checkout's default for explaining inherited checks.
    pub default_check: Option<String>,
    pub host: Arc<dyn MemberHost>,
    /// Original plan selection, retained across retries.
    pub anchor: String,
    /// Actual commit members will start from, including prior landed work.
    pub start: String,
}

impl ApprovedCheckout {
    /// The plan with the checks members will run, and which open steps the
    /// main session does. Those come from the plan as written: a default
    /// check filled in below must not change who owns a step.
    pub(crate) fn scoped_review(&self) -> Option<(newt_core::PlanSnapshot, Vec<usize>)> {
        let steps = self.scoped.as_ref()?;
        let mut view = self.plan.as_ref().clone();
        let (_, main) = split_open_steps(&view);
        let open =
            view.steps.iter_mut().enumerate().filter(|(i, step)| {
                step.status != newt_core::StepStatus::Done && !main.contains(i)
            });
        for ((_, shown), member) in open.zip(steps) {
            shown.verify.clone_from(&member.verify);
        }
        Some((view, main))
    }
}

/// Resolve once, before approval. A continuation keeps its previously
/// approved base even if the selected branch has moved in the meantime.
pub(crate) fn checkout_for_approval(
    host: Arc<dyn MemberHost>,
    cwd: &std::path::Path,
    plan: &newt_core::PlanSnapshot,
    parent: &newt_core::TurnPromptContext,
    caveats: &Caveats,
    stopped: Option<&Stopped>,
    coder: &newt_core::role_profile::RoleProfile,
) -> Result<ApprovedCheckout, String> {
    let prompt = parent
        .active_operator_prompt()
        .model_text_utf8()
        .map_err(|e| e.to_string())?;
    let (host, anchor) = if let Some((repo, base)) = stopped.and_then(|s| s.checkout.as_ref()) {
        let landed = stopped.is_some_and(|s| s.tip.is_some());
        let mut resumed = plan.clone();
        resumed.cwd.get_or_insert_with(|| repo.clone());
        resumed.base_ref.get_or_insert_with(|| base.clone());
        match host.clone().for_plan(cwd, &resumed, prompt, caveats) {
            Ok(bound) if bound.0.root() == *repo && (bound.1 == *base || !landed) => bound,
            // Its landed steps are on a branch of that checkout.
            _ if landed && (plan.cwd.is_some() || plan.base_ref.is_some()) => {
                return Err(format!(
                    "The stopped run landed steps in {repo} @ {base}, and this plan does not \
                     continue there. To continue it, set cwd to {repo:?} and base_ref to \
                     {base:?} in update_plan. To work elsewhere, the operator can start a new \
                     conversation with /new. The landed branch is kept."
                ));
            }
            // Only a plan that names a checkout moves. One that does not
            // would otherwise fall back to the session's directory.
            Err(why) if plan.cwd.is_none() => return Err(why),
            _ => {
                let moved = host.for_plan(cwd, plan, prompt, caveats)?;
                if let Some(step) = newt_core::agentic::shepherd::passed_check_step(plan) {
                    return Err(format!(
                        "Step {step} passed its check in {repo}, not in {}. In update_plan, \
                         reword it to run it there, or leave it out.",
                        moved.0.root()
                    ));
                }
                moved
            }
        }
    } else {
        host.for_plan(cwd, plan, prompt, caveats)?
    };
    let start = match stopped.and_then(|s| s.tip.as_ref()) {
        Some(tip) => host
            .checkout_tip_containing(tip)
            .unwrap_or_else(|| tip.clone()),
        None => anchor.clone(),
    };
    let default_check = host.default_check();
    newt_core::agentic::shepherd::require_check_commands(plan, coder, default_check.as_deref())?;
    let scoped = if plan.target_paths.is_some() {
        let dir = newt_core::Config::user_config_dir().map(|d| d.join("personas"));
        Some(newt_core::agentic::shepherd::scoped_member_steps(
            plan,
            dir.as_deref(),
            coder,
            default_check.as_deref(),
        )?)
    } else {
        None
    };
    Ok(ApprovedCheckout {
        plan: Box::new(plan.clone()),
        scoped,
        default_check,
        host,
        anchor,
        start,
    })
}

/// What a finished run hands back to the loop.
#[derive(Debug)]
pub(crate) struct ShepherdEnd {
    /// `Some` when a step stopped: the planner's next input, bounded and
    /// harness-written, never a transcript. `None` when every member step
    /// completed. The ledger shows where each step landed.
    pub consult: Option<String>,
    /// One acting turn after a successful run, for unrestricted plans and
    /// for approved steps the main session still owes. A completed scoped
    /// assignment with no further work ends at the notice.
    pub then: Option<String>,
    pub notice: String,
    /// The last commit this run's members landed, or the commit it started
    /// from when they landed nothing more. See [`Stopped::tip`].
    pub tip: Option<String>,
    /// The worktree and branch to publish from, when the run landed every
    /// changed step and the host made one: the session's task worktree.
    pub task_worktree: Option<(PathBuf, String)>,
}

/// Everything a run needs from the session.
pub(crate) struct ShepherdDeps<'a> {
    pub recording: Option<newt_core::agentic::context_history::ContextHistory>,
    pub approved_plan: Box<newt_core::PlanSnapshot>,
    pub scoped: Option<Vec<newt_core::agentic::shepherd::StepSpec>>,
    /// Base commit pinned before approval, even when HEAD has since advanced.
    pub start_commit: Option<String>,
    pub host: Arc<dyn MemberHost>,
    pub roles: Roles,
    /// Where the operator's role files are, for steps that name a role
    /// (#3409 slice 1b). `None`: no step may name one.
    pub role_dir: Option<PathBuf>,
    pub roster: &'a Arc<Roster>,
    pub ledger: &'a dyn StepLedger,
    pub attempts: Option<u32>,
    /// The operator's interrupt for this run (Esc / Ctrl-C).
    pub cancel: &'a AtomicBool,
    /// Where the run's trials are appended; `None` keeps them in memory only.
    pub trials: Option<PathBuf>,
    /// Asked before each step: is shepherd mode still on? Turning it off
    /// takes effect at the next step boundary.
    pub still_on: Box<dyn Fn() -> bool + Send + Sync>,
    /// See [`ShepherdStart::checks_approved`].
    pub checks_approved: bool,
    /// See [`KeepLog`]. `None`: a surface with nowhere to keep a log.
    pub retain: Option<KeepLog<'a>>,
    /// See [`ShepherdStart::base`].
    pub base: Option<String>,
    /// Make the worktree for what the run landed (`[tui] shepherd_worktree`).
    pub task_worktree: bool,
    /// What each seat's member starts on ([`seated_on`]).
    pub routes: SeatRoutes,
}

/// Keeps a finished member's log for later inspection and returns the words
/// that open it (`F4 inspect · /spill open [id]`), or `None` if it could not
/// be kept.
pub(crate) type KeepLog<'a> = &'a dyn Fn(&str) -> Option<String>;

pub(crate) type SeatedRoles = (Roles, Vec<String>, SeatRoutes);

/// The operator's roles seated for this session ([`Roles::seated`]), and
/// the route each seat's member starts on ([`seat_routes`]). Every gate on
/// members asks, so members are never offered for a run that would refuse
/// to start.
///
/// # Errors
/// A seat that cannot start, or a route a member could not run. No member
/// starts.
pub(crate) fn seated_on(
    cfg: &newt_core::ResolvedConfig,
    choice: &crate::BackendChoice,
) -> Result<SeatedRoles, String> {
    validate_seats(cfg, choice).flock
}

/// One line for each seat whose model names no backend, so the operator sees
/// before approving that the session's own model runs there instead. Nothing
/// is said when that is the model the seat asked for.
pub(crate) fn unused_seat_models(
    cfg: &newt_core::ResolvedConfig,
    choice: &crate::BackendChoice,
) -> Vec<String> {
    let (roles, _) = Roles::of_operator();
    [
        (ShepherdSeat::Coder, &roles.coder),
        (ShepherdSeat::Reviewer, &roles.reviewer),
    ]
    .into_iter()
    .filter_map(|(seat, profile)| {
        let own = SeatModel::new(profile.backend.as_deref(), profile.model.as_deref());
        let (_, unused) = seat_model_or_session(cfg, seat, &own).ok()?;
        let unused = unused.filter(|model| choice.active_model.as_ref() != Some(model))?;
        let seat = seat.as_str();
        Some(newt_core::agentic::shepherd::redact_seat_diagnostic(
            &format!(
                "Flock {seat} uses this session's model. `{unused}` is set with no backend; \
                 choose one with /settings shepherd-{seat}."
            ),
        ))
    })
    .collect()
}

pub(crate) struct SeatValidation<T = SeatedRoles> {
    #[cfg(any(feature = "rich-tui", test))]
    pub seats: [Result<SeatModel, String>; 2],
    pub flock: Result<T, String>,
}

pub(crate) fn validate_seats(
    cfg: &newt_core::ResolvedConfig,
    choice: &crate::BackendChoice,
) -> SeatValidation {
    let (mut roles, role_problems) = Roles::of_operator();
    // Use the same config/override resolver as Roles::seated, but retain
    // each result so the approval UI can diagnose both seats at once.
    let models: [Result<SeatModel, String>; 2] = [
        (ShepherdSeat::Coder, &mut roles.coder),
        (ShepherdSeat::Reviewer, &mut roles.reviewer),
    ]
    .map(|(seat, profile)| {
        let own = SeatModel::new(profile.backend.as_deref(), profile.model.as_deref());
        // What it does not use is said at approval ([`unused_seat_models`]).
        let (settled, _) = seat_model_or_session(cfg, seat, &own)?;
        profile.backend.clone_from(&settled.backend);
        profile.model.clone_from(&settled.model);
        Ok(settled)
    });
    let flock = match &models {
        [Ok(_), Ok(_)] => {
            seat_routes(&roles, cfg, choice).map(|routes| (roles, role_problems, routes))
        }
        models => Err(models
            .iter()
            .filter_map(|result| result.as_ref().err())
            .cloned()
            .collect::<Vec<_>>()
            .join(". ")),
    };
    #[cfg(any(feature = "rich-tui", test))]
    let seats =
        models.map(|model| model.and_then(|model| seat_route(&model, cfg, choice).map(|_| model)));
    SeatValidation {
        #[cfg(any(feature = "rich-tui", test))]
        seats,
        flock,
    }
}

/// Resolve a seat as the aggregate resolver does, without the settings
/// editor's additional requirement that the value round-trip through text.
#[cfg(any(feature = "rich-tui", test))]
pub(crate) fn seat_route(
    seat: &SeatModel,
    cfg: &newt_core::ResolvedConfig,
    choice: &crate::BackendChoice,
) -> Result<BackendOverride, String> {
    seat.check(cfg)?;
    let route = if seat.follows_session() {
        follow_route(cfg, choice, true)?
    } else {
        seat.route(cfg, &BackendOverride::default())?
    };
    destination_id(cfg, &route)?;
    Ok(route)
}

/// What each of `roles`' seats starts on: its own backend, or the session's
/// route as it is now ([`session_route`]), each as a member is told it
/// ([`Roles::routes`]).
///
/// # Errors
/// A route a member could not run. No member starts.
pub(crate) fn seat_routes(
    roles: &Roles,
    cfg: &newt_core::ResolvedConfig,
    choice: &crate::BackendChoice,
) -> Result<SeatRoutes, String> {
    let mut routes = roles.routes(cfg, &session_route(roles, cfg, choice)?)?;
    routes.destinations = [
        Some(destination_id(cfg, &routes.coder)?),
        Some(destination_id(cfg, &routes.reviewer)?),
    ];
    Ok(routes)
}

pub(crate) fn destination_id(
    cfg: &newt_core::ResolvedConfig,
    route: &BackendOverride,
) -> Result<String, String> {
    let name = route
        .name
        .as_deref()
        .unwrap_or(BackendOverride::DEFAULT_NAME);
    let endpoint = match route.endpoint.as_deref() {
        Some(endpoint) => endpoint,
        None => {
            let backend = cfg
                .backends
                .iter()
                .find(|backend| backend.name == name)
                .ok_or_else(|| "a flock route has no configured destination".to_string())?;
            if !backend.is_http() {
                return Err(format!(
                    "backend `{name}` is an embedded (model_path) backend; a flock member runs `newt headless`, which drives HTTP backends only"
                ));
            }
            backend.endpoint.as_str()
        }
    };
    Ok(newt_core::agentic::shepherd::member_destination_id(
        name,
        endpoint,
        route.model.as_deref(),
    ))
}

/// What a seat that names no backend starts on ([`follow_route`]); empty
/// when both seats name a backend of their own, and nothing follows.
///
/// # Errors
/// See [`follow_route`].
pub(crate) fn session_route(
    roles: &Roles,
    cfg: &newt_core::ResolvedConfig,
    choice: &crate::BackendChoice,
) -> Result<BackendOverride, String> {
    if !roles.follows_the_session() {
        return Ok(BackendOverride::default());
    }
    follow_route(cfg, choice, true)
}

/// What the session runs, as a member is told it: the model the session
/// drives with its live wire kind and API. A backend the session chose from
/// the config is told by its name, and a member resolving that same config
/// reads the rest there ([`ResolvedConfig::member_route`](newt_core::ResolvedConfig::member_route)).
/// One the config does not declare (the Codex environment, a server the
/// startup picker found) is told by its endpoint, and its key only by where
/// it is read from.
///
/// # Errors
/// A route a member could not run, said before any member starts and never
/// replaced by another: the session has no model of its own (its server
/// picks one, and a member must name one); a member would know its backend
/// by a name this config gives a backend at another endpoint, or a backend
/// the session does not run, and would take that backend's settings and
/// key; the session's own `--backend-*` request could not be said back
/// ([`member_route`](newt_core::ResolvedConfig::member_route)); or an
/// endpoint the config does not declare carries a credential (userinfo, or
/// a query value under a key that names one), which a member's command line
/// would show.
pub(crate) fn follow_route(
    cfg: &newt_core::ResolvedConfig,
    choice: &crate::BackendChoice,
    seat: bool,
) -> Result<BackendOverride, String> {
    let model = choice
        .active_model
        .clone()
        .filter(|model| !model.trim().is_empty());
    let model = model.ok_or(if seat {
        "shepherd: a seat that names no backend runs the session's backend and model, and \
         this session has no model of its own (its server picks one): choose one with \
         /model, or give the seat its own with /settings shepherd-<coder|reviewer> \
         backend=<name> model=<id>"
    } else {
        "this session has no model of its own (its server picks one), and a durable \
         sub-agent runs the session's model: choose one with /model, then try `/flock new` \
         again"
    })?;
    let own_backend = if seat {
        "give the seat a backend of its own with /settings \
         shepherd-<coder|reviewer> backend=<name>"
    } else {
        "switch this session to a backend the config declares, then try `/flock new` again"
    };
    let prefix = if seat { "shepherd: " } else { "" };
    let name = Some(choice.name.clone()).filter(|name| !name.is_empty());
    let known_as = name.as_deref().unwrap_or(BackendOverride::DEFAULT_NAME);
    let route = match cfg.backends().find(|b| b.backend.name == known_as) {
        Some(declared) if choice.declared && declared.backend.endpoint == choice.url => cfg
            .member_route(&declared, Some(model))
            .map_err(|why| format!("{prefix}{why}"))?,
        Some(_) => {
            return Err(format!(
                "{prefix}a member would know the session's backend as `{known_as}`, which \
                 this config declares {}, so it would take that backend's settings and key: \
                 {own_backend}",
                if choice.declared {
                    "at another endpoint"
                } else {
                    "for a backend of its own"
                }
            ))
        }
        None if newt_core::config::url_carries_secrets(&choice.url) => {
            return Err(format!(
                "{prefix}the session's endpoint carries a credential, which a member's \
                 command line would show: declare the backend in the config so a member \
                 can name it, or {own_backend}"
            ))
        }
        None => BackendOverride {
            name,
            endpoint: Some(choice.url.clone()),
            model: Some(model),
            api_key_env: (!choice.declared && choice.name == crate::codex_env::NAME)
                .then(|| crate::codex_env::KEY_ENV.into()),
            ..BackendOverride::default()
        },
    };
    // The session may have changed either since it started (the wire-kind
    // row); neither is a secret, and neither binds a card.
    Ok(BackendOverride {
        kind: Some(choice.kind),
        api: Some(choice.api),
        ..route
    })
}

/// Run the ledger's open member steps and settle the session's side
/// of it: the ledger, the trial file, the notice and the planner's next turn.
pub(crate) async fn drive(
    deps: ShepherdDeps<'_>,
    caveats: &Caveats,
    say: &mut dyn FnMut(String),
) -> ShepherdEnd {
    let before = deps.ledger.snapshot();
    if before != *deps.approved_plan {
        let notice =
            "The plan changed after approval. Review the revised plan before starting members."
                .to_owned();
        say(notice.clone());
        return ShepherdEnd {
            consult: Some(notice.clone()),
            notice,
            then: None,
            tip: deps.base,
            task_worktree: None,
        };
    }
    let (proposed, main_steps) = split_open_steps(&before);
    let steps = deps.scoped.unwrap_or(proposed);
    // Each named role is read once, now, and that copy is what the members
    // run as. A role that does not load stops the run before any member
    // starts: a step never quietly runs as the default coder instead.
    // With no directory of role files only the roles newt ships resolve.
    // Red and green steps are checked against the whole plan, done steps
    // included: a resumed run must not drop the red step its green pairs with.
    let all: Vec<_> = before
        .steps
        .iter()
        .map(|step| newt_core::agentic::shepherd::StepSpec {
            description: step.description.clone(),
            verify: step.verify.clone(),
            role: step.role.clone(),
        })
        .collect();
    // Checked always: a coder seat may itself be a red or green kind.
    let step_roles = newt_core::agentic::shepherd::check_step_kinds(
        &all,
        deps.role_dir.as_deref(),
        &deps.roles.coder,
    )
    .and_then(|()| {
        newt_core::agentic::shepherd::read_step_roles(
            &steps,
            deps.role_dir.as_deref(),
            &deps.roles.coder,
        )
    });
    let step_roles = match step_roles {
        Ok(roles) => roles,
        Err(why) => {
            let notice = format!(
                "shepherd: no member started: a step names a role that cannot be used.\n{why}"
            );
            say(notice.clone());
            return ShepherdEnd {
                consult: Some(format!(
                    "No member started. A step names a role that cannot be used:\n{why}\n\
                     Name a role from the list in update_plan, or leave the step's role out \
                     for the default coder, and submit the plan again."
                )),
                then: None,
                notice,
                tip: deps.base,
                task_worktree: None,
            };
        }
    };
    let mut plan = plan_from_brief(&before, &steps);
    deps.roster.reset();
    let host = Arc::clone(&deps.host);
    let base = deps
        .base
        .clone()
        .filter(|tip| deps.host.checkout_tip_containing(tip).is_none());
    let mut runner = ShepherdRunner::new(
        deps.host,
        deps.roles,
        Arc::clone(deps.roster),
        // The plan approval that queued this run is the human gesture.
        Presence::Prompt,
        deps.routes,
    )
    .with_recording(deps.recording)
    .while_on(deps.still_on)
    .with_ledger(&before)
    // Only while the checkout lacks it: an operator who has taken the landed
    // branch and worked on from it is continued from where they are.
    .with_base(deps.start_commit.or_else(|| base.clone()))
    .with_step_roles(step_roles);
    if deps.checks_approved {
        runner = runner.with_approved_checks(approved_checks(&steps));
    }
    if let Some(attempts) = deps.attempts {
        runner = runner.with_attempts(attempts);
    }
    let retain = deps.retain;
    let run = run_members(
        &mut plan,
        caveats,
        &runner,
        deps.roster,
        deps.cancel,
        &mut |said| {
            // A finished member's row leaves the list; its record stays
            // reachable from the line that says it ended.
            let kept = (!said.log.is_empty())
                .then(|| retain.and_then(|keep| keep(&said.log.join("\n"))))
                .flatten();
            say(match kept {
                Some(open) => format!("{} · log: {open}", said.line),
                None => said.line,
            });
        },
    )
    .await;
    let after = ledger_after(&before, &plan, &main_steps);
    deps.ledger.restore(&after);
    let (trials, _) = runner.trials();
    if let Some(path) = &deps.trials {
        if let Err(error) = persist(&trials, path) {
            say(format!(
                "shepherd: the run's trials were not saved: {error}"
            ));
        }
    }
    // Steps are a chain, so the last one that landed holds all before it.
    let tip = plan
        .subtasks
        .iter()
        .rev()
        .filter(|step| step.status == SubtaskStatus::Done)
        .find_map(|step| step.artifact_ref.as_ref()?.commit.clone())
        .or(deps.base);
    let mut consult = return_turn(&plan, &run);
    // A run that continues a stopped one may land nothing more: the plan it
    // was approved with had only the main session's steps left. What the
    // stopped run landed is then still to be published, and this checkout
    // does not hold it. Live, with no worktree named, the main session
    // rebuilt the landed change by hand in the operator's checkout.
    let earlier = (run.complete && landed_branch(&run).is_none() && base.is_some())
        .then(|| tip.as_deref().and_then(|tip| host.branch_at(tip)))
        .flatten();
    let branch = landed_branch(&run).map(str::to_string).or(earlier);
    // What landed gets a worktree: on the run's branch when every step
    // landed (to publish from), detached at the tip when the run stopped (to
    // read: this checkout does not hold it). A replacement is the host's.
    let made = match (branch.as_deref(), consult.is_some(), &tip) {
        _ if !deps.task_worktree => None,
        (Some(branch), false, _) => Some(
            host.task_worktree(branch, Some(branch))
                .map(|(path, kept)| (path, Some(branch.to_string()), kept)),
        ),
        (_, true, Some(tip)) => Some(
            host.task_worktree(tip, None)
                .map(|(path, kept)| (path, None, kept)),
        ),
        _ => None,
    };
    if let (Some(text), Some(made)) = (consult.as_mut(), &made) {
        text.push_str(&match made {
            Ok((path, _, kept)) => format!(
                "\n\nWhat landed so far is checked out at {path}. Read it there: this checkout \
                 does not hold it. It is not a place to publish from yet.{}",
                kept_sentence(kept.as_deref())
            ),
            Err(why) => format!(
                "\n\nNo worktree could be made for what landed ({why}); this checkout does not \
                 hold it."
            ),
        });
    }
    let task_worktree = match &made {
        Some(Ok((path, Some(branch), _))) => Some((PathBuf::from(path), branch.clone())),
        _ => None,
    };
    // A finished file assignment authorizes no new acting turn in the
    // original checkout. Keep the handoff for approved main-session steps
    // and the usual follow-up for plans without a file list.
    let handoff = before.target_paths.is_none() || !main_steps.is_empty();
    let then = (run.complete && handoff).then(|| {
        let (landed, passed) = step_counts(&plan);
        let mut text = finished_turn(
            landed,
            branch.as_deref().unwrap_or("HEAD"),
            task_worktree
                .as_ref()
                .map(|(path, _)| path.to_string_lossy())
                .as_deref(),
            &after,
        );
        if passed > 0 {
            text.push_str(&format!(" {passed} step(s) passed with no change."));
        }
        text
    });
    ShepherdEnd {
        consult,
        then,
        notice: notice(&plan, &run, base.is_some(), made.as_ref()),
        tip,
        task_worktree,
    }
}

/// What the host did when asked for a worktree: `(path, branch to publish
/// from, earlier worktree kept)`, or why none was made.
type Made = Result<(String, Option<String>, Option<String>), String>;

/// ` The earlier worktree at <path> was kept ...`, or nothing.
fn kept_sentence(kept: Option<&str>) -> String {
    kept.map_or_else(String::new, |path| {
        let note = kept_earlier_note(path);
        let mut chars = note.chars();
        let first = chars.next().map(|c| c.to_ascii_uppercase());
        format!(
            " {}{}.",
            first.into_iter().collect::<String>(),
            chars.as_str()
        )
    })
}

/// Completed steps, split into landings and checks that needed no change.
fn step_counts(plan: &Plan) -> (usize, usize) {
    plan.subtasks
        .iter()
        .filter(|step| step.status == SubtaskStatus::Done)
        .fold((0, 0), |(landed, passed), step| {
            if step.artifact_ref.is_some() {
                (landed + 1, passed)
            } else {
                (landed, passed + 1)
            }
        })
}

/// The branch a run that landed every step left its result on.
fn landed_branch(run: &PlanRun) -> Option<&str> {
    match (&run.failed, &run.consolidated) {
        (None, Some(all)) => all.split('`').nth(1),
        _ => None,
    }
}

/// While a stopped run waits on the planner, did the planner submit a plan
/// this turn that still has steps to hand out? Then approval is due again,
/// whether or not the steps changed: the same plan re-submitted is the
/// planner's answer that the steps were right and should run again, and only
/// the operator can say so.
pub(crate) fn resubmitted_while_consulting(
    consulting: bool,
    submitted_a_plan: bool,
    after: &newt_core::PlanSnapshot,
) -> bool {
    consulting
        && submitted_a_plan
        && after
            .steps
            .iter()
            .any(|s| s.status != newt_core::StepStatus::Done)
}

/// While a plan waits for the operator's answer (the plan clamp is still on
/// and no stopped run is being discussed), every planner turn ends with the
/// approval question, whether or not the plan changed. Nothing else lets the
/// operator approve it. Two live dead ends came from asking only about a
/// "fresh" plan: an amendment that kept a step's text opened no question; and
/// a planner answered "Plan submitted and awaiting operator approval" without
/// calling `update_plan`, three turns running, with the session idle.
pub(crate) fn pending_plan_awaits_answer(
    awaiting: bool,
    consulting: bool,
    after: &newt_core::PlanSnapshot,
) -> bool {
    awaiting
        && !consulting
        && after.len() >= 2
        && after
            .steps
            .iter()
            .any(|s| s.status != newt_core::StepStatus::Done)
}

/// `continued`: the run started from what an earlier, stopped one landed.
/// `made`: what the host did when asked for a worktree; `None` when it was
/// not asked.
fn notice(plan: &Plan, run: &PlanRun, continued: bool, made: Option<&Made>) -> String {
    // Counted from the steps themselves: a run whose last act failed after
    // every step landed still landed every step.
    let (landed, passed) = step_counts(plan);
    let before = if continued {
        ", on top of the steps the stopped run landed. All of them are"
    } else {
        ""
    };
    let mut text = match (&run.failed, &run.consolidated) {
        // Where the work is, and that it is not where the operator is
        // looking: a run lands on a branch and never switches the checkout.
        (None, Some(all)) => match (landed_branch(run), made) {
            (Some(branch), Some(Ok((path, _, kept)))) => format!(
                "shepherd: {landed} step(s) landed{before} on `{branch}`, checked out at {path}. \
                 That worktree is the place to push the branch and open a pull \
                 request from.{}",
                kept_sentence(kept.as_deref())
            ),
            (Some(branch), made) => format!(
                "shepherd: {landed} step(s) landed{before} on `{branch}`. {}This checkout is \
                 unchanged and still shows the tree from before the run; `git switch {branch}` \
                 takes the result.",
                match made {
                    Some(Err(why)) => format!("No worktree was made for it: {why}. "),
                    _ => String::new(),
                }
            ),
            (None, _) => format!("shepherd: {landed} step(s) landed. {all}"),
        },
        (None, None) if run.complete => match made {
            Some(Ok((path, Some(branch), kept))) => format!(
                "shepherd: nothing more landed. What the stopped run landed is on `{branch}`, \
                 checked out at {path}. That worktree is the place to push the branch and open \
                 a pull request from.{}",
                kept_sentence(kept.as_deref())
            ),
            _ => "shepherd: all steps passed; nothing changed.".to_string(),
        },
        (None, None) => format!("shepherd: {landed} step(s) landed."),
        (Some(_), _) => format!(
            "shepherd: stopped at {} after {landed} step(s) landed; handing it to the planner.{}",
            run.dispatched
                .last()
                .map_or("the first step", String::as_str),
            match made {
                Some(Ok((path, _, kept))) => format!(
                    " What landed is checked out at {path}, to read; it is not a place to \
                     publish from yet.{}",
                    kept_sentence(kept.as_deref())
                ),
                Some(Err(why)) => format!(" No worktree was made for what landed: {why}."),
                None => String::new(),
            }
        ),
    };
    if passed > 0 {
        text.push_str(&format!(" {passed} step(s) passed with no change."));
    }
    text
}

#[cfg(test)]
#[path = "shepherd_run_tests.rs"]
mod tests;

#[cfg(all(test, feature = "rich-tui"))]
pub(crate) use tests::approved_test_checkout;

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 22:44 EST | Date: 2026-12-27
