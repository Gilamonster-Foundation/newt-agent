//! #3834. Drive the installed product surface from the operator's PTY.
//! The ordinary test is part of the Linux workspace suite. The ignored
//! comparison repeats the *same* steps with an explicitly named local model.
mod phase;
mod provider;
mod repo;
use super::{common, paste, seed_baseline, terminal_command, wait_for_exit, Surface, BUDGET};
use phase::Phase;
use provider::Provider;
use repo::Repo;
use std::time::{Duration, Instant};
use tests_pty::Pty;

const APPROVAL: &str = "Approve this plan and hand its steps to members?";
const CHECK: &str = "sh tests/check.sh";
const TASK: &str = concat!(
    "Fix the failing Rust parser test. Trim whitespace in src/parser.rs without editing tests. ",
    "Call update_plan once. Put target_paths [\"src/parser.rs\"] beside plan at the top level. ",
    "Give the single step the verify command ",
    "\"sh tests/check.sh\". Then call exit_plan_mode to request approval. ",
    "If the check stops, explain the result without submitting another plan.",
);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Case {
    Deny,
    Cancel,
    Fail,
    Approve,
}

// Keep nondeterministic wording, durations, request IDs and Git commits out
// of the comparison. The two runs must agree on the observable decisions.
#[derive(Debug, PartialEq, Eq)]
struct Facts {
    case: Case,
    workers: Vec<String>,
    edited: Vec<String>,
    checks: Vec<(String, Option<i32>)>,
    verdict: Option<String>,
    landed: bool,
}

fn submit(pty: &Pty, text: &str) {
    paste(pty, text);
    pty.type_in("\r");
}

fn missing(pty: &Pty, marker: &str) -> ! {
    let screen = pty.screen();
    let grid = tests_pty::screen_grid(&screen);
    panic!("missing {marker:?}: {}", grid.join("\n"))
}

fn expect(pty: &Pty, marker: &str, budget: Duration) {
    if !pty.wait_for_screen(marker, budget) {
        missing(pty, marker);
    }
}

fn after(pty: &Pty, first: &str, next: &str) {
    if !pty.wait_for_screen_after(first, next, BUDGET) {
        missing(pty, next);
    }
}

