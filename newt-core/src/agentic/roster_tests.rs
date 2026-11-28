use super::*;
use proptest::prelude::*;
use std::sync::atomic::{AtomicU64, Ordering};

fn roster() -> (Arc<Roster>, Arc<AtomicU64>) {
    let now = Arc::new(AtomicU64::new(0));
    let clock = Arc::clone(&now);
    (
        Roster::new(Arc::new(move || {
            Duration::from_secs(clock.load(Ordering::Relaxed))
        })),
        now,
    )
}

#[test]
fn a_row_reports_what_the_harness_wrote_and_freezes_when_it_ends() {
    let (roster, now) = roster();
    let member = roster.start("coder", Some("small-model"), "Extract cap_exit.rs");
    member.note("read_file src/agentic/mod.rs");
    member.set_tokens(116_200);
    now.store(200, Ordering::Relaxed);

    let row = &roster.rows()[0];
    assert_eq!(row.role, "coder");
    assert_eq!(row.model.as_deref(), Some("small-model"));
    assert_eq!(row.activity, "read_file src/agentic/mod.rs");
    assert_eq!(row.state, MemberState::Running);
    assert_eq!(row.tokens, 116_200);
    assert_eq!(row.elapsed(roster.now()), Duration::from_secs(200));

    member.finish(MemberState::Done, "completed");
    now.store(900, Ordering::Relaxed);
    let row = &roster.rows()[0];
    assert_eq!(row.state, MemberState::Done);
    assert_eq!(row.outcome, "completed");
    assert_eq!(row.elapsed(roster.now()), Duration::from_secs(200));
    assert_eq!(roster.log(row.id), ["read_file src/agentic/mod.rs"]);
}

#[test]
fn a_dropped_handle_can_never_leave_a_live_row() {
    let (roster, _) = roster();
    drop(roster.start("coder", None, "step"));
    let row = &roster.rows()[0];
    assert_eq!(row.state, MemberState::Failed);
    assert_eq!(row.outcome, "ended without a result");
}

#[test]
fn finishing_with_a_live_state_is_recorded_as_a_failure() {
    let (roster, _) = roster();
    roster
        .start("coder", None, "step")
        .finish(MemberState::Running, "bug");
    assert_eq!(roster.rows()[0].state, MemberState::Failed);
}

#[test]
fn a_model_influenced_line_cannot_break_a_row() {
    let (roster, _) = roster();
    let member = roster.start("coder", None, "\n\n  first line\nsecond line");
    assert_eq!(roster.rows()[0].activity, "first line");
    member.note("run_command \u{1b}[31mred\u{7}\r\nnext");
    assert_eq!(roster.rows()[0].activity, "run_command [31mred");
}

#[test]
fn the_log_keeps_only_its_newest_lines() {
    let (roster, _) = roster();
    let member = roster.start("coder", None, "step");
    for n in 0..LOG_LINES + 5 {
        member.note(&format!("line {n}"));
    }
    let log = roster.log(member.id());
    assert_eq!(log.len(), LOG_LINES);
    assert_eq!(log[0], "line 5");
}

#[test]
fn waiting_is_a_live_state_a_stop_still_reaches() {
    let (roster, _) = roster();
    let member = roster.start("coder", None, "step");
    member.set_waiting(true);
    assert_eq!(roster.rows()[0].state, MemberState::Waiting);
    assert!(roster.stop(member.id()));
    assert!(member.stop_requested());
    member.set_waiting(false);
    assert_eq!(roster.rows()[0].state, MemberState::Running);
}

#[tokio::test]
async fn a_stop_wakes_the_member_awaiting_it() {
    let (roster, _) = roster();
    let mut member = roster.start("coder", None, "step");
    assert!(!member.stop_requested());
    roster.stop(member.id());
    member.stopped().await;
    assert!(member.stop_requested());
}

