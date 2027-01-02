use super::*;
use async_trait::async_trait;
use newt_core::agentic::roster::Member;
use newt_core::agentic::shepherd::{Change, CheckRun, MemberEnd, Seat};
use newt_core::agentic::{SessionStepLedger, Step, StepStatus};
use newt_core::PlanSnapshot;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

#[cfg(feature = "rich-tui")]
pub(crate) fn approved_test_checkout() -> ApprovedCheckout {
    ApprovedCheckout {
        plan: Box::default(),
        scoped: None,
        default_check: None,
        host: Arc::new(Host {
            default: Mutex::new(Some("just test --lib")),
            ..Host::default()
        }),
        anchor: "approved-anchor".into(),
        start: "approved-start".into(),
    }
}

fn roster() -> Arc<Roster> {
    let ticks = Arc::new(AtomicU64::new(0));
    Roster::new(Arc::new(move || {
        Duration::from_secs(ticks.fetch_add(1, Ordering::Relaxed))
    }))
}

/// A host whose coder writes one line and whose reviewer accepts it. With
/// `hang`, the coder instead waits for a stop, which is how a test holds a
/// member running without a clock.
#[derive(Default)]
struct Host {
    /// A plan can bind a different checkout with its own default command.
    bound: Option<Arc<Self>>,
    /// The checkout at `widget`, with a history of its own.
    nested: Option<Arc<Self>>,
    /// Where this host is; empty for `/ws`.
    at: &'static str,
    default: Mutex<Option<&'static str>>,
    checks: Mutex<Vec<String>>,
    hang: bool,
    no_change: Vec<usize>,
    diffs: Mutex<Vec<String>>,
    /// The base each workspace was opened at, in order.
    opened: Mutex<Vec<String>>,
    /// The commits the session's checkout already holds.
    checkout: Vec<&'static str>,
    /// Each worktree asked for, as `(rev, branch)`; the last is the live one.
    tasks: Mutex<Vec<(String, Option<String>)>>,
    /// Why the host cannot make one.
    task_error: Option<&'static str>,
    /// An earlier worktree the host kept because it holds changes.
    task_kept: Option<&'static str>,
    /// Role, route and approved destination of every member started.
    routes: Mutex<Vec<(String, BackendOverride, Option<String>)>>,
}

#[async_trait]
impl MemberHost for Host {
    fn root(&self) -> String {
        if self.at.is_empty() { "/ws" } else { self.at }.to_string()
    }
    fn open(&self, base_ref: &str) -> Result<String, String> {
        self.opened.lock().unwrap().push(base_ref.to_string());
        let mut diffs = self.diffs.lock().unwrap();
        diffs.push(String::new());
        Ok((diffs.len() - 1).to_string())
    }
    fn check_files(
        &self,
        _: &str,
        files: &newt_core::agentic::shepherd::MemberWrites,
    ) -> Result<(), String> {
        // The fixture worktree has exactly one editable file, f.
        if files.paths().eq(["f"]) {
            Ok(())
        } else {
            Err("unknown file".into())
        }
    }
    async fn run(&self, seat: Seat<'_>, member: &mut Member) -> MemberEnd {
        self.routes.lock().unwrap().push((
            seat.role.to_string(),
            seat.route.clone(),
            seat.destination.map(str::to_string),
        ));
        if seat.role == "coder" {
            if self.hang {
                member.stopped().await;
            } else {
                let index: usize = seat.workspace.parse().unwrap();
                if !self.no_change.contains(&index) {
                    self.diffs.lock().unwrap()[index] = "diff --git a/f b/f\n+x\n".to_string();
                }
            }
        }
        MemberEnd {
            model: "m".to_string(),
            end: Some(newt_core::TurnEndReason::Completed),
            tokens_in: 1_200,
            tokens_out: 300,
            model_calls: Some(1),
            tool_calls: 3,
            write_calls: 1,
            reply: "Looks right.".to_string(),
            verdict_calls: Some(newt_core::agentic::shepherd::verdict_call::Record {
                submitted: vec![
                    newt_core::agentic::shepherd::verdict_call::Submitted::Verdict {
                        verdict: newt_core::agentic::shepherd::VerdictKind::Complete,
                        reason: "done".to_string(),
                    },
                ],
            }),
            error: None,
        }
    }
    fn default_check(&self) -> Option<String> {
        self.default.lock().unwrap().take().map(str::to_owned)
    }
    async fn check(&self, _workspace: &str, command: &str, _run: &Roster) -> CheckRun {
        self.checks.lock().unwrap().push(command.to_owned());
        CheckRun {
            exit: Some(0),
            output: String::new(),
        }
    }
    fn change(&self, workspace: &str) -> Result<Change, String> {
        let diff = self.diffs.lock().unwrap()[workspace.parse::<usize>().unwrap()].clone();
        Ok(Change {
            tree: format!("tree:{diff}"),
            paths: newt_core::agentic::shepherd::diff_stat(&diff).0,
            diff,
        })
    }
    fn land(
        &self,
        workspace: &str,
        _tree: &str,
        _: &str,
        _: &[String],
    ) -> Result<(String, String), String> {
        Ok((format!("shepherd/{workspace}"), format!("c{workspace}")))
    }
    fn consolidate(&self, _: &str, branches: &[String]) -> Result<(String, String), String> {
        Ok(("shepherd/all".to_string(), format!("m{}", branches.len())))
    }
    fn checkout_tip_containing(&self, commit: &str) -> Option<String> {
        self.checkout
            .contains(&commit)
            .then(|| "adopted-head".to_owned())
    }
    fn for_plan(
        self: Arc<Self>,
        _: &std::path::Path,
        plan: &PlanSnapshot,
        _: &str,
        _: &Caveats,
    ) -> Result<(Arc<dyn MemberHost>, String), String> {
        if let Some(nested) = &self.nested {
            let (host, head) = match plan.cwd.as_deref() {
                Some("widget") => (nested.clone(), "widget"),
                _ => (self.clone(), "outer"),
            };
            return match plan.base_ref.as_deref() {
                Some(other) if other != head => Err(format!(
                    "The selected revision {other:?} is unavailable in this checkout. \
                     Fetch the requested revision and set update_plan base_ref to its full commit ID."
                )),
                _ => Ok((host, head.to_owned())),
            };
        }
        Ok((
            self.bound.clone().unwrap_or(self),
            plan.base_ref
                .clone()
                .unwrap_or_else(|| "original".to_owned()),
        ))
    }
    fn task_worktree(
        &self,
        rev: &str,
        branch: Option<&str>,
    ) -> Result<(String, Option<String>), String> {
        if let Some(why) = self.task_error {
            return Err(why.to_string());
        }
        let mut tasks = self.tasks.lock().unwrap();
        tasks.push((rev.to_string(), branch.map(str::to_string)));
        Ok((
            format!("/ws/.scratch/worktrees/task{}", tasks.len()),
            self.task_kept.map(str::to_string),
        ))
    }
    fn branch_at(&self, commit: &str) -> Option<String> {
        // As `land` names them: commit `c<n>` is the tip of `shepherd/<n>`.
        commit
            .strip_prefix('c')
            .map(|workspace| format!("shepherd/{workspace}"))
    }
    fn close(&self, _: &str, _: bool) {}
}

fn ledger(steps: &[(&str, StepStatus)]) -> SessionStepLedger {
    let ledger = SessionStepLedger::default();
    ledger.restore(&PlanSnapshot {
        steps: steps
            .iter()
            .map(|(description, status)| Step::new(*description, *status))
            .collect(),
        ..PlanSnapshot::default()
    });
    ledger
}

fn deps<'a>(
    hang: bool,
    roster: &'a Arc<Roster>,
    ledger: &'a SessionStepLedger,
    cancel: &'a AtomicBool,
) -> ShepherdDeps<'a> {
    ShepherdDeps {
        recording: None,
        approved_plan: Box::new(ledger.snapshot()),
        scoped: None,
        start_commit: None,
        host: Arc::new(Host {
            hang,
            ..Host::default()
        }),
        roles: Roles::bundled(),
        role_dir: None,
        roster,
        ledger,
        attempts: Some(1),
        cancel,
        trials: None,
        still_on: Box::new(|| true),
        checks_approved: false,
        retain: None,
        base: None,
        task_worktree: false,
        routes: SeatRoutes::default(),
    }
}

#[tokio::test(start_paused = true)]
async fn publication_steps_are_left_for_the_main_session() {
    let roster = roster();
    let ledger = ledger(&[
        ("Read the module", StepStatus::Done),
        ("Extract a.rs", StepStatus::Active),
        ("Extract b.rs", StepStatus::Todo),
        ("Add regression coverage", StepStatus::Todo),
        ("Update documentation", StepStatus::Todo),
        ("Commit on the worktree branch", StepStatus::Todo),
        ("Push branch, open PR against base", StepStatus::Todo),
        ("Read PR checks, merge when green", StepStatus::Todo),
    ]);
    let mut before = ledger.snapshot();
    for (step, verify) in before.steps.iter_mut().skip(5).zip([
        "git log --oneline -1",
        "gh pr list",
        "gh pr checks 42",
    ]) {
        step.verify = Some(verify.to_string());
    }
    ledger.restore(&before);
    let cancel = AtomicBool::new(false);
    let host = new_host(None);
    let end = drive(
        on_host(&host, true, &roster, &ledger, &cancel),
        &Caveats::top(),
        &mut |_| {},
    )
    .await;

    let after = ledger.snapshot();
    assert_eq!(
        after.steps[6].status,
        StepStatus::Todo,
        "Push branch, open PR was handed to a coder instead of staying open"
    );
    assert_eq!(host.opened.lock().unwrap().len(), 4);
    assert!(after.steps[..5]
        .iter()
        .all(|s| s.status == StepStatus::Done));
    assert_eq!(after.steps[5].status, StepStatus::Active);
    assert_eq!(after.steps[7].status, StepStatus::Todo);
    assert!(after.steps[5..].iter().all(|s| s.result.is_none()));
    assert!(end.consult.is_none());
    let text = end
        .then
        .expect("the main session receives its remaining steps");
    for (index, step) in before.steps.iter().enumerate().skip(5) {
        assert!(
            text.contains(&format!("{}. {}", index + 1, step.description)),
            "{text}"
        );
    }
    assert!(text.contains("/ws/.scratch/worktrees/task1"), "{text}");
}