fn inspect_approval(pty: &Pty, budget: Duration) {
    submit(pty, "/mode plan");
    expect(pty, "operating mode set to plan", BUDGET);
    submit(pty, "/context record on");
    expect(pty, "Context recording is on", BUDGET);
    pty.screen();
    submit(pty, TASK);
    // Proposed steps belong inside the decision. The progress panel
    // appears only after the operator approves this plan.
    expect(pty, APPROVAL, budget);
    expect(pty, "Plan · 1 step", BUDGET);
    expect(pty, "F2", BUDGET);
    expect(pty, r#"Edit only ["src/parser.rs"]"#, BUDGET);
    expect(pty, r#"Step 1 · "sh tests/check.sh""#, BUDGET);
    let screen = pty.screen();
    assert!(!screen.contains("Plan 0/1 done"), "unapproved progress");
    assert!(
        !screen.contains("Step 2 ·"),
        "do not approve additional work"
    );
    pty.type_in("\x1bOS"); // F4
    expect(pty, "no decision submitted", BUDGET);
    pty.type_in("\x1b");
    after(pty, "no decision submitted", APPROVAL);
    // The renderer reuses the existing F6 prefix on both transitions.
    pty.screen();
    pty.type_in("\x1b[17~"); // F6
    expect(pty, "expand", BUDGET);
    pty.type_in("\r"); // opens the request without answering it
    after(pty, "expand", "fold");
}

const LANDED: &str = "shepherd: 1 step(s) landed";
const STOPPED: &str = "shepherd: stopped";
const COMPLETED: &str = "Completed plan (1/1)";
const PINNED: &str = "Plan 1/1 done";

// #3834. This fixture uses NO_COLOR. The cockpit's render_insert starts
// a batch by clearing down, then separates rows with CRLF. At the top it
// returns home after clearing down. Only reveal_region repaints an old
// result at column one after clearing just that line.
fn committed(transcript: &str, marker: &str) -> usize {
    // NO_COLOR preserves Unicode. Plans use a disclosure or an inline
    // checklist, while the shepherd's own reports use the Newt prefix.
    let notice = match marker {
        COMPLETED if cfg!(feature = "live-spill") => format!("▶ {marker}"),
        COMPLETED => marker.to_owned(),
        _ => newt_core::agentic::newt_line(marker, false, false),
    };
    let mut count = 0;
    let mut inserted = None;
    for (at, _) in transcript.match_indices(notice.as_str()) {
        let prefix = &transcript[..at];
        let (row, _) = transcript[at..]
            .split_once("\x1b[0m")
            .expect("incomplete result row");
        if prefix.ends_with(";1H\x1b[2K") {
            assert!(inserted == Some(row), "repaint without matching {marker}");
            continue;
        }
        assert!(
            prefix.ends_with("\x1b[J")
                || prefix.ends_with("\x1b[J\x1b[1;1H")
                || prefix.ends_with("\r\n"),
            "unknown terminal framing for {marker}"
        );
        inserted = Some(row);
        count += 1;
    }
    count
}

fn check_results(transcript: &str, case: Case) {
    assert!(
        !transcript.contains(PINNED),
        "completed panel stayed pinned"
    );
    assert_eq!(transcript.contains(COMPLETED), case == Case::Approve);
    assert_eq!(
        committed(transcript, COMPLETED),
        usize::from(case == Case::Approve)
    );
    assert_eq!(
        committed(transcript, LANDED),
        usize::from(case == Case::Approve)
    );
    assert_eq!(
        committed(transcript, STOPPED),
        usize::from(matches!(case, Case::Cancel | Case::Fail))
    );
}

/// #3834. A new approval redraws the existing result. A separate insert
/// or a second row in one batch is still a second result, even if equal.
#[test]
fn committed_results_distinguish_repaints_from_duplicate_inserts() {
    for marker in [STOPPED, LANDED] {
        let row = format!(">  {marker}\x1b[0m");
        let first = format!("\x1b[49;1H\x1b[J{row}");
        let repaint = format!("\x1b[13;1H\x1b[2K{row}");
        assert_eq!(committed(&format!("{first}{repaint}{repaint}"), marker), 1);
        assert_eq!(committed(&format!("{first}{repaint}{first}"), marker), 2);
        assert_eq!(committed(&format!("{first}\r\n{row}"), marker), 2);
        let home = format!("\x1b[1;1H\x1b[2K\x1b[2;1H\x1b[J\x1b[1;1H{row}");
        assert_eq!(committed(&home, marker), 1);
    }
}

/// #3834. Clearing the line alone does not prove that this is a redraw.
#[test]
#[should_panic(expected = "repaint without matching")]
fn different_stop_text_cannot_pass_as_a_repaint() {
    let text = format!("\x1b[J>  {STOPPED} at A\x1b[0m\x1b[1;1H\x1b[2K>  {STOPPED} at B\x1b[0m");
    committed(&text, STOPPED);
}

async fn draft_during_check(
    pty: &Pty,
    pid: u32,
    repo: &Repo,
    peer: &provider::Peer,
    budget: Duration,
    case: Case,
    scripted: bool,
) {
    let start = Instant::now();
    let gate = loop {
        if let Some(gate) = repo.pending() {
            break gate;
        }
        if start.elapsed() > budget || repo.trials().exists() {
            missing(pty, "the approved check started in a separate worktree");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    // #3834. Any premature completion remains a failure even if a later
    // redraw restores the unchecked plan before we release the check.
    let pending_frame = || {
        let frame = pty.screen();
        assert!(
            !frame.contains(COMPLETED) && !frame.contains(PINNED),
            "plan advanced before check"
        );
    };
    paste(pty, "next_draft");
    expect(pty, "next_draft", BUDGET);
    pty.type_in(&"\x1b[D".repeat(5));
    pty.resize(12, 39);
    tests_pty::signal_winch(pid);
    paste(pty, "my_");
    expect(pty, "my_draft", BUDGET);
    pending_frame();
    pty.resize(55, 190);
    tests_pty::signal_winch(pid);
    // F7, expand the plan. Blank cells are often CUP moves in this view.
    // Assert the actual row, not individual words in a stream of bytes.
    pty.type_in("\x1b[18~\x1b[C");
    let marker = "Pending check · sh tests/check.sh";
    if !pty.wait_for_grid(BUDGET, |rows| rows.iter().any(|row| row.contains(marker))) {
        missing(pty, marker);
    }
    pending_frame();
    pty.type_in("\x1b"); // leave the read-only view
    expect(pty, "Plan 0/1 done", BUDGET);
    pending_frame();
    assert!(!repo.trials().exists(), "trial ended before inspection");
    // The check is held. The coder has exited and no further request
    // can begin before this test releases the check or interrupts it.
    peer.enter(if case == Case::Approve {
        Phase::Review
    } else {
        Phase::Report
    });
    if case == Case::Cancel {
        pty.type_in("\x03");
    } else {
        std::fs::write(gate, "go").unwrap();
    }
    if case == Case::Approve {
        expect(pty, "1 step(s) landed", budget);
        expect(pty, COMPLETED, BUDGET);
    } else {
        expect(pty, "shepherd: stopped", budget);
    }
    // #3834. Exercise the case where the next decision has already
    // taken input by the time the test driver sees the stop.
    if case == Case::Cancel && scripted {
        expect(pty, APPROVAL, budget);
    }
    // A fast planner may already have opened the next decision over
    // this draft. Do not send editor keys while the dialog owns input.
    // Metrics are printed only after the plan decision. A provider can
    // omit token counts, and the report itself may be folded.
    if case != Case::Approve
        && !pty.wait_for_output(budget, |text| {
            text.contains(APPROVAL)
                || text.contains("tokens unavailable")
                || (text.contains(" in / ") && text.contains(" out"))
        })
    {
        missing(pty, "planner metrics or a new approval request");
    }
    let mut transcript = pty.screen();
    // #3834. A planner can propose the stopped step again. The first
    // approval has expired. Refuse the new request and require the trial
    // log to contain exactly one dispatch.
    let proposed_again = transcript.contains(APPROVAL);
    if case == Case::Cancel && scripted {
        assert!(proposed_again, "missing scripted repeat proposal");
    }
    if proposed_again {
        assert!(matches!(case, Case::Cancel | Case::Fail));
        assert!(transcript.contains("Pending request"));
        assert!(transcript.contains("Members may edit only"));
        pty.type_in("n\r");
        expect(pty, "plan not approved", BUDGET);
        transcript.push_str(&pty.screen());
        eprintln!("{case:?} · declined another proposal after the stop");
    }
    // New input in the middle after the check proves both the draft and its
    // cursor survived. A stale frame cannot contain this marker.
    paste(pty, "second_");
    expect(pty, "second_draft", BUDGET);
    // Force a complete repaint even if the renderer reused the prefix.
    pty.resize(54, 189);
    tests_pty::signal_winch(pid);
    expect(pty, "next_my_second_draft", BUDGET);
    transcript.push_str(&pty.screen());
    // Take the completed frames first. A footer that appeared before the
    // new decision cannot prove that Ctrl+A, Ctrl+K cleared this draft.
    pty.type_in("\x01\x0b");
    expect(pty, "^D exit", budget);
    transcript.push_str(&pty.screen());
    check_results(&transcript, case);
}

fn reopen(pty: &Pty, case: Case, inputs: provider::Inputs) {
    pty.screen();
    submit(pty, "/context result");
    // This pager repaints only cells that changed. A character shared
    // by the diff and an ID can split the latter across multiple paints.
    // #3834. The operator can reopen a stopped attempt, too. Check
    // the changed line as well as the file name in the diff header.
    let mut result = vec![
        "Member result 1 of 1",
        "diff --git a/src/parser.rs b/src/parser.rs",
        "-pub fn parse(s: &str) -> &str { s }",
        "coder input · /context browse 2",
    ];
    let mut requests = vec![("\r", inputs.coder.expect("coder request"))];
    match case {
        Case::Approve => {
            result.extend([
                "Check · sh tests/check.sh · exit 0",
                "Reviewer · complete",
                "Landed · ",
                "reviewer input · /context browse 3",
            ]);
            requests.push(("\t\r", inputs.reviewer.expect("reviewer request")));
        }
        Case::Fail => result.extend(["Check · sh tests/check.sh · exit 101", "Harness · continue"]),
        Case::Cancel => result.extend([
            "Check · sh tests/check.sh · exit missing",
            "Harness · blocked",
        ]),
        Case::Deny => unreachable!("a denied plan has no trial"),
    }
    let wait_for_result = || {
        if !pty.wait_for_grid(BUDGET, |rows| {
            result
                .iter()
                .all(|part| rows.iter().any(|row| row.contains(part)))
        }) {
            missing(pty, "the complete member result");
        }
    };
    wait_for_result();
    for (keys, id) in requests {
        pty.type_in(keys);
        let marker = format!("request CID {id}");
        if !pty.wait_for_grid(BUDGET, |rows| rows.iter().any(|row| row.contains(&marker))) {
            missing(pty, &marker);
        }
        eprintln!("Reopened request CID {id}");
        pty.type_in("\x7f");
        wait_for_result();
    }
    pty.screen();
    pty.type_in("q");
    expect(pty, "^D exit", BUDGET);
}

async fn exercise(provider: &Provider, case: Case) -> Facts {
    let peer = provider.peer(case).await;
    let repo = Repo::new(&peer.uri(), &provider.model, case);
    let pty = Pty::open_with_cursor_reply(1, 1);
    let baseline = seed_baseline(&pty, false);
    pty.resize(55, 190);
    let mut cmd = terminal_command(Surface::Cockpit, repo.home(), &repo.config, &pty);
    cmd.args(["--ephemeral", "--prompt-for-permissions"])
        .current_dir(&repo.root)
        .env("RUSTUP_HOME", &repo.toolchain)
        .env("PATH", &repo.path)
        .env("NEWT_BUILD_SCRATCH_DIR", repo.home().join("build"))
        .env("NEWT_SHEPHERD_TRIALS", repo.trials())
        .env("NEWT_FLOCK_NORMALIZE", "none")
        .env("NO_COLOR", "1");
    let child = cmd.spawn().unwrap();
    drop(cmd);
    let budget = provider.budget();
    expect(&pty, "^D exit", BUDGET);
    inspect_approval(&pty, budget);
    let before = provider::inputs(&peer, &provider.model).await;
    assert!(before.coder.is_none() && before.reviewer.is_none());
    assert!(!repo.trials().exists());
    if case == Case::Deny {
        pty.type_in("n\r");
        expect(&pty, "plan not approved", BUDGET);
        check_results(&pty.screen(), case);
        submit(&pty, "/context result");
        expect(&pty, "No recorded member result.", BUDGET);
    } else {
        peer.enter(Phase::Coder);
        pty.type_in("y\r");
        expect(
            &pty,
            "plan approved — handing its steps to members.",
            BUDGET,
        );
        draft_during_check(
            &pty,
            child.id().unwrap(),
            &repo,
            &peer,
            budget,
            case,
            provider.model == "scripted-parser",
        )
        .await;
        reopen(&pty, case, provider::inputs(&peer, &provider.model).await);
    }
    // A footer can repaint before the turn loop has returned to input.
    // Require a fresh, local reply after each case, including cancellation.
    // This also checks that clearing the draft really left the editor empty.
    pty.screen();
    submit(&pty, "/context result 99");
    expect(&pty, "No recorded member result 99.", BUDGET);
    pty.screen();
    submit(&pty, "/exit");
    let status = wait_for_exit(child, true).await;
    let restored = pty.termios_snapshot();
    let screen = pty.screen_to_eof();
    assert!(
        status.is_some_and(|s| s.success()),
        "{case:?} failed to exit normally ({status:?}): {:?}",
        tests_pty::screen_grid(&screen)
    );
    assert_eq!(restored, baseline, "{case:?} left the terminal in raw mode");
    let inputs = provider::inputs(&peer, &provider.model).await;
    assert_eq!(inputs.coder.is_some(), case != Case::Deny);
    assert_eq!(inputs.reviewer.is_some(), case == Case::Approve);
    let trial = repo.receipt(case, inputs.writes);
    Facts {
        case,
        workers: trial
            .iter()
            .flat_map(|t| t.members.iter().map(|m| m.role.clone()))
            .collect(),
        edited: trial.iter().flat_map(|t| t.files.clone()).collect(),
        checks: trial
            .iter()
            .flat_map(|t| t.checks.iter().map(|c| (c.command.clone(), c.exit)))
            .collect(),
        verdict: trial.as_ref().map(|t| t.verdict.kind.as_str().to_string()),
        landed: trial.is_some_and(|t| t.landed.is_some()),
    }
}

async fn rehearsal(provider: &Provider) -> Vec<Facts> {
    let mut cases = Vec::new();
    for case in [Case::Deny, Case::Cancel, Case::Approve] {
        let facts = exercise(provider, case).await;
        eprintln!("{} · {facts:?}", provider.model);
        cases.push(facts);
    }
    cases
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[serial_test::serial(terminal_exit_pty)]
async fn scripted_parser_rehearsal() {
    rehearsal(&Provider::scripted()).await;
}

/// #3834. The planner omits verify. The operator must see the configured
/// check in the dialog, then its failing status in the unlanded trial.
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[serial_test::serial(terminal_exit_pty)]
async fn failing_parser_check_never_lands() {
    exercise(&Provider::scripted(), Case::Fail).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[serial_test::serial(terminal_exit_pty)]
#[ignore = "release rehearsal requires a named, installed local model"]
async fn local_model_matches_scripted_parser() {
    let named = Provider::named();
    let scripted = rehearsal(&Provider::scripted()).await;
    let actual = rehearsal(&named).await;
    assert_eq!(scripted, actual);
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 14:08 EST | Date: 2026-12-28
