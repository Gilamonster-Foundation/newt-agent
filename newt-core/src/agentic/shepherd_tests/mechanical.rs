//! A step that names its move is carried out by the harness (#3383).
use super::*;

const MOVED: &str = "diff --git a/src/probe/part.rs b/src/probe/part.rs\n+pub(super) fn a() {}\n";

fn moving(roster: &Arc<Roster>, moves: Result<&'static str, &'static str>) -> FakeHost {
    let mut host = FakeHost::new(roster);
    host.moves = Some(moves);
    host
}

fn plan() -> Plan {
    plan_from_steps(
        None,
        &[StepSpec {
            role: None,
            description: "Split the probe. MOVE src/probe.rs => part: a, B".to_string(),
            verify: Some("cargo check".to_string()),
        }],
    )
}

both!(a_step_that_names_its_move_lands_without_a_coder);
/// #3383: a 273-line move a coder retyped took 44 minutes and was refused.
/// The harness makes the move the step names, and when the step's gates pass
/// what it left, no coder is ever seated.
async fn a_step_that_names_its_move_lands_without_a_coder() {
    let roster = roster();
    let (runner, host) = runner(moving(&roster, Ok(MOVED)), &roster);
    let mut plan = plan();

    let run = run_plan(&mut plan, &Caveats::top(), &runner).await;

    assert!(run.complete, "{run:?}");
    assert_eq!(host.roles_seen(), ["reviewer"]);
    let state = host.state.lock().unwrap();
    assert_eq!(state.calls[0], "move a,B");
    assert_eq!(state.landed, [tree_of(MOVED)]);
    // A one-commit squash can inherit this subject. In #3461 it inherited
    // the clipped MOVE instruction even though the PR title described the move.
    let (subject, body) = state.messages[0]
        .split_once("\n\n")
        .unwrap_or((&state.messages[0], ""));
    assert_eq!(subject, "Extract probe/part.rs");
    assert!(body.contains("Split the probe. MOVE src/probe.rs => part: a, B"));
    let trial = &runner.trials().0[0].node.payload;
    assert_eq!(trial.members[0].role, "harness");
    assert!(trial.checks[0].passed());
}

both!(a_refused_move_stops_the_step_and_seats_no_coder);
/// #3383: a move the program refuses goes back to the planner at once, with
/// the reason. A coder asked to make it by hand would retype the code.
async fn a_refused_move_stops_the_step_and_seats_no_coder() {
    let roster = roster();
    let refusal = "no top-level item named `B`";
    let (runner, host) = runner(moving(&roster, Err(refusal)), &roster);
    let mut plan = plan();

    let run = run_plan(&mut plan, &Caveats::top(), &runner).await;

    assert!(!run.complete);
    let consult = run.failed.expect("the planner is told");
    assert!(
        consult.contains("could not make the step's move"),
        "{consult}"
    );
    assert!(consult.contains(refusal), "{consult}");
    assert!(host.roles_seen().is_empty());
    assert_eq!(
        host.state.lock().unwrap().kept,
        [("wt1@HEAD".to_string(), false)]
    );
}

both!(after_a_move_a_coder_repairs_and_is_told_not_to_move);
/// #3383: when the step's command fails after the move, a coder is seated to
/// repair it, and is told the code is already moved and must not be retyped.
async fn after_a_move_a_coder_repairs_and_is_told_not_to_move() {
    let roster = roster();
    let mut host = moving(&roster, Ok(MOVED));
    host.exits = vec![101, 0];
    let (runner, host) = runner(host, &roster);
    let mut plan = plan();

    let run = run_plan(&mut plan, &Caveats::top(), &runner).await;

    assert!(run.complete, "{run:?}");
    assert_eq!(host.roles_seen(), ["coder", "reviewer"]);
    let state = host.state.lock().unwrap();
    let brief = &state.seats[0].2;
    assert!(brief.contains("already made this step's move"), "{brief}");
    assert!(brief.contains("Do not move, retype or put back"), "{brief}");
    assert!(!brief.contains("git checkout HEAD"), "{brief}");
}

both!(a_step_that_lists_nothing_the_tree_declares_goes_to_a_coder);
/// #3383: a step whose parentheses list nothing the tree declares is not a
/// move the harness can make, and a coder does it as before.
async fn a_step_that_lists_nothing_the_tree_declares_goes_to_a_coder() {
    let roster = roster();
    let (runner, host) = runner(FakeHost::new(&roster), &roster);
    let mut plan = plan_from_steps(
        None,
        &[StepSpec {
            role: None,
            description: "Extract the helpers (alpha, beta) into new module helpers".into(),
            verify: Some("cargo check".to_string()),
        }],
    );

    let run = run_plan(&mut plan, &Caveats::top(), &runner).await;

    assert!(run.complete, "{run:?}");
    assert_eq!(host.roles_seen(), ["coder", "reviewer"]);
    let state = host.state.lock().unwrap();
    assert_eq!(state.calls[0], "move alpha,beta");
    assert!(!state.seats[0].2.contains("already made"));
}

both!(the_reviewer_is_told_its_job_and_that_a_program_made_the_move);
/// Live: reviewers stopped good steps by asking for a shell, by deciding the
/// edit was theirs, and by inventing a defect in a mechanically moved file.
/// Every reviewer brief says what the job is; one for a harness move also
/// says the code was copied byte for byte.
async fn the_reviewer_is_told_its_job_and_that_a_program_made_the_move() {
    let roster = roster();
    let (runner, host) = runner(moving(&roster, Ok(MOVED)), &roster);
    let mut plan = plan();
    let run = run_plan(&mut plan, &Caveats::top(), &runner).await;
    assert!(run.complete, "{run:?}");
    let brief = reviewer_brief_seen(&host);
    assert!(
        brief.contains("You are the reviewer. A coder made this change"),
        "{brief}"
    );
    assert!(
        brief.contains("Having no edit or shell tool is never a reason"),
        "{brief}"
    );
    assert!(brief.contains("copied byte for byte"), "{brief}");

    // A coder's change gets the job, not the claim about a program.
    let (runner, host) = runner_for_coder(&roster);
    let mut plan = plan_from_steps(None, &steps(1, Some("cargo check")));
    run_plan(&mut plan, &Caveats::top(), &runner).await;
    let brief = reviewer_brief_seen(&host);
    assert!(brief.contains("You are the reviewer."), "{brief}");
    assert!(!brief.contains("copied byte for byte"), "{brief}");
}

fn runner_for_coder(roster: &Arc<Roster>) -> (ShepherdRunner, Arc<FakeHost>) {
    runner(FakeHost::new(roster), roster)
}

fn reviewer_brief_seen(host: &FakeHost) -> String {
    let state = host.state.lock().unwrap();
    let (_, _, brief) = state
        .seats
        .iter()
        .find(|(role, ..)| role == "reviewer")
        .unwrap();
    brief.clone()
}