#[tokio::test(start_paused = true)]
async fn a_run_completes_the_ledger_and_hands_the_planner_one_bounded_turn() {
    let roster = roster();
    let ledger = ledger(&[
        ("Read the module", StepStatus::Done),
        ("Extract a.rs", StepStatus::Active),
        ("Extract b.rs", StepStatus::Todo),
    ]);
    let cancel = AtomicBool::new(false);
    let mut said = Vec::new();

    let end = drive(
        deps(false, &roster, &ledger, &cancel),
        &Caveats::top(),
        &mut |line| said.push(line),
    )
    .await;

    assert_eq!(
        end.consult, None,
        "the planner is asked nothing when every step lands"
    );
    // The notice says where the work is and that the operator is not
    // looking at it: a run never switches the checkout.
    assert_eq!(
        end.notice,
        "shepherd: 2 step(s) landed on `shepherd/all`. This checkout is unchanged and still \
         shows the tree from before the run; `git switch shepherd/all` takes the result."
    );
    // It receives the returns through the ledger it sees at its next turn.
    let block = newt_core::plan_block(&ledger).unwrap();
    assert!(
        block.contains(
            "✓ 2. Extract a.rs\n     result: landed on `shepherd/0` @ c0 (on that branch, not in this checkout)\n"
        ),
        "{block}"
    );
    assert!(ledger
        .snapshot()
        .steps
        .iter()
        .all(|step| step.status == StepStatus::Done));
    // Each member is announced once when it starts and once when it ends:
    // all a plain or piped surface ever shows of it.
    let starts = said.iter().filter(|l| l.contains(" started: ")).count();
    let ends = said.iter().filter(|l| l.contains(" ended: ")).count();
    assert_eq!((starts, ends), (4, 4), "{said:#?}");
    assert!(said.iter().any(|l| l == "coder started: Extract a.rs"));
    assert!(
        said.iter()
            .any(|l| l.starts_with("✓ reviewer ended: complete")
                || l.starts_with("✓ reviewer ended: completed")),
        "{said:#?}"
    );
}

#[tokio::test(start_paused = true)]
async fn the_operators_interrupt_stops_every_member_and_the_run_ends_itself() {
    let roster = roster();
    let ledger = ledger(&[
        ("Extract a.rs", StepStatus::Active),
        ("Extract b.rs", StepStatus::Todo),
    ]);
    // Tripped before the run: the first tick relays it.
    let cancel = AtomicBool::new(true);
    let mut said = Vec::new();

    let end = drive(
        deps(true, &roster, &ledger, &cancel),
        &Caveats::top(),
        &mut |line| said.push(line),
    )
    .await;

    let consult = end
        .consult
        .expect("a stopped run hands the planner one turn");
    assert!(roster.halted());
    assert!(
        consult.contains("the operator stopped the coder"),
        "{consult}"
    );
    assert!(consult.contains("not started: step-2"));
    assert!(consult.starts_with(newt_core::agentic::PLAN_APPROVAL_PREFIX));
    assert!(
        said.iter().any(|l| l.starts_with("■ coder stopped:")),
        "{said:#?}"
    );
    // Nothing landed, so the plan is as open as it was, and the stopped step
    // says why.
    let after = ledger.snapshot();
    assert_eq!(after.steps[0].status, StepStatus::Active);
    assert_eq!(after.steps[1].status, StepStatus::Todo);
    assert!(after.steps[0]
        .result
        .as_deref()
        .unwrap()
        .starts_with("stopped (blocked): the operator stopped the coder"));
}

/// Turned off before the second step: the first lands, the second never
/// starts, and the planner is told why.
#[tokio::test(start_paused = true)]
async fn turning_the_setting_off_stops_the_run_at_the_next_step() {
    let roster = roster();
    let ledger = ledger(&[
        ("Extract a.rs", StepStatus::Active),
        ("Extract b.rs", StepStatus::Todo),
    ]);
    let cancel = AtomicBool::new(false);
    let asked = Arc::new(AtomicU64::new(0));
    let count = Arc::clone(&asked);
    let mut deps = deps(false, &roster, &ledger, &cancel);
    deps.still_on = Box::new(move || count.fetch_add(1, Ordering::Relaxed) == 0);

    let end = drive(deps, &Caveats::top(), &mut |_| {}).await;

    let consult = end.consult.expect("the planner hears the run stopped");
    assert!(
        consult.contains("turned off before this step started"),
        "{consult}"
    );
    let after = ledger.snapshot();
    assert_eq!(after.steps[0].status, StepStatus::Done);
    assert_eq!(after.steps[1].status, StepStatus::Active);
}

/// #3370: each member of a run starts on the route the session settled for
/// its seat ([`seated_on`]), the coder's and the reviewer's apart.
#[tokio::test(start_paused = true)]
async fn each_member_of_a_run_starts_on_the_route_handed_to_the_run() {
    let roster = roster();
    let ledger = ledger(&[("Extract a.rs", StepStatus::Todo)]);
    let cancel = AtomicBool::new(false);
    let host = Arc::new(Host::default());
    let mut deps = deps(false, &roster, &ledger, &cancel);
    deps.host = Arc::clone(&host) as Arc<dyn MemberHost>;
    let route = |name: &str, model: &str| BackendOverride {
        name: Some(name.into()),
        model: Some(model.into()),
        ..BackendOverride::default()
    };
    deps.routes = SeatRoutes {
        coder: route("dgx", "adopted"),
        reviewer: route("hosted", "big"),
        destinations: [
            Some("approved-coder".into()),
            Some("approved-reviewer".into()),
        ],
    };
    drive(deps, &Caveats::top(), &mut |_| {}).await;
    assert_eq!(
        *host.routes.lock().unwrap(),
        [
            (
                "coder".to_string(),
                route("dgx", "adopted"),
                Some("approved-coder".into())
            ),
            (
                "reviewer".to_string(),
                route("hosted", "big"),
                Some("approved-reviewer".into())
            )
        ]
    );
}

/// A run never switches the checkout, so the checkout does not hold what
/// members landed. A run approved after one stopped therefore starts from
/// the stopped run's last landed commit, and what it lands descends from it.
#[tokio::test(start_paused = true)]
async fn a_run_that_continues_a_stopped_one_starts_from_what_that_one_landed() {
    let roster = roster();
    let ledger = ledger(&[
        ("Extract a.rs", StepStatus::Active),
        ("Extract b.rs", StepStatus::Todo),
        ("Extract c.rs", StepStatus::Todo),
    ]);
    let cancel = AtomicBool::new(false);
    let host = Arc::new(Host::default());
    let on_host = |host: &Arc<Host>| {
        let mut deps = deps(false, &roster, &ledger, &cancel);
        deps.host = Arc::clone(host) as Arc<dyn MemberHost>;
        deps
    };

    // Step a lands; shepherd mode is turned off before b starts.
    let asked = Arc::new(AtomicU64::new(0));
    let count = Arc::clone(&asked);
    let mut first = on_host(&host);
    first.still_on = Box::new(move || count.fetch_add(1, Ordering::Relaxed) == 0);
    let stopped = drive(first, &Caveats::top(), &mut |_| {}).await;
    assert!(stopped.consult.is_some());
    assert_eq!(stopped.tip.as_deref(), Some("c0"));

    // A continuation that lands nothing keeps the tip for the next one.
    let mut idle = on_host(&host);
    idle.base = stopped.tip.clone();
    idle.still_on = Box::new(|| false);
    let still = drive(idle, &Caveats::top(), &mut |_| {}).await;
    assert_eq!(still.tip.as_deref(), Some("c0"));

    let mut second = on_host(&host);
    second.base = still.tip;
    let ended = drive(second, &Caveats::top(), &mut |_| {}).await;

    assert_eq!(ended.consult, None);
    assert_eq!(*host.opened.lock().unwrap(), ["HEAD", "c0", "c1"]);
    assert!(
        ended
            .notice
            .contains("on top of the steps the stopped run landed"),
        "{}",
        ended.notice
    );
    let after = ledger.snapshot();
    assert!(after.steps.iter().all(|s| s.status == StepStatus::Done));
    let first = after.steps[0].result.as_deref().unwrap();
    assert!(first.contains("shepherd/0"), "{first}");
}

/// An operator who took the landed branch, and worked on from it, is
/// continued from where they are: the tip is the base only while the
/// checkout lacks it.
#[tokio::test(start_paused = true)]
async fn a_continuation_starts_from_the_checkout_once_the_checkout_holds_the_tip() {
    let roster = roster();
    let ledger = ledger(&[("Extract b.rs", StepStatus::Active)]);
    let cancel = AtomicBool::new(false);
    let host = Arc::new(Host {
        checkout: vec!["c0"],
        ..Host::default()
    });
    let mut deps = deps(false, &roster, &ledger, &cancel);
    deps.host = Arc::clone(&host) as Arc<dyn MemberHost>;
    let stopped = Stopped {
        checkout: Some((host.root(), "original".into())),
        tip: Some("c0".into()),
        ..Stopped::default()
    };
    let approved = checkout_for_approval(
        host.clone(),
        std::path::Path::new("/ws"),
        &ledger.snapshot(),
        &newt_core::TurnPromptContext::ephemeral_operator("conv-1", "continue", "continue"),
        &Caveats::top(),
        Some(&stopped),
        &Roles::bundled().coder,
    )
    .unwrap();
    assert_eq!(approved.anchor, "original");
    assert_eq!(approved.start, "adopted-head");
    deps.start_commit = Some(approved.start);
    deps.base = stopped.tip;

    let ended = drive(deps, &Caveats::top(), &mut |_| {}).await;

    assert_eq!(*host.opened.lock().unwrap(), ["adopted-head"]);
    assert!(!ended.notice.contains("on top of"), "{}", ended.notice);
}