#[test]
fn reset_clears_the_halt_and_the_ended_rows() {
    let (roster, _) = roster();
    roster
        .start("coder", None, "old")
        .finish(MemberState::Done, "completed");
    let live = roster.start("coder", None, "live");
    roster.stop_all();
    assert!(roster.halted());
    roster.reset();
    assert!(!roster.halted());
    assert_eq!(roster.rows().len(), 1);
    assert_eq!(roster.rows()[0].id, live.id());
}

/// A surface that only writes committed lines reads these. Each start and
/// each end is reported once, with the row as it stood then, even after the
/// row itself has been pruned from the list.
#[test]
fn every_start_and_end_is_reported_once_even_after_its_row_is_gone() {
    let (roster, _) = roster();
    for n in 0..KEEP_ENDED + 2 {
        roster
            .start("coder", None, &format!("step {n}"))
            .finish(MemberState::Done, "completed");
    }
    assert_eq!(roster.rows().len(), KEEP_ENDED, "older rows were pruned");
    let events = roster.drain_events();
    assert_eq!(events.len(), 2 * (KEEP_ENDED + 2));
    assert!(matches!(&events[0], RosterEvent::Started(row) if row.activity == "step 0"));
    assert!(matches!(
        &events[1],
        RosterEvent::Ended(row) if row.activity == "step 0" && row.outcome == "completed"
    ));
    assert!(roster.drain_events().is_empty(), "drained once");

    // A dropped handle and a stop are ends too.
    drop(roster.start("coder", None, "lost"));
    let ends: Vec<MemberState> = roster
        .drain_events()
        .into_iter()
        .filter_map(|event| match event {
            RosterEvent::Ended(row) => Some(row.state),
            RosterEvent::Started(_) => None,
        })
        .collect();
    assert_eq!(ends, [MemberState::Failed]);
}

#[test]
fn token_counts_stay_short() {
    for (tokens, text) in [
        (0, "0"),
        (940, "940"),
        (1_000, "1.0k"),
        (116_200, "116.2k"),
        (999_949, "999.9k"),
        (999_950, "1.0M"),
        (1_300_000, "1.3M"),
    ] {
        assert_eq!(fmt_tokens(tokens), text);
    }
}

#[derive(Debug, Clone)]
enum Op {
    Start,
    Finish(usize),
    Stop(usize),
    StopAll,
}

fn ops() -> impl Strategy<Value = Vec<Op>> {
    proptest::collection::vec(
        prop_oneof![
            3 => Just(Op::Start),
            2 => (0usize..8).prop_map(Op::Finish),
            2 => (0usize..8).prop_map(Op::Stop),
            1 => Just(Op::StopAll),
        ],
        0..40,
    )
}

proptest! {
    /// Over any sequence of starts, ends and stops: a stop reaches exactly the
    /// member it names, stop-all reaches every live one, an ended member is
    /// never reached, and the list of ended rows stays short.
    #[test]
    fn stops_reach_exactly_the_live_members_they_name(ops in ops()) {
        let (roster, _) = roster();
        let mut live: Vec<Member> = Vec::new();
        let mut asked: std::collections::BTreeSet<u64> = Default::default();
        for op in ops {
            match op {
                Op::Start => live.push(roster.start("coder", None, "step")),
                Op::Finish(i) if i < live.len() => {
                    live.remove(i).finish(MemberState::Done, "completed");
                }
                Op::Stop(i) if i < live.len() => {
                    prop_assert!(roster.stop(live[i].id()));
                    asked.insert(live[i].id());
                }
                Op::StopAll => {
                    prop_assert_eq!(roster.stop_all(), live.len());
                    asked.extend(live.iter().map(Member::id));
                }
                Op::Finish(_) | Op::Stop(_) => {}
            }
            for member in &live {
                prop_assert_eq!(member.stop_requested(), asked.contains(&member.id()));
            }
            let rows = roster.rows();
            let ended = rows.iter().filter(|r| !r.state.is_live()).count();
            prop_assert!(ended <= KEEP_ENDED);
            prop_assert_eq!(rows.len() - ended, live.len());
            for row in rows.iter().filter(|r| !r.state.is_live()) {
                prop_assert!(!roster.stop(row.id), "an ended member is never stopped");
            }
        }
    }
}
