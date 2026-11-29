use super::*;
use async_trait::async_trait;
use newt_core::agentic::roster::Member;
use newt_core::agentic::shepherd::{Change, CheckRun, MemberEnd, Seat};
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
    /// The base each workspace was opened at, in order.
    opened: Mutex<Vec<String>>,
    /// The commits the session's checkout already holds.
    checkout: Vec<&'static str>,
}

#[async_trait]
impl MemberHost for Host {
    fn root(&self) -> String {
        "/ws".to_string()
    }
    fn open(&self, base_ref: &str) -> Result<String, String> {
        self.opened.lock().unwrap().push(base_ref.to_string());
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
    async fn check(&self, _workspace: &str, _command: &str, _run: &Roster) -> CheckRun {
        CheckRun {
            exit: Some(0),
            output: String::new(),
        }
    }
    fn change(&self, workspace: &str) -> Result<Change, String> {
        let diff = self.diffs.lock().unwrap()[workspace.parse::<usize>().unwrap()].clone();
        Ok(Change {
            tree: format!("tree:{diff}"),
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
    fn checkout_holds(&self, commit: &str) -> bool {
        self.checkout.contains(&commit)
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
            opened: Mutex::default(),
            checkout: Vec::new(),
        }),
        roles: Roles::bundled(),
        roster,
        ledger,
        attempts: Some(1),
        cancel,
        trials: None,
        still_on: Box::new(|| true),
        checks_approved: false,
        retain: None,
        base: None,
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
    let host = Arc::new(Host {
        hang: false,
        diffs: Mutex::default(),
        opened: Mutex::default(),
        checkout: Vec::new(),
    });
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
        hang: false,
        diffs: Mutex::default(),
        opened: Mutex::default(),
        checkout: vec!["c0"],
    });
    let mut deps = deps(false, &roster, &ledger, &cancel);
    deps.host = Arc::clone(&host) as Arc<dyn MemberHost>;
    deps.base = Some("c0".to_string());

    let ended = drive(deps, &Caveats::top(), &mut |_| {}).await;

    assert_eq!(*host.opened.lock().unwrap(), ["HEAD"]);
    assert!(!ended.notice.contains("on top of"), "{}", ended.notice);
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