/// A folder of checkouts: `/ws` at `outer`, and `/ws/widget` at `widget`.
/// Neither holds the other's commit.
fn two_checkouts() -> Arc<dyn MemberHost> {
    Arc::new(Host {
        nested: Some(Arc::new(Host {
            at: "/ws/widget",
            ..Host::default()
        })),
        ..Host::default()
    })
}

fn resume(
    host: Arc<dyn MemberHost>,
    plan: &PlanSnapshot,
    stopped: &Stopped,
) -> Result<ApprovedCheckout, String> {
    checkout_for_approval(
        host.clone(),
        std::path::Path::new(&host.root()),
        plan,
        &newt_core::TurnPromptContext::ephemeral_operator("conv", "test it", "test it"),
        &Caveats::top(),
        Some(stopped),
        &Roles::bundled().coder,
    )
}

/// A run that landed nothing used to hold the corrected plan to its own
/// checkout: the old repository's commit was looked up in the new one, and
/// no `base_ref` the planner sent could get past the check.
#[test]
fn a_stopped_run_that_landed_nothing_lets_the_plan_choose_another_repository() {
    let host = two_checkouts();
    let stopped = Stopped {
        checkout: Some(("/ws".into(), "outer".into())),
        ..Stopped::default()
    };
    let mut plan = ledger(&[("Trim a.rs", StepStatus::Active)]).snapshot();

    // The same plan keeps the commit that was approved.
    let same = resume(host.clone(), &plan, &stopped).unwrap();
    assert_eq!((&*same.host.root(), &*same.start), ("/ws", "outer"));

    plan.cwd = Some("widget".into());
    for base_ref in [None, Some("widget".to_owned())] {
        plan.base_ref = base_ref;
        let moved = resume(host.clone(), &plan, &stopped).unwrap();
        assert_eq!(moved.host.root(), "/ws/widget");
        assert_eq!((&*moved.anchor, &*moved.start), ("widget", "widget"));
    }
}

/// The fixture's `widget` stands for the stopped run's repository here: a
/// plan that names no checkout must not fall back to the session's own.
#[test]
fn a_plan_that_names_no_checkout_stays_with_the_stopped_run() {
    let host = two_checkouts();
    let stopped = Stopped {
        checkout: Some(("widget".into(), "widget".into())),
        ..Stopped::default()
    };
    let mut plan = ledger(&[("Trim a.rs", StepStatus::Active)]).snapshot();
    // `outer` resolves only in the session's directory.
    plan.base_ref = Some("outer".into());
    assert!(resume(host, &plan, &stopped).is_err());
}

/// A check that passed in one repository was shown as done in the next.
#[test]
fn a_check_that_passed_elsewhere_is_not_carried_to_another_repository() {
    let host = two_checkouts();
    let stopped = Stopped {
        checkout: Some(("/ws".into(), "outer".into())),
        ..Stopped::default()
    };
    let mut plan = ledger(&[
        ("Run the tests", StepStatus::Done),
        ("Trim a.rs", StepStatus::Active),
    ])
    .snapshot();
    plan.steps[0].result = Some("nothing to change; its check passes".into());
    assert!(resume(host.clone(), &plan, &stopped).is_ok());
    plan.cwd = Some("widget".into());
    let Err(why) = resume(host.clone(), &plan, &stopped) else {
        panic!("a check was carried to another repository");
    };
    assert!(
        why.contains("Step 1") && why.contains("/ws/widget"),
        "{why}"
    );
    // What a step found can still be read there.
    plan.steps[0].result = Some("Findings: the parser is in a.rs".into());
    assert!(resume(host, &plan, &stopped).is_ok());
}

/// Landed steps are on a branch of the stopped run's repository. A plan for
/// another one would leave them behind, so it is refused with a way out.
#[test]
fn a_stopped_run_that_landed_work_keeps_its_repository_and_says_how_to_leave_it() {
    let host = two_checkouts();
    let stopped = Stopped {
        checkout: Some(("/ws".into(), "outer".into())),
        tip: Some("landed".into()),
        ..Stopped::default()
    };
    let mut plan = ledger(&[("Trim a.rs", StepStatus::Active)]).snapshot();
    plan.cwd = Some("widget".into());
    let Err(why) = resume(host.clone(), &plan, &stopped) else {
        panic!("the landed steps were left behind");
    };
    assert!(why.contains("/ws @ outer"), "{why}");
    assert!(why.contains("/new"), "{why}");
    assert!(!why.contains("Fetch the requested revision"), "{why}");
    // What it asks for is accepted.
    plan.cwd = None;
    plan.base_ref = Some("outer".into());
    let resumed = resume(host, &plan, &stopped).unwrap();
    assert_eq!((&*resumed.anchor, &*resumed.start), ("outer", "landed"));
}

/// Live, "Run cargo test ..." with no command spent three coders, each sent
/// back because it changed nothing. The plan is corrected before any starts.
#[test]
fn a_step_that_only_runs_a_check_needs_its_command_before_members_start() {
    let run = "Run cargo test for the display module to verify green";
    let mut plan = ledger(&[("Read", StepStatus::Done), (run, StepStatus::Active)]).snapshot();
    let start = |plan: &PlanSnapshot, default| {
        let host = Arc::new(Host {
            default: Mutex::new(default),
            ..Host::default()
        });
        checkout_for_approval(
            host,
            std::path::Path::new("/ws"),
            plan,
            &newt_core::TurnPromptContext::ephemeral_operator("conv", "test", "test"),
            &Caveats::top(),
            None,
            &Roles::bundled().coder,
        )
    };
    let Err(why) = start(&plan, None) else {
        panic!("a check with no command was offered to members");
    };
    assert!(why.contains("Step 2") && why.contains("verify"), "{why}");
    // The repository's own check settles it, and so does the step's.
    assert!(start(&plan, Some("just check")).is_ok());
    plan.steps[1].verify = Some("cargo test --lib display".into());
    assert!(start(&plan, None).is_ok());
}

#[test]
fn a_plan_submitted_while_consulting_asks_again_when_steps_remain() {
    let plan = |steps: &[(&str, StepStatus)]| PlanSnapshot {
        steps: steps
            .iter()
            .map(|(description, status)| Step::new(*description, *status))
            .collect(),
        ..PlanSnapshot::default()
    };
    let open = plan(&[("a", StepStatus::Done), ("b", StepStatus::Active)]);
    let finished = plan(&[("a", StepStatus::Done), ("b", StepStatus::Done)]);

    // The same steps re-submitted still ask: that is how a stopped plan is
    // run again.
    assert!(resubmitted_while_consulting(true, true, &open));
    assert!(
        !resubmitted_while_consulting(true, false, &open),
        "a turn that only talked submits nothing"
    );
    assert!(
        !resubmitted_while_consulting(true, true, &finished),
        "nothing left to hand out"
    );
    assert!(
        !resubmitted_while_consulting(false, true, &open),
        "no run is waiting"
    );
}

/// #3370: a plan that waits for the operator's answer keeps its question
/// after every planner turn. Two live dead ends: (1) the planner amended the
/// plan and kept a step, so it was "not fresh" and no question opened;
/// (2) the planner replied "Plan submitted and awaiting operator approval"
/// without calling `update_plan`, the plan was unchanged, no question
/// opened, and nothing else lets the operator approve.
#[test]
fn a_pending_plan_keeps_its_question_changed_or_not() {
    let plan = |steps: &[(&str, StepStatus)]| PlanSnapshot {
        steps: steps
            .iter()
            .map(|(description, status)| Step::new(*description, *status))
            .collect(),
        ..PlanSnapshot::default()
    };
    let before = plan(&[
        ("keep me", StepStatus::Active),
        ("too big", StepStatus::Todo),
    ]);
    let amended = plan(&[
        ("keep me", StepStatus::Active),
        ("smaller", StepStatus::Todo),
    ]);
    // The older rule asks in neither case.
    assert!(!newt_core::fresh_multi_step_plan(&before, &amended));
    assert!(!newt_core::fresh_multi_step_plan(&before, &before));
    assert!(pending_plan_awaits_answer(true, false, &amended));
    assert!(
        pending_plan_awaits_answer(true, false, &before),
        "a turn that submitted nothing still leaves the plan unanswered"
    );
    assert!(
        !pending_plan_awaits_answer(false, false, &before),
        "an approved plan being carried out is not asked about"
    );
    assert!(
        !pending_plan_awaits_answer(true, true, &before),
        "a stopped run's planner turn keeps its own rule"
    );
    let done = plan(&[("a", StepStatus::Done), ("b", StepStatus::Done)]);
    assert!(
        !pending_plan_awaits_answer(true, false, &done),
        "nothing left to approve"
    );
    assert!(
        !pending_plan_awaits_answer(true, false, &plan(&[("only", StepStatus::Active)])),
        "one step is not a plan to approve"
    );
}

