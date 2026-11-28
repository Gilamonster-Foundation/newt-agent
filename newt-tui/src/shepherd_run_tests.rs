use super::*;
use async_trait::async_trait;
use newt_core::agentic::roster::Member;
use newt_core::agentic::shepherd::{CheckRun, MemberEnd, Seat};
use newt_core::agentic::{SessionStepLedger, Step, StepStatus};
use newt_core::PlanSnapshot;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

fn roster() -> Arc<Roster> {
    let ticks = Arc::new(AtomicU64::new(0));
    Roster::new(Arc::new(move || {
        Duration::from_secs(ticks.fetch_add(1, Ordering::Relaxed))
    }))
}

/// A host whose coder writes one line and whose reviewer accepts it. With
/// `hang`, the coder instead waits for a stop, which is how a test holds a
/// member running without a clock.
struct Host {
    hang: bool,
    diffs: Mutex<Vec<String>>,
}

#[async_trait]
impl MemberHost for Host {
    fn root(&self) -> String {
        "/ws".to_string()
    }
    fn open(&self, _base_ref: &str) -> Result<String, String> {
        let mut diffs = self.diffs.lock().unwrap();
        diffs.push(String::new());
        Ok((diffs.len() - 1).to_string())
    }
    async fn run(&self, seat: Seat<'_>, member: &mut Member) -> MemberEnd {
        if seat.role == "coder" {
            if self.hang {
                member.stopped().await;
            } else {
                let index: usize = seat.workspace.parse().unwrap();
                self.diffs.lock().unwrap()[index] = "diff --git a/f b/f\n+x\n".to_string();
            }
        }
        MemberEnd {
            model: "m".to_string(),
            end: Some(newt_core::TurnEndReason::Completed),
            tokens_in: 1_200,
            tokens_out: 300,
            tool_calls: 3,
            write_calls: 1,
            reply: "VERDICT: complete".to_string(),
            error: None,
        }
    }
    fn default_check(&self) -> Option<String> {
        None
    }
    async fn check(&self, _workspace: &str, _command: &str) -> CheckRun {
        CheckRun {
            exit: Some(0),
            output: String::new(),
        }
    }
    fn diff(&self, workspace: &str) -> String {
        self.diffs.lock().unwrap()[workspace.parse::<usize>().unwrap()].clone()
    }
    fn land(&self, workspace: &str, _: &str, _: &[String]) -> Result<(String, String), String> {
        Ok((format!("shepherd/{workspace}"), format!("c{workspace}")))
    }
    fn consolidate(&self, _: &str, branches: &[String]) -> Result<(String, String), String> {
        Ok(("shepherd/all".to_string(), format!("m{}", branches.len())))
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
        host: Arc::new(Host {
            hang,
            diffs: Mutex::default(),
        }),
        roles: Roles::bundled(),
        roster,
        ledger,
        attempts: Some(1),
        cancel,
        trials: None,
        still_on: Box::new(|| true),
        checks_approved: false,
    }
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
    assert!(
        end.notice.starts_with("shepherd: 2 step(s) landed."),
        "{}",
        end.notice
    );
    // It receives the returns through the ledger it sees at its next turn.
    let block = newt_core::plan_block(&ledger).unwrap();
    assert!(
        block.contains("✓ 2. Extract a.rs\n     result: landed on `shepherd/0` @ c0\n"),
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