/// The planner takes no turn while members run. An operator who types then
/// (the surface calls `Roster::ask`) is answered by the run itself: where
/// each step stands, written by the harness, and that their words are held.
/// The control is the same run with nobody asking: it says none of this.
#[tokio::test(start_paused = true)]
async fn a_question_during_a_run_is_answered_by_the_harness_with_its_status() {
    for asks in [true, false] {
        let roster = roster();
        let ledger = ledger(&[
            ("Extract a.rs", StepStatus::Active),
            ("Extract b.rs", StepStatus::Todo),
        ]);
        let cancel = AtomicBool::new(false);
        let said = Mutex::new(Vec::<String>::new());
        let run = async {
            drive(
                deps(true, &roster, &ledger, &cancel),
                &Caveats::top(),
                &mut |line| said.lock().unwrap().push(line),
            )
            .await
        };
        let operator = async {
            // Wait for the coder to be running, ask, give the run a tick to
            // answer, then stop it so the test ends.
            while roster.rows().is_empty() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            if asks {
                roster.ask();
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
            cancel.store(true, std::sync::atomic::Ordering::SeqCst);
        };
        let (_end, ()) = tokio::join!(run, operator);

        let said = said.into_inner().unwrap();
        let status: Vec<&String> = said
            .iter()
            .filter(|line| line.starts_with("shepherd: ") || line.starts_with("  → "))
            .collect();
        let held = said
            .iter()
            .any(|line| line == newt_core::agentic::shepherd::HELD_FOR_PLANNER);
        if asks {
            assert_eq!(
                status[0], "shepherd: 0 of 2 landed · step 1: attempt 1 of 1.",
                "{said:?}"
            );
            assert!(
                status[1].starts_with("  → 1. Extract a.rs — coder: "),
                "{said:?}"
            );
            assert!(
                said.iter().any(|line| line == "  ☐ 2. Extract b.rs"),
                "{said:?}"
            );
            assert!(held, "{said:?}");
        } else {
            assert!(status.is_empty() && !held, "nobody asked: {said:?}");
        }
        // Either way the stop is a committed line about the step.
        assert!(
            said.iter()
                .any(|line| line.starts_with("✗ step 1 of 2 stopped: ")),
            "{said:?}"
        );
    }
}

/// #3602: a durable `/flock` member is the operator's, not the run's, so the
/// operator's stop ends every step member and leaves the durable one running
/// (`stop_run` must not regress to `stop_all`).
#[tokio::test(start_paused = true)]
async fn a_run_stopped_by_the_operator_leaves_a_durable_member_running() {
    let roster = roster();
    let ledger = ledger(&[
        ("Extract a.rs", StepStatus::Active),
        ("Extract b.rs", StepStatus::Todo),
    ]);
    // A durable member: a roster row whose role is `flock:<name>`. It is
    // there from the start, so the operator waits for a `coder` row instead
    // of `rows().is_empty()`.
    let scout = roster.start("flock:scout", None, "waiting for a message");
    let cancel = AtomicBool::new(false);
    let said = Mutex::new(Vec::<String>::new());
    let run = async {
        drive(
            deps(true, &roster, &ledger, &cancel),
            &Caveats::top(),
            &mut |line| said.lock().unwrap().push(line),
        )
        .await
    };
    let operator = async {
        while !roster
            .rows()
            .iter()
            .any(|row| row.role == "coder" && row.state.is_live())
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        cancel.store(true, std::sync::atomic::Ordering::SeqCst);
    };
    // A run that waited on the scout would hang here instead of failing.
    let (_end, ()) = tokio::time::timeout(Duration::from_secs(600), async {
        tokio::join!(run, operator)
    })
    .await
    .expect("the run ended instead of waiting on the durable member");

    let said = said.into_inner().unwrap();
    assert!(
        said.iter()
            .any(|line| line.starts_with("✗ step 1 of 2 stopped: ")),
        "{said:?}"
    );
    assert!(!scout.stop_requested(), "the durable member keeps running");
}

/// A finished member leaves the list, so the line that says it ended is where
/// its record is found: the surface keeps the log and the line names how to
/// open it. Lines that are not a member's end carry no log and are untouched,
/// and when the run is over nothing is left on the roster for a list to show.
#[tokio::test(start_paused = true)]
async fn a_finished_members_log_is_kept_and_its_line_says_where() {
    let roster = roster();
    let ledger = ledger(&[
        ("Extract a.rs", StepStatus::Active),
        ("Extract b.rs", StepStatus::Todo),
    ]);
    let cancel = AtomicBool::new(false);
    let kept = Mutex::new(Vec::<String>::new());
    let keep = |log: &str| {
        let mut kept = kept.lock().unwrap();
        kept.push(log.to_string());
        Some(format!("/spill open [k{}]", kept.len()))
    };
    let mut said = Vec::new();
    let mut deps = deps(false, &roster, &ledger, &cancel);
    deps.retain = Some(&keep);
    drive(deps, &Caveats::top(), &mut |line| said.push(line)).await;

    let ended: Vec<&String> = said
        .iter()
        .filter(|line| line.contains(" ended: "))
        .collect();
    assert_eq!(ended.len(), 4, "a coder and a reviewer per step: {said:?}");
    for (index, line) in ended.iter().enumerate() {
        assert!(
            line.ends_with(&format!(" · log: /spill open [k{}]", index + 1)),
            "{line}"
        );
    }
    let kept = kept.into_inner().unwrap();
    assert_eq!(kept.len(), 4);
    assert!(
        kept[0].contains("brief to the coder") || kept[0].contains("closing message"),
        "the kept text is the member's own record: {}",
        kept[0]
    );
    // Start lines and step lines carry no log, so nothing is appended.
    for line in said.iter().filter(|line| !line.contains(" ended: ")) {
        assert!(!line.contains("/spill open"), "{line}");
    }
    assert!(
        said.iter()
            .any(|line| line.starts_with("✓ step 1 of 2 landed on `")),
        "{said:?}"
    );
    // The run is over: no steps, and no member still working.
    assert_eq!(roster.headline(), None);
    assert!(roster.rows().iter().all(|row| !row.state.is_live()));
}

/// A host, its deps with the worktree setting `on`, and the ledger of `n`
/// open steps, for the task-worktree tests.
fn on_host<'a>(
    host: &Arc<Host>,
    on: bool,
    roster: &'a Arc<Roster>,
    ledger: &'a SessionStepLedger,
    cancel: &'a AtomicBool,
) -> ShepherdDeps<'a> {
    let mut deps = deps(false, roster, ledger, cancel);
    deps.host = Arc::clone(host) as Arc<dyn MemberHost>;
    deps.task_worktree = on;
    deps
}

fn new_host(task_error: Option<&'static str>) -> Arc<Host> {
    Arc::new(Host {
        task_error,
        ..Host::default()
    })
}

/// #3370: a run that lands every step leaves the session a worktree on the
/// run's branch to publish from, recorded as the task worktree, and the
/// notice says what is left to do instead of advising `git switch`.
#[tokio::test(start_paused = true)]
async fn a_finished_run_leaves_a_worktree_on_its_branch_to_publish_from() {
    let roster = roster();
    let ledger = ledger(&[
        ("Extract a.rs", StepStatus::Active),
        ("Extract b.rs", StepStatus::Todo),
    ]);
    let cancel = AtomicBool::new(false);
    let host = new_host(None);

    let end = drive(
        on_host(&host, true, &roster, &ledger, &cancel),
        &Caveats::top(),
        &mut |_| {},
    )
    .await;

    assert_eq!(
        *host.tasks.lock().unwrap(),
        [("shepherd/all".to_string(), Some("shepherd/all".to_string()))]
    );
    assert_eq!(
        end.task_worktree,
        Some((
            PathBuf::from("/ws/.scratch/worktrees/task1"),
            "shepherd/all".to_string()
        ))
    );
    assert!(
        end.notice.contains("/ws/.scratch/worktrees/task1"),
        "{}",
        end.notice
    );
    assert!(end.notice.contains("`shepherd/all`"), "{}", end.notice);
    assert!(
        end.notice.contains(
            "That worktree is the place to push the branch and open a pull request from."
        ),
        "{}",
        end.notice
    );
    assert!(!end.notice.contains("Work there"), "{}", end.notice);
    assert!(!end.notice.contains("git switch"), "{}", end.notice);
}

/// With the setting off nothing is added and the notice is today's.
#[tokio::test(start_paused = true)]
async fn with_the_setting_off_no_worktree_is_made_and_the_notice_is_unchanged() {
    let roster = roster();
    let ledger = ledger(&[("Extract a.rs", StepStatus::Active)]);
    let cancel = AtomicBool::new(false);
    let host = new_host(None);

    let end = drive(
        on_host(&host, false, &roster, &ledger, &cancel),
        &Caveats::top(),
        &mut |_| {},
    )
    .await;

    assert!(host.tasks.lock().unwrap().is_empty());
    assert_eq!(end.task_worktree, None);
    assert_eq!(
        end.notice,
        "shepherd: 1 step(s) landed on `shepherd/all`. This checkout is unchanged and still \
         shows the tree from before the run; `git switch shepherd/all` takes the result."
    );
}

/// A worktree that cannot be added changes nothing about the run: the notice
/// says why, in plain words, and still tells where the result is.
#[tokio::test(start_paused = true)]
async fn when_the_worktree_cannot_be_added_the_notice_says_why() {
    let roster = roster();
    let ledger = ledger(&[("Extract a.rs", StepStatus::Active)]);
    let cancel = AtomicBool::new(false);
    let host = new_host(Some("disk full"));

    let end = drive(
        on_host(&host, true, &roster, &ledger, &cancel),
        &Caveats::top(),
        &mut |_| {},
    )
    .await;

    assert_eq!(end.task_worktree, None);
    assert!(
        end.notice
            .starts_with("shepherd: 1 step(s) landed on `shepherd/all`."),
        "{}",
        end.notice
    );
    assert!(
        end.notice
            .contains("No worktree was made for it: disk full."),
        "{}",
        end.notice
    );
    assert!(
        end.notice
            .contains("`git switch shepherd/all` takes the result"),
        "{}",
        end.notice
    );
    assert!(ledger
        .snapshot()
        .steps
        .iter()
        .all(|step| step.status == StepStatus::Done));
}

fn stop_after_first(deps: &mut ShepherdDeps<'_>) {
    let asked = Arc::new(AtomicU64::new(0));
    deps.still_on = Box::new(move || asked.fetch_add(1, Ordering::Relaxed) == 0);
}

/// A run that stops with a step landed leaves one worktree, detached at the
/// tip, and the planner is told where to read what landed (not the checkout).
/// It is not recorded as the task worktree: nothing is to be published yet.
/// A stopped run that landed nothing makes none.
#[tokio::test(start_paused = true)]
async fn a_stopped_run_leaves_a_worktree_at_its_tip_for_the_planner_to_read() {
    let roster = roster();
    let ledger = ledger(&[
        ("Extract a.rs", StepStatus::Active),
        ("Extract b.rs", StepStatus::Todo),
    ]);
    let cancel = AtomicBool::new(false);
    let host = new_host(None);
    let mut deps = on_host(&host, true, &roster, &ledger, &cancel);
    stop_after_first(&mut deps);

    let end = drive(deps, &Caveats::top(), &mut |_| {}).await;

    assert_eq!(*host.tasks.lock().unwrap(), [("c0".to_string(), None)]);
    assert_eq!(end.task_worktree, None, "nothing to publish from yet");
    let consult = end.consult.expect("the planner is handed the stopped run");
    assert!(
        consult.contains("/ws/.scratch/worktrees/task1"),
        "{consult}"
    );
    assert!(
        consult.contains("not a place to publish from yet"),
        "{consult}"
    );
    assert!(
        end.notice.contains("/ws/.scratch/worktrees/task1"),
        "{}",
        end.notice
    );

    // Nothing landed: no worktree.
    let nothing = new_host(None);
    let idle = ledger_of_one();
    let mut deps = on_host(&nothing, true, &roster, &idle, &cancel);
    deps.still_on = Box::new(|| false);
    let end = drive(deps, &Caveats::top(), &mut |_| {}).await;
    assert!(nothing.tasks.lock().unwrap().is_empty());
    assert!(!end.consult.unwrap().contains(".scratch"));
}

fn ledger_of_one() -> SessionStepLedger {
    ledger(&[("Extract a.rs", StepStatus::Active)])
}

/// A run that continues a stopped one ends with one worktree, at the final
/// tip: the host is asked again and replaces the earlier one.
#[tokio::test(start_paused = true)]
async fn a_continued_run_ends_with_one_worktree_at_the_final_tip() {
    let roster = roster();
    let ledger = ledger(&[
        ("Extract a.rs", StepStatus::Active),
        ("Extract b.rs", StepStatus::Todo),
    ]);
    let cancel = AtomicBool::new(false);
    let host = new_host(None);
    let mut first = on_host(&host, true, &roster, &ledger, &cancel);
    stop_after_first(&mut first);
    let stopped = drive(first, &Caveats::top(), &mut |_| {}).await;

    let mut second = on_host(&host, true, &roster, &ledger, &cancel);
    second.base = stopped.tip;
    let ended = drive(second, &Caveats::top(), &mut |_| {}).await;

    let tasks = host.tasks.lock().unwrap();
    assert_eq!(
        *tasks,
        [
            ("c0".to_string(), None),
            ("shepherd/all".to_string(), Some("shepherd/all".to_string()))
        ]
    );
    assert_eq!(
        ended.task_worktree.map(|(_, branch)| branch).as_deref(),
        Some("shepherd/all")
    );
}

/// #3370, live: a run stopped after one step landed; the plan was approved
/// again with only "push and open a pull request" left. That run had no
/// member step, so it landed nothing, the session was told "nothing changed"
/// and given no worktree, and it rebuilt the landed change by hand in the
/// operator's checkout. What the stopped run landed is what there is to
/// publish: the session gets a worktree on that branch and is told so.
#[tokio::test(start_paused = true)]
async fn a_continuation_with_only_publication_left_publishes_what_the_stopped_run_landed() {
    let roster = roster();
    let ledger = ledger(&[
        ("Extract a.rs", StepStatus::Active),
        ("Extract b.rs", StepStatus::Todo),
    ]);
    let cancel = AtomicBool::new(false);
    let host = new_host(None);
    let mut first = on_host(&host, true, &roster, &ledger, &cancel);
    stop_after_first(&mut first);
    let stopped = drive(first, &Caveats::top(), &mut |_| {}).await;
    assert_eq!(stopped.tip.as_deref(), Some("c0"));

    // The planner's revised plan: the landed step done, publication left.
    let mut done = Step::new("Extract a.rs", StepStatus::Done);
    done.result = Some("landed".to_string());
    ledger.restore(&PlanSnapshot {
        steps: vec![
            done,
            Step::new(
                "Push the branch and open one pull request",
                StepStatus::Active,
            ),
        ],
        ..PlanSnapshot::default()
    });
    let mut second = on_host(&host, true, &roster, &ledger, &cancel);
    second.base = stopped.tip;
    let ended = drive(second, &Caveats::top(), &mut |_| {}).await;

    assert_eq!(ended.consult, None);
    // No member was seated, and the worktree is on the stopped run's branch.
    assert_eq!(host.opened.lock().unwrap().len(), 1);
    assert_eq!(
        host.tasks.lock().unwrap().last().unwrap(),
        &("shepherd/0".to_string(), Some("shepherd/0".to_string()))
    );
    let (path, branch) = ended.task_worktree.expect("a place to publish from");
    assert_eq!(branch, "shepherd/0");
    let then = ended.then.expect("the main session's turn");
    assert!(
        then.contains("What the earlier, stopped run landed is on `shepherd/0`"),
        "{then}"
    );
    assert!(then.contains(&*path.to_string_lossy()), "{then}");
    assert!(
        then.contains("Push the branch and open one pull request"),
        "{then}"
    );
    assert!(!then.contains("nothing changed"), "{then}");
    assert!(
        ended.notice.starts_with(
            "shepherd: nothing more landed. What the stopped run landed is on `shepherd/0`"
        ),
        "{}",
        ended.notice
    );
}

/// An earlier worktree with uncommitted changes is left where it is, and the
/// notice for the new run (and the planner's turn, when stopped) says so.
#[tokio::test(start_paused = true)]
async fn an_earlier_worktree_that_was_kept_is_named_in_the_notice() {
    let roster = roster();
    let cancel = AtomicBool::new(false);
    let kept = "/ws/.scratch/worktrees/old";
    let wording =
        format!("The earlier worktree at {kept} was kept because it has uncommitted changes.");

    let ledger = ledger(&[("Extract a.rs", StepStatus::Active)]);
    let host = new_host(None);
    let host = Arc::new(Host {
        task_kept: Some(kept),
        ..Arc::try_unwrap(host).ok().unwrap()
    });
    let end = drive(
        on_host(&host, true, &roster, &ledger, &cancel),
        &Caveats::top(),
        &mut |_| {},
    )
    .await;
    assert!(end.notice.contains(&wording), "{}", end.notice);
    assert!(end.task_worktree.is_some(), "the new one is still made");

    let ledger = self::ledger(&[
        ("Extract a.rs", StepStatus::Active),
        ("Extract b.rs", StepStatus::Todo),
    ]);
    let mut deps = on_host(&host, true, &roster, &ledger, &cancel);
    stop_after_first(&mut deps);
    let end = drive(deps, &Caveats::top(), &mut |_| {}).await;
    assert!(end.notice.contains(&wording), "{}", end.notice);
    assert!(end.consult.unwrap().contains(&wording));
}

/// #3370: a run that lands every step hands the main session exactly one
/// turn, so the rest of the operator's request is not left waiting for a
/// person to type. It states facts and one conditional, and never tells the
/// model to publish: that comes from the operator's request.
#[tokio::test(start_paused = true)]
async fn a_finished_run_hands_the_main_session_one_conditional_turn() {
    let roster = roster();
    let ledger = ledger(&[
        ("Extract a.rs", StepStatus::Active),
        ("Extract b.rs", StepStatus::Todo),
    ]);
    let cancel = AtomicBool::new(false);
    let host = new_host(None);

    let end = drive(
        on_host(&host, true, &roster, &ledger, &cancel),
        &Caveats::top(),
        &mut |_| {},
    )
    .await;

    assert_eq!(end.consult, None, "the planner is still asked nothing");
    let text = end.then.expect("one turn is pending for the main session");
    assert!(text.starts_with(newt_core::agentic::PLAN_APPROVAL_PREFIX));
    assert!(
        text.contains("2 step(s) landed on `shepherd/all`"),
        "{text}"
    );
    assert!(text.contains("/ws/.scratch/worktrees/task1"), "{text}");
    assert!(
        text.contains("asked for anything after these steps, do that now"),
        "{text}"
    );
    assert!(text.contains("asked for nothing more"), "{text}");
    assert!(text.contains("stop"), "{text}");
    for word in ["push", "pull request", "merge"] {
        assert!(
            !text.to_lowercase().contains(word),
            "the harness does not instruct `{word}`: {text}"
        );
    }
}

/// Without a task worktree the turn says this checkout does not hold the
/// result, and names the branch that does.
#[tokio::test(start_paused = true)]
async fn a_finished_run_without_a_worktree_says_this_checkout_lacks_the_result() {
    for (on, error) in [(false, None), (true, Some("disk full"))] {
        let roster = roster();
        let ledger = ledger(&[("Extract a.rs", StepStatus::Active)]);
        let cancel = AtomicBool::new(false);
        let host = new_host(error);

        let end = drive(
            on_host(&host, on, &roster, &ledger, &cancel),
            &Caveats::top(),
            &mut |_| {},
        )
        .await;

        let text = end.then.expect("a turn");
        assert!(
            text.contains("1 step(s) landed on `shepherd/all`"),
            "{text}"
        );
        assert!(text.contains("This checkout does not hold it"), "{text}");
        assert!(!text.contains("checked out at"), "{text}");
        assert!(text.contains("asked for nothing more"), "{text}");
    }
}

/// A run that stopped hands the planner its turn and nothing else.
#[tokio::test(start_paused = true)]
async fn a_stopped_run_hands_back_to_the_planner_and_no_main_session_turn() {
    let roster = roster();
    let ledger = ledger(&[("Extract a.rs", StepStatus::Active)]);
    let cancel = AtomicBool::new(true);

    let end = drive(
        deps(true, &roster, &ledger, &cancel),
        &Caveats::top(),
        &mut |_| {},
    )
    .await;

    assert!(end.consult.is_some(), "the planner is handed a turn");
    assert_eq!(end.then, None);
}

/// Both mixed and entirely check-only plans finish the ledger and hand the
/// main session its turn. Only actual landings create a task worktree.
#[tokio::test(start_paused = true)]
async fn no_change_steps_finish_with_honest_counts_and_a_main_session_turn() {
    for no_change in [vec![1], vec![0, 1]] {
        let roster = roster();
        let ledger = ledger(&[("First", StepStatus::Active), ("Second", StepStatus::Todo)]);
        let mut snapshot = ledger.snapshot();
        for step in &mut snapshot.steps {
            step.verify = Some("cargo check".into());
        }
        ledger.restore(&snapshot);
        let cancel = AtomicBool::new(false);
        let passed = no_change.len();
        let host = Arc::new(Host {
            no_change,
            ..Arc::try_unwrap(new_host(None)).ok().unwrap()
        });
        let mut said = Vec::new();
        let end = drive(
            on_host(&host, true, &roster, &ledger, &cancel),
            &Caveats::top(),
            &mut |line| said.push(line),
        )
        .await;

        assert_eq!(end.consult, None);
        let then = end.then.expect("every finished plan hands back a turn");
        let counts = format!("{passed} step(s) passed with no change");
        assert!(end.notice.contains(&counts), "{}", end.notice);
        assert!(then.contains(&counts), "{then}");
        assert!(then.contains("asked for nothing more"), "{then}");
        assert!(said
            .iter()
            .any(|line| line.contains("step 2 of 2: nothing to change; its check passes")));
        let after = ledger.snapshot();
        assert!(after
            .steps
            .iter()
            .all(|step| step.status == StepStatus::Done));
        assert_eq!(
            after.steps[1].result.as_deref(),
            Some("nothing to change; its check passes")
        );
        if passed == 2 {
            assert!(end.notice.contains("nothing changed"));
            assert!(then.contains("nothing changed"));
            assert!(host.tasks.lock().unwrap().is_empty());
            assert_eq!(end.task_worktree, None);
            assert_eq!(end.tip, None);
            assert_eq!(*host.opened.lock().unwrap(), ["HEAD", "HEAD"]);
        } else {
            assert!(end.notice.contains("1 step(s) landed"));
            assert!(then.contains("1 step(s) landed on `shepherd/all`"));
            assert_eq!(end.task_worktree.unwrap().1, "shepherd/all");
            assert_eq!(host.tasks.lock().unwrap().len(), 1);
            assert_eq!(end.tip.as_deref(), Some("c0"));
            assert_eq!(*host.opened.lock().unwrap(), ["HEAD", "c0"]);
        }
    }
}

/// A seat that names no backend starts on what the session runs, however the
/// session chose it: a backend it chose from the config by that backend's
/// name, with the session's own flags where they shaped it, and one it did
/// not by its endpoint. A route a member could not run is refused, never
/// replaced, and a key travels only as where it is read from.
#[test]
fn a_seat_that_names_no_backend_starts_on_the_route_the_session_runs() {
    use newt_core::config::BackendConfig;
    use newt_core::{BackendKind, OpenAiApi, ResolvedConfig};
    let follows = Roles::bundled();
    let config = |backends: Vec<BackendConfig>| newt_core::Config {
        backends,
        ..Default::default()
    };
    let dgx = BackendConfig {
        name: "dgx".into(),
        endpoint: "http://router:8080".into(),
        model: Some("declared".into()),
        api_key_file: Some("/vault/token".into()),
        card: Some("declared-card".into()),
        ..Default::default()
    };
    let cfg = ResolvedConfig::unrequested(config(vec![dgx.clone()]));
    let choice = |name: &str, url: &str, model: Option<&str>| {
        crate::BackendChoice::synthesized(
            name,
            url.into(),
            BackendKind::Openai,
            model.map(str::to_string),
        )
    };
    let declared = |name: &str, url: &str, model: Option<&str>| crate::BackendChoice {
        declared: true,
        ..choice(name, url, model)
    };
    // A configured backend: its name, the model the session drives and its
    // live wire. The endpoint, key file and card the member reads from the
    // same config, so the declared card is not rebound to `adopted`.
    let mut configured = declared("dgx", "http://router:8080", Some("adopted"));
    configured.api = OpenAiApi::Responses;
    assert_eq!(
        session_route(&follows, &cfg, &configured),
        Ok(BackendOverride {
            name: Some("dgx".into()),
            model: Some("adopted".into()),
            kind: Some(BackendKind::Openai),
            api: Some(OpenAiApi::Responses),
            ..BackendOverride::default()
        })
    );
    // The session's own `--backend-*` flags shaped it: they reach the member,
    // and a card they bound to another model than the session runs is
    // refused rather than rebound.
    let flagged = |flags: BackendOverride| {
        ResolvedConfig::assemble_for_test(config(vec![dgx.clone()]), &[], Some(flags)).unwrap()
    };
    let keyed = flagged(BackendOverride {
        name: Some("dgx".into()),
        api_key_env: Some("DGX_KEY".into()),
        ..BackendOverride::default()
    });
    let route = session_route(&follows, &keyed, &configured).unwrap();
    assert_eq!(route.api_key_env.as_deref(), Some("DGX_KEY"));
    let carded = flagged(BackendOverride {
        name: Some("dgx".into()),
        card: Some("rebound".into()),
        ..BackendOverride::default()
    });
    let refused = session_route(&follows, &carded, &configured).unwrap_err();
    assert!(
        refused.starts_with("shepherd: `--backend-card rebound`"),
        "{refused}"
    );
    // A fallback the session made up (the legacy variables, `[dgx]`,
    // localhost) has no name and no key: told where it is, the member calls
    // it `cli`.
    let fallback = choice("", "http://localhost:11434", Some("small"));
    let route = session_route(&follows, &cfg, &fallback).unwrap();
    assert_eq!(
        (route.name, route.endpoint.as_deref(), route.api_key_env),
        (None, Some("http://localhost:11434"), None)
    );
    // The Codex environment: its key by the variable it is read from.
    let codex = crate::codex_env::codex_env_backend(
        Some("http://compat:8000/v1"),
        Some("the-key-itself"),
        Some("gpt"),
        None,
        true,
    )
    .unwrap();
    let route = session_route(&follows, &cfg, &codex).unwrap();
    assert_eq!(route.name.as_deref(), Some("openai-env"));
    assert_eq!(route.api_key_env.as_deref(), Some("OPENAI_API_KEY"));
    assert!(!format!("{route:?}").contains("the-key-itself"));
    // A configured backend that shares the Codex name keeps its own key:
    // its member is never told to send OPENAI_API_KEY there. And a Codex
    // session is never told by a name this config gives its own backend,
    // even at the same endpoint: that backend's key is not the session's.
    let named_alike = ResolvedConfig::unrequested(config(vec![BackendConfig {
        name: "openai-env".into(),
        endpoint: "http://compat:8000".into(),
        api_key_file: Some("/vault/lab".into()),
        ..Default::default()
    }]));
    let lab = declared("openai-env", "http://compat:8000", Some("m"));
    let route = session_route(&follows, &named_alike, &lab).unwrap();
    assert_eq!((route.api_key_env, route.endpoint), (None, None));
    let refused = session_route(&follows, &named_alike, &codex).unwrap_err();
    assert!(
        refused.contains("`openai-env`, which this config declares for a backend of its own"),
        "{refused}"
    );
    // A choice made from a backend the config has since dropped is told by
    // its endpoint, and with no key: its key was that backend's, not Codex's.
    let dropped = declared("openai-env", "http://compat:8000", Some("m"));
    let route = session_route(&follows, &cfg, &dropped).unwrap();
    assert_eq!(
        (route.endpoint.as_deref(), route.api_key_env),
        (Some("http://compat:8000"), None)
    );
    // An endpoint the config does not declare that carries a credential is
    // refused, without repeating it: a member's command line would show it.
    let secret = choice("", "https://svc:s3cret@proxy.example", Some("m"));
    let refused = session_route(&follows, &cfg, &secret).unwrap_err();
    assert!(
        refused.contains("credential") && !refused.contains("s3cret"),
        "{refused}"
    );
    // The server picks the session's model: refused, saying how to name one.
    let picks = declared("dgx", "http://router:8080", None);
    let refused = session_route(&follows, &cfg, &picks).unwrap_err();
    assert!(
        refused.contains("/model") && refused.contains("/settings shepherd-"),
        "{refused}"
    );
    // One seat on its own backend: the other still follows, and is still
    // refused a route it cannot run.
    let mut mixed = Roles::bundled();
    mixed.coder.backend = Some("dgx".into());
    assert_eq!(
        session_route(&mixed, &cfg, &configured),
        session_route(&follows, &cfg, &configured)
    );
    assert!(session_route(&mixed, &cfg, &picks).is_err());
    // Both seats on their own backends: nothing follows, nothing is refused.
    let mut own = mixed;
    own.reviewer.backend = Some("dgx".into());
    assert_eq!(
        session_route(&own, &cfg, &picks),
        Ok(BackendOverride::default())
    );
    // A name this config gives another endpoint is refused: the member would
    // take that backend's key there.
    let elsewhere = declared("dgx", "http://other:9000", Some("m"));
    let refused = session_route(&follows, &cfg, &elsewhere).unwrap_err();
    assert!(
        refused.contains("`dgx`, which this config declares at another endpoint"),
        "{refused}"
    );
    let defines_cli = ResolvedConfig::unrequested(config(vec![BackendConfig {
        name: "cli".into(),
        endpoint: "http://other:9000".into(),
        ..Default::default()
    }]));
    let refused = session_route(&follows, &defines_cli, &fallback).unwrap_err();
    assert!(refused.contains("`cli`"), "{refused}");
}

/// #3370: a seat's own backend is told as the session's config has it, the
/// session's own flags included where they shaped that backend; every seat
/// is settled before any member starts, and one that cannot be is named.
#[test]
fn each_seat_is_settled_before_a_run_and_one_that_cannot_be_is_named() {
    use newt_core::config::BackendConfig;
    use newt_core::{BackendKind, ResolvedConfig};
    let declared = |name: &str, endpoint: &str| BackendConfig {
        name: name.into(),
        endpoint: endpoint.into(),
        model: Some(format!("{name}-model")),
        ..Default::default()
    };
    let base = newt_core::Config {
        backends: vec![
            declared("dgx", "http://router:8080"),
            declared("hosted", "http://hosted:1"),
        ],
        ..Default::default()
    };
    // The session moved `hosted` with its own flags: the reviewer, seated
    // there, is told the move too, so it does not resolve the declared one.
    let moved = BackendOverride {
        name: Some("hosted".into()),
        endpoint: Some("http://moved:2".into()),
        ..BackendOverride::default()
    };
    let cfg = ResolvedConfig::assemble_for_test(base, &[], Some(moved.clone())).unwrap();
    let choice = crate::BackendChoice {
        declared: true,
        ..crate::BackendChoice::synthesized(
            "dgx",
            "http://router:8080".into(),
            BackendKind::Openai,
            Some("adopted".into()),
        )
    };
    let mut roles = Roles::bundled();
    roles.reviewer.backend = Some("hosted".into());
    let routes = seat_routes(&roles, &cfg, &choice).unwrap();
    assert_eq!(Ok(routes.coder), follow_route(&cfg, &choice, true));
    assert_eq!(
        routes.reviewer,
        BackendOverride {
            model: Some("hosted-model".into()),
            ..moved
        }
    );
    roles.coder.backend = Some("gone".into());
    let refused = seat_routes(&roles, &cfg, &choice).unwrap_err();
    assert!(
        refused.starts_with("shepherd-coder: backend `gone`"),
        "{refused}"
    );
}

/// A seat on an embedded (`model_path`) backend is refused before members
/// are offered: `newt headless` drives HTTP backends only.
#[test]
fn a_seat_on_an_embedded_backend_is_refused_before_members_are_offered() {
    use newt_core::config::BackendConfig;
    use newt_core::{BackendKind, ResolvedConfig};
    let declared = |name: &str, endpoint: &str| BackendConfig {
        name: name.into(),
        endpoint: endpoint.into(),
        model: Some(format!("{name}-model")),
        ..Default::default()
    };
    let base = newt_core::Config {
        backends: vec![
            declared("dgx", "http://router:8080"),
            BackendConfig {
                name: "local".into(),
                model_path: Some("/models/x.gguf".into()),
                kind: Some(BackendKind::Embedded),
                model: Some("local-model".into()),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let cfg = ResolvedConfig::assemble_for_test(base, &[], None).unwrap();
    let choice = crate::BackendChoice {
        declared: true,
        ..crate::BackendChoice::synthesized(
            "dgx",
            "http://router:8080".into(),
            BackendKind::Openai,
            Some("adopted".into()),
        )
    };
    let mut roles = Roles::bundled();
    roles.reviewer.backend = Some("local".into());
    let err = seat_routes(&roles, &cfg, &choice).unwrap_err();
    assert!(err.contains("local"), "{err}");
    assert!(seat_route(&SeatModel::new(Some("local"), None), &cfg, &choice).is_err());
}

/// Every gate on handing a plan to members asks the session route too: the
/// planner's card, its plan guidance and approval. Launch must use the
/// approval snapshot rather than resolving the session route a fourth time.
///
/// Read through `slash_registry::production`: chat.rs keeps test items
/// between its production ones, so a cut at the first one drops most of it.
#[test]
fn every_gate_on_members_asks_for_the_session_route() {
    let chat = crate::slash_registry::session_source();
    assert!(
        !chat.contains("Roles::seated("),
        "a gate on the seats alone"
    );
    assert_eq!(chat.matches("shepherd_run::seated_on(").count(), 3);
    assert!(chat.contains("let (roles, problems, routes) = *start.seated;"));
}

/// #3409 slice 1b: a step that names a role the session cannot use stops the
/// run before any member starts, and the planner is told which step and why.
/// It never quietly runs as the default coder. A finished step before it
/// does not shift which step the role belongs to.
#[tokio::test(start_paused = true)]
async fn a_role_that_cannot_be_used_starts_no_member() {
    let roster = roster();
    let mut done = Step::new("Read the code", StepStatus::Done);
    done.result = Some("landed".to_string());
    let mut audit = Step::new("Audit the docs", StepStatus::Active);
    audit.role = Some("ghost".to_string());
    let ledger = SessionStepLedger::default();
    ledger.restore(&PlanSnapshot {
        steps: vec![done, audit],
        ..PlanSnapshot::default()
    });
    let cancel = AtomicBool::new(false);
    let host = new_host(None);
    let dir = std::env::temp_dir().join(format!("newt-no-roles-{}", std::process::id()));
    for role_dir in [None, Some(dir)] {
        let mut deps = on_host(&host, true, &roster, &ledger, &cancel);
        deps.role_dir = role_dir;
        let mut said = Vec::new();
        let ended = drive(deps, &Caveats::top(), &mut |line| said.push(line)).await;
        assert!(host.opened.lock().unwrap().is_empty(), "no member started");
        let consult = ended.consult.expect("the planner is told");
        assert!(
            consult.contains("A step names a role that cannot be used"),
            "{consult}"
        );
        assert!(
            ended.notice.starts_with("shepherd: no member started"),
            "{}",
            ended.notice
        );
        assert_eq!(ended.then, None);
    }
    let dir = std::env::temp_dir().join(format!("newt-no-roles-{}", std::process::id()));
    let mut deps = on_host(&host, true, &roster, &ledger, &cancel);
    deps.role_dir = Some(dir);
    let ended = drive(deps, &Caveats::top(), &mut |_| {}).await;
    assert!(ended
        .consult
        .unwrap()
        .contains("Audit the docs: role `ghost`"));
}

#[test]
fn approval_validation_reports_both_seats_and_agrees_with_the_aggregate_route() {
    use newt_core::config::{BackendConfig, SeatModel};
    use newt_core::{BackendKind, Config, ResolvedConfig};

    let _guard = newt_core::test_guard::GlobalSettingsGuard::acquire();
    for seat in ShepherdSeat::ALL {
        newt_core::process_env::remove_var(seat.env());
    }
    let config = |coder, reviewer| {
        ResolvedConfig::unrequested(Config {
            backends: vec![BackendConfig {
                name: "lab".into(),
                endpoint: "http://lab:8080".into(),
                model: Some("default-model".into()),
                ..BackendConfig::default()
            }],
            tui: Some(newt_core::TuiConfig {
                shepherd_coder: Some(coder),
                shepherd_reviewer: Some(reviewer),
                ..Default::default()
            }),
            ..Config::default()
        })
    };
    let cfg = config(
        SeatModel::new(None, Some("pinned")),
        SeatModel::new(Some("gone"), None),
    );
    let mut choice = crate::BackendChoice::synthesized(
        "lab",
        "http://lab:8080".into(),
        BackendKind::Openai,
        None,
    );
    choice.declared = true;
    let invalid = validate_seats(&cfg, &choice);
    // #4057: a model with no backend follows the session, which here has no
    // model of its own, and the operator is told which one is not used.
    assert!(invalid.seats[0]
        .as_ref()
        .unwrap_err()
        .contains("session has no model"));
    let said = unused_seat_models(&cfg, &choice);
    assert_eq!(said.len(), 1);
    assert!(
        said[0].contains("coder") && said[0].contains("pinned"),
        "{said:?}"
    );
    assert!(invalid.seats[1]
        .as_ref()
        .unwrap_err()
        .contains("is not configured"));
    assert!(invalid.flock.unwrap_err().contains("shepherd reviewer"));

    // Live: both seats named only a model, and the flock could not start.
    let models_only = config(
        SeatModel::new(None, Some("live-model")),
        SeatModel::new(None, Some("pinned")),
    );
    let mut live = choice.clone();
    live.active_model = Some("live-model".into());
    let (_, _, routes) = validate_seats(&models_only, &live).flock.unwrap();
    for route in [&routes.coder, &routes.reviewer] {
        assert_eq!(route.name.as_deref(), Some("lab"));
        assert_eq!(route.model.as_deref(), Some("live-model"));
    }
    let said = unused_seat_models(&models_only, &live);
    assert_eq!(said.len(), 1, "the coder asked for the session's model");
    assert!(said[0].contains("reviewer"), "{said:?}");

    for seat in ShepherdSeat::ALL {
        newt_core::process_env::set_var(seat.env(), "session");
    }
    let shared_failure = validate_seats(&cfg, &choice);
    assert!(shared_failure.seats.iter().all(Result::is_err));
    assert!(shared_failure
        .flock
        .unwrap_err()
        .contains("session has no model"));

    choice.active_model = Some("live-model".into());
    let ready = validate_seats(&cfg, &choice);
    let (_, _, routes) = ready.flock.unwrap();
    let [coder, reviewer] = ready.seats;
    assert_eq!(
        seat_route(&coder.unwrap(), &cfg, &choice).unwrap(),
        routes.coder
    );
    assert_eq!(
        seat_route(&reviewer.unwrap(), &cfg, &choice).unwrap(),
        routes.reviewer
    );
    assert_eq!(routes.coder.model.as_deref(), Some("live-model"));
    assert_eq!(routes.destinations[0], routes.destinations[1]);
    assert!(routes.destinations[0].is_some());
}

/// #2955. Changing the check invalidates the approval before any member runs.
#[tokio::test(start_paused = true)]
async fn edited_check_after_approval_requires_another_decision() {
    let roster = roster();
    let ledger = ledger(&[("Trim a.rs", StepStatus::Active)]);
    let cancel = AtomicBool::new(false);
    let deps = deps(false, &roster, &ledger, &cancel);
    let mut changed = ledger.snapshot();
    changed.steps[0].verify = Some("cargo test --all".into());
    ledger.restore(&changed);
    let end = drive(deps, &Caveats::top(), &mut |_| {}).await;
    assert!(end.notice.contains("changed after approval"));
    assert!(end.tip.is_none());
    assert_eq!(changed, ledger.snapshot());
}

fn scoped_plan() -> PlanSnapshot {
    let mut plan = ledger(&[
        ("Earlier", StepStatus::Done),
        ("Update f", StepStatus::Active),
        ("Open a PR", StepStatus::Todo),
        ("Finish f", StepStatus::Todo),
        ("Polish f", StepStatus::Todo),
    ])
    .snapshot();
    plan.target_paths =
        Some(newt_core::agentic::shepherd::MemberWrites::new(["f".into()]).unwrap());
    plan.steps[1].verify = Some("test -f f".into());
    plan.steps[3].verify = Some("   ".into());
    plan
}

fn scoped_checkout(plan: &PlanSnapshot, bound: Arc<Host>) -> Result<ApprovedCheckout, String> {
    let session = Arc::new(Host {
        bound: Some(bound),
        default: Mutex::new(Some("wrong checkout")),
        ..Host::default()
    });
    checkout_for_approval(
        session,
        std::path::Path::new("/ws"),
        plan,
        &newt_core::TurnPromptContext::ephemeral_operator("conv", "edit f", "edit f"),
        &Caveats::top(),
        None,
        &Roles::bundled().coder,
    )
}

/// #3834. Missing or blank checks on a later member step must stop the
/// whole coding plan before the first member or any approval can start.
#[test]
fn scoped_coding_needs_checks_for_every_open_edit() {
    for default in [None, Some("  ")] {
        let plan = scoped_plan();
        let host = Arc::new(Host {
            default: Mutex::new(default),
            ..Host::default()
        });
        let Err(error) = scoped_checkout(&plan, host.clone()) else {
            panic!("missing check");
        };
        assert!(error.contains("verify") && error.contains('4'), "{error}");
        assert!(host.opened.lock().unwrap().is_empty());
    }
}

/// #3834. A repository default used to be resolved at launch. The same
/// command must be used for every missing check even if it later changes.
#[tokio::test(start_paused = true)]
async fn scoped_coding_uses_the_bound_default_once_and_keeps_explicit_checks() {
    let plan = scoped_plan();
    let ledger = SessionStepLedger::default();
    ledger.restore(&plan);
    let host = Arc::new(Host {
        default: Mutex::new(Some("just test f")),
        ..Host::default()
    });
    let approved = scoped_checkout(&plan, host.clone()).unwrap();
    assert!(host.default.lock().unwrap().is_none());
    *host.default.lock().unwrap() = Some("different check");
    let roster = roster();
    let cancel = AtomicBool::new(false);
    let mut settings = deps(false, &roster, &ledger, &cancel);
    settings.host = approved.host;
    settings.approved_plan = approved.plan;
    settings.scoped = approved.scoped;
    settings.checks_approved = true;
    let end = drive(settings, &Caveats::top(), &mut |_| {}).await;
    assert!(end.notice.contains("3 step(s) landed"), "{}", end.notice);
    assert_eq!(
        *host.checks.lock().unwrap(),
        ["test -f f", "just test f", "just test f"]
    );
    assert_eq!(*host.default.lock().unwrap(), Some("different check"));
}

/// #3834. Resolving a default must not hide a change to the submitted plan,
/// even when the new text is identical to the default the operator saw.
#[tokio::test(start_paused = true)]
async fn scoped_coding_still_invalidates_a_changed_ledger() {
    let mut plan = scoped_plan();
    let host = Arc::new(Host {
        default: Mutex::new(Some("just check")),
        ..Host::default()
    });
    let approved = scoped_checkout(&plan, host.clone()).unwrap();
    let ledger = SessionStepLedger::default();
    plan.steps[4].verify = Some("just check".into());
    ledger.restore(&plan);
    let roster = roster();
    let cancel = AtomicBool::new(false);
    let mut settings = deps(false, &roster, &ledger, &cancel);
    settings.host = approved.host;
    settings.approved_plan = approved.plan;
    settings.scoped = approved.scoped;
    settings.checks_approved = true;
    let end = drive(settings, &Caveats::top(), &mut |_| {}).await;
    assert!(end.notice.contains("changed after approval"));
    assert!(host.opened.lock().unwrap().is_empty());
}

/// #3834. A report can be read-only, and a repository default cannot
/// replace the specific check required by either half of a TDD pair.
#[test]
fn scoped_coding_leaves_findings_and_tdd_checks_alone() {
    let mut plan = scoped_plan();
    plan.steps[1] = Step::new("Inspect f", StepStatus::Active);
    plan.steps[3].role = Some("tdd-red".into());
    plan.steps[4].role = Some("tdd-green".into());
    let host = Arc::new(Host {
        default: Mutex::new(Some("just check")),
        ..Host::default()
    });
    let approved = scoped_checkout(&plan, host).unwrap();
    let members = approved.scoped.unwrap();
    assert_eq!(members.len(), 3);
    assert!(members.iter().all(|step| step.verify.is_none()));
}

/// #3834. A completed trial used to disappear from the chat. Retain the exact
/// reviewed diff, keep missing member inputs explicit and never dispatch again.
#[tokio::test(start_paused = true)]
async fn recorded_results_reopen_without_replaying_the_trial() {
    let roster = roster();
    let ledger = ledger(&[
        ("Edit a.rs", StepStatus::Active),
        ("Edit b.rs", StepStatus::Todo),
    ]);
    let cancel = AtomicBool::new(false);
    let history = newt_core::agentic::context_history::ContextHistory::default();
    let mut settings = deps(false, &roster, &ledger, &cancel);
    settings.recording = Some(history.clone());
    let end = drive(settings, &Caveats::top(), &mut |_| {}).await;
    assert!(end.consult.is_none());
    let before = ledger.snapshot();
    let first = history.result(Some(1)).unwrap().text;
    assert!(first.contains("diff --git a/f b/f\n+x"), "{first}");
    assert!(first.contains("Reviewer · complete"), "{first}");
    assert!(first.contains("coder input missing"), "{first}");
    assert!(first.contains("reviewer input missing"), "{first}");
    assert!(first.contains("No check recorded"), "{first}");
    assert_ne!(history.result(None).unwrap().text, first);
    assert_eq!(history.result(Some(1)).unwrap().text, first);
    assert!(history.result(Some(3)).is_err());
    assert_eq!(before, ledger.snapshot());
}

/// #3834. A file assignment with all steps done used to seed a fresh acting
/// turn in the main checkout. Both runs still owe the operator a receipt.
#[tokio::test(start_paused = true)]
async fn scoped_success_ends_at_the_receipt_and_unrestricted_success_keeps_its_turn() {
    for (scoped, last) in [
        (true, None),
        (false, None),
        (true, Some("Open a PR")),
        // #4067: the run used to be refused over this step's missing check.
        (true, Some("Report the result to the operator")),
    ] {
        let remaining = last.is_some();
        let roster = roster();
        let mut steps = vec![("Update f", StepStatus::Active)];
        if let Some(last) = last {
            steps.push((last, StepStatus::Todo));
        }
        let ledger = ledger(&steps);
        let mut approved = ledger.snapshot();
        approved.steps[0].verify = Some("test -f f".into());
        if scoped {
            approved.target_paths =
                Some(newt_core::agentic::shepherd::MemberWrites::new(["f".into()]).unwrap());
        }
        ledger.restore(&approved);
        let cancel = AtomicBool::new(false);
        let mut settings = deps(false, &roster, &ledger, &cancel);
        settings.checks_approved = true;
        let end = drive(settings, &Caveats::top(), &mut |_| {}).await;
        assert!(end.notice.contains("1 step(s) landed"), "{}", end.notice);
        assert_eq!(ledger.snapshot().steps[0].status, StepStatus::Done);
        assert!(end.consult.is_none());
        assert_eq!(
            end.then.is_none(),
            scoped && !remaining,
            "a finished scoped task owes no acting turn"
        );
        if let (Some(last), Some(then)) = (last, &end.then) {
            assert!(then.contains(last), "{then}");
        }
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 23:21 EST | Date: 2026-12-27
