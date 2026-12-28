use super::*;
use newt_core::agentic::roster::Roster;
use newt_core::tty::str_width;
use proptest::prelude::*;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

/// A list built through the real roster: `(role, activity, end)` per member,
/// where `end` is `None` for a member still running.
fn list(members: &[(&str, &str, Option<MemberState>)]) -> AgentList {
    let now = Arc::new(AtomicU64::new(0));
    let clock = Arc::clone(&now);
    let roster = Roster::new(Arc::new(move || {
        Duration::from_secs(clock.load(Ordering::Relaxed))
    }));
    let mut live = Vec::new();
    for (role, activity, end) in members {
        let member = roster.start(role, None, activity);
        match end {
            Some(state) => {
                member.set_tokens(116_200);
                member.finish(*state, "completed");
            }
            None => live.push(member),
        }
    }
    now.store(200, Ordering::Relaxed);
    // A working member has reported its model's reply so far, just now.
    for member in &live {
        member.progress(None, 116_200, "", "");
    }
    let list = AgentList {
        members: roster.rows(),
        now: roster.now(),
        headline: None,
    };
    // Rows are copies; ending the handles afterwards does not change them.
    drop(live);
    list
}

#[test]
fn there_is_no_list_without_members() {
    for term_h in [0, 5, 24, 200] {
        assert_eq!(list_rows(&AgentList::default(), term_h), 0);
        assert!(layout(&AgentList::default(), None, 80, term_h).is_empty());
        assert!(layout(&AgentList::default(), Some(&Focus::default()), 80, term_h).is_empty());
    }
}

/// While a run is in progress the list keeps one member row even when no
/// member is working (one has ended, the next has not started), so its
/// height does not change between members; every change of height moves the
/// prompt. With no run and no member there is no list at all.
#[test]
fn a_run_between_members_keeps_its_row_and_no_run_means_no_list() {
    let between = AgentList {
        headline: Some("1 of 3 landed".to_string()),
        ..AgentList::default()
    };
    assert!(!between.is_empty());
    assert_eq!(list_rows(&between, 40), 2);
    assert_eq!(
        layout(&between, None, 80, 40),
        ["  ● main  1 of 3 landed", BETWEEN]
    );
    // One member working: the same two rows.
    let mut working = list(&[("coder", "step", None)]);
    working.headline = between.headline.clone();
    assert_eq!(list_rows(&working, 40), 2);
    // No run, no member: nothing.
    assert!(AgentList::default().is_empty());
    // The keys have nowhere to go but `main` while nobody is working.
    let mut focus = Focus::entering(&between);
    assert_eq!(focus.selected(&between), 0);
    assert_eq!(focus.key(ListKey::Down, &between), ListAction::None);
    assert_eq!(focus.selected(&between), 0);
}

#[test]
fn a_short_terminal_gets_one_summary_line() {
    let list = list(&[
        ("coder", "Extract a.rs", None),
        ("reviewer", "Extract a.rs", Some(MemberState::Done)),
        ("coder", "Extract b.rs", Some(MemberState::Done)),
    ]);
    assert_eq!(list_rows(&list, MIN_FULL_HEIGHT - 1), 1);
    assert_eq!(
        layout(&list, None, 80, MIN_FULL_HEIGHT - 1),
        ["  3 agents · 1 running"]
    );
}

#[test]
fn a_waiting_member_shows_in_the_summary_and_in_its_row() {
    let now = Duration::from_secs(1);
    let roster = Roster::new(Arc::new(move || now));
    let member = roster.start("coder", None, "Extract a.rs");
    member.set_waiting(true);
    let list = AgentList {
        members: roster.rows(),
        now,
        headline: None,
    };
    assert_eq!(summary(&list), "1 agent · 0 running · 1 waiting");
    assert!(layout(&list, None, 80, 40)[1].starts_with("  ◆ coder"));
}

#[test]
fn a_full_row_reads_role_activity_elapsed_and_tokens() {
    let list = list(&[("coder", "read_file (call 12)", None)]);
    let lines = layout(&list, None, 80, 40);
    assert_eq!(lines[0], "  ● main");
    assert_eq!(
        lines[1],
        "  ○ coder  read_file (call 12)  3m 20s · 116.2k chars"
    );
}

/// The mark on a working member's row moves only when the member does: it
/// is lit as each report arrives, in two colours that take turns, warm for
/// a while after, then back to the row's own. A row's figure says when the
/// member has been quiet long enough to matter.
#[test]
fn a_members_mark_is_lit_by_its_reports_and_its_row_says_when_it_is_quiet() {
    let now = Arc::new(AtomicU64::new(0));
    let clock = Arc::clone(&now);
    let roster = Roster::new(Arc::new(move || {
        Duration::from_millis(clock.load(Ordering::Relaxed))
    }));
    let member = roster.start("coder", None, "Extract a.rs");
    let at = |ms: u64| {
        now.store(ms, Ordering::Relaxed);
        let list = AgentList {
            members: roster.rows(),
            now: roster.now(),
            headline: None,
        };
        lines(&list, None, 80, 40).remove(1)
    };
    assert_eq!(at(0).pulse, None, "not heard from yet");

    member.progress(Some("the model is writing"), 10, "", "");
    let first = at(100).pulse;
    member.progress(Some("the model is writing"), 20, "", "");
    let second = at(200).pulse;
    assert!(matches!(first, Some(Pulse::Flash(_))), "{first:?}");
    assert!(matches!(second, Some(Pulse::Flash(_))), "{second:?}");
    assert_ne!(first, second, "each report changes the colour");
    assert_eq!(at(1_000).pulse, Some(Pulse::Warm));
    let cold = at(5_000);
    assert_eq!(cold.pulse, None);
    assert!(cold.text.ends_with("5s · 20 chars"), "{}", cold.text);

    let quiet = at(20_200);
    assert!(quiet.text.ends_with("20s · quiet 20s"), "{}", quiet.text);
    // The usual end: a last report, then the member exits. Its mark is not
    // left lit.
    member.progress(Some("the model is writing"), 30, "", "");
    member.finish(MemberState::Done, "completed");
    assert_eq!(at(20_250).pulse, None, "an ended member has no pulse");
}

/// A member's view is its status, its log, and then what is arriving from
/// it under a heading that says whose words they are.
#[cfg(unix)]
#[test]
fn a_members_view_is_its_status_its_log_and_what_is_arriving() {
    let roster = Roster::new(Arc::new(|| Duration::from_secs(90)));
    let members = crate::session_view::SessionMembers::new(roster.clone());
    let member = roster.start("coder", None, "Extract a.rs");
    member.record("── brief to the coder ──");
    member.note("read_file (call 1)");
    let (status, lines) = view(&members, member.id(), 80).unwrap();
    assert_eq!(status, "read_file (call 1) · 0s · read-only");
    assert_eq!(lines, ["── brief to the coder ──", "read_file (call 1)"]);

    member.progress(
        Some("the model is writing"),
        1_500,
        "the model's reply, as it arrives",
        "Next I will\nmove the function",
    );
    let (status, lines) = view(&members, member.id(), 80).unwrap();
    assert_eq!(status, "the model is writing · 0s · 1.5k chars · read-only");
    assert_eq!(
        lines,
        [
            "── brief to the coder ──",
            "read_file (call 1)",
            "── the model's reply, as it arrives ──",
            "Next I will",
            "move the function",
        ]
    );
    // Narrow: what is arriving wraps, so its newest words are on screen.
    let (_, lines) = view(&members, member.id(), 8).unwrap();
    assert_eq!(lines.last().map(String::as_str), Some("function"));
    assert_eq!(view(&members, member.id() + 1, 80), None);

    // Ended: how it ended leads, and nothing is shown arriving.
    let id = member.id();
    member.finish(MemberState::Done, "complete");
    let (status, lines) = view(&members, id, 80).unwrap();
    assert!(status.starts_with("✓ complete · "), "{status}");
    assert_eq!(lines, ["── brief to the coder ──", "read_file (call 1)"]);
}

#[test]
fn an_ended_row_leads_with_how_it_ended() {
    let list = list(&[("reviewer", "Extract a.rs", Some(MemberState::Done))]);
    assert!(layout(&list, None, 80, 40)[1].starts_with("  ✓ reviewer  completed · Extract a.rs"));
}

#[test]
fn narrowing_cuts_the_activity_then_the_tokens_then_the_elapsed_time() {
    let list = list(&[("coder", "Moving cap-exit helpers into cap_exit.rs", None)]);
    let row = &list.members[0];
    let at = |width| member_line(row, false, list.now, width);
    assert!(at(80).contains("cap_exit.rs") && at(80).contains("116.2k"));
    let cut = at(50);
    assert!(
        cut.contains('…') && cut.contains("3m 20s · 116.2k chars"),
        "{cut}"
    );
    let no_figure = at(22);
    assert!(
        no_figure.contains("3m 20s") && !no_figure.contains("chars"),
        "{no_figure}"
    );
    assert_eq!(at(10), "  ○ coder");
}

/// `main` takes no turn while sub-agents run. Its row says what the run is
/// doing, so a waiting operator can tell a working session from a hung one;
/// the key hint takes the row while the list has the keys, and the one-line
/// form on a short terminal carries the same words.
#[test]
fn the_main_row_says_what_the_run_is_doing() {
    let mut list = list(&[("coder", "step", None)]);
    list.headline = Some("1 of 3 landed · step 2: attempt 1 of 3".to_string());
    assert_eq!(
        layout(&list, None, 80, 40)[0],
        "  ● main  1 of 3 landed · step 2: attempt 1 of 3"
    );
    assert_eq!(
        layout(&list, Some(&Focus::default()), 80, 40)[0],
        format!("❯ ● main  {HINT}")
    );
    assert_eq!(
        summary(&list),
        "1 agent · 1 running · 1 of 3 landed · step 2: attempt 1 of 3"
    );
    // Narrow: cut to fit, never wider than the terminal.
    assert!(layout(&list, None, 20, 40)[0].chars().count() <= 20);
}

#[test]
fn the_hint_rides_the_main_row_only_while_the_list_has_the_keys() {
    let list = list(&[("coder", "step", None)]);
    assert_eq!(layout(&list, None, 80, 40)[0], "  ● main");
    assert_eq!(
        layout(&list, Some(&Focus::default()), 80, 40)[0],
        format!("❯ ● main  {HINT}")
    );
}

#[test]
fn the_window_follows_the_selection_past_the_last_shown_row() {
    let many: Vec<(&str, &str, Option<MemberState>)> = (0..MAX_MEMBER_ROWS + 3)
        .map(|_| ("coder", "step", None))
        .collect();
    let list = list(&many);
    let mut focus = Focus::default();
    for _ in 0..many.len() {
        focus.key(ListKey::Down, &list);
    }
    let lines = layout(&list, Some(&focus), 80, 40);
    assert_eq!(lines.len(), 1 + MAX_MEMBER_ROWS);
    assert!(
        lines.last().unwrap().starts_with('❯'),
        "the selected row is visible"
    );
}

/// `main` is the top row and the prompt is above it: going up from `main`
/// gives the keys back, and an operator arriving from the prompt starts on
/// the first sub-agent.
#[test]
fn up_from_main_leaves_and_arriving_from_the_prompt_selects_the_first_member() {
    let list = list(&[("coder", "step", None), ("reviewer", "step", None)]);
    let mut focus = Focus::entering(&list);
    assert_eq!(focus.selected(&list), 1);
    assert_eq!(focus.key(ListKey::Up, &list), ListAction::None);
    assert_eq!(focus.selected(&list), 0);
    assert_eq!(focus.key(ListKey::Up, &list), ListAction::Leave);
    // With nothing listed, arriving selects `main`.
    assert_eq!(Focus::entering(&AgentList::default()).selected(&list), 0);
}

#[test]
fn enter_views_a_member_and_leaves_from_main() {
    let list = list(&[("coder", "step", None)]);
    let mut focus = Focus::default();
    assert_eq!(focus.key(ListKey::Enter, &list), ListAction::Leave);
    focus.key(ListKey::Down, &list);
    assert_eq!(
        focus.key(ListKey::Enter, &list),
        ListAction::View(list.members[0].id)
    );
}

/// #3569: Enter on a durable sub-agent's row gives it the prompt; a step
/// member's row still only views. Fails if the durable role is not read.
#[test]
fn enter_switches_into_a_durable_member_and_only_views_a_step_member() {
    let list = list(&[("coder", "step", None), ("flock:scout", "waiting", None)]);
    let mut focus = Focus::default();
    focus.key(ListKey::Down, &list);
    assert_eq!(
        focus.key(ListKey::Enter, &list),
        ListAction::View(list.members[0].id)
    );
    focus.key(ListKey::Down, &list);
    assert_eq!(
        focus.key(ListKey::Enter, &list),
        ListAction::SwitchIn(list.members[1].id)
    );
}

#[test]
fn stop_names_the_selected_live_member_and_nothing_else() {
    let list = list(&[
        ("coder", "a", None),
        ("coder", "b", Some(MemberState::Done)),
    ]);
    let mut focus = Focus::default();
    assert_eq!(
        focus.key(ListKey::Stop, &list),
        ListAction::None,
        "main is never stopped"
    );
    focus.key(ListKey::Down, &list);
    assert_eq!(
        focus.key(ListKey::Stop, &list),
        ListAction::Stop(list.members[0].id)
    );
    focus.key(ListKey::Down, &list);
    assert_eq!(
        focus.key(ListKey::Stop, &list),
        ListAction::None,
        "an ended member is not stopped"
    );
    assert_eq!(focus.key(ListKey::StopAll, &list), ListAction::StopAll);
}

#[test]
fn a_selected_member_that_leaves_the_list_selects_main() {
    let two = list(&[("coder", "a", None), ("coder", "b", None)]);
    let mut focus = Focus::default();
    focus.key(ListKey::Down, &two);
    focus.key(ListKey::Down, &two);
    assert_eq!(focus.selected(&two), 2);
    let one = AgentList {
        members: two.members[..1].to_vec(),
        now: two.now,
        headline: None,
    };
    assert_eq!(focus.selected(&one), 0);
}

fn member() -> impl Strategy<Value = (String, String, Option<MemberState>, u64)> {
    (
        "[a-z]{1,12}",
        ".{0,120}",
        prop_oneof![
            Just(None),
            Just(Some(MemberState::Done)),
            Just(Some(MemberState::Failed)),
            Just(Some(MemberState::Stopped)),
        ],
        0u64..5_000_000,
    )
}

fn key() -> impl Strategy<Value = ListKey> {
    prop_oneof![
        Just(ListKey::Up),
        Just(ListKey::Down),
        Just(ListKey::Enter),
        Just(ListKey::Stop),
        Just(ListKey::StopAll),
        Just(ListKey::Leave),
    ]
}

proptest! {
    /// Over generated member sets, key sequences and terminal sizes: the list
    /// has exactly the rows it asked for, no row is wider than the terminal,
    /// the selection stays in the list, and a stop only ever names the
    /// selected member while it is live.
    #[test]
    fn the_list_fits_and_the_keys_stay_inside_it(
        members in proptest::collection::vec(member(), 0..12),
        keys in proptest::collection::vec(key(), 0..30),
        width in 1u16..140,
        term_h in 1u16..60,
    ) {
        let now = Duration::from_secs(90);
        let roster = Roster::new(Arc::new(move || now));
        let mut live = Vec::new();
        for (role, activity, end, tokens) in &members {
            let member = roster.start(role, None, activity);
            member.set_tokens(*tokens);
            match end {
                Some(state) => member.finish(*state, "done"),
                None => live.push(member),
            }
        }
        let list = AgentList {
            members: roster.rows(),
            now,
            headline: None,
        };
        let mut focus = Focus::default();
        for key in keys {
            let at = focus.selected(&list);
            let action = focus.key(key, &list);
            prop_assert!(focus.selected(&list) <= list.members.len());
            match action {
                ListAction::Stop(id) | ListAction::View(id) | ListAction::SwitchIn(id) => {
                    let selected = &list.members[at - 1];
                    prop_assert_eq!(selected.id, id);
                    if matches!(action, ListAction::Stop(_)) {
                        prop_assert!(selected.state.is_live());
                    }
                }
                ListAction::StopAll | ListAction::Leave | ListAction::None => {}
            }
            let lines = layout(&list, Some(&focus), width, term_h);
            prop_assert_eq!(lines.len(), list_rows(&list, term_h) as usize);
            for line in &lines {
                prop_assert!(str_width(line) <= width as usize, "{:?} at {}", line, width);
            }
            if lines.len() > 1 {
                prop_assert_eq!(lines.iter().filter(|l| l.starts_with('❯')).count(), 1);
            }
        }
        prop_assert_eq!(list.is_empty(), layout(&list, None, width, term_h).is_empty());
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 11:26 EST | Date: 2026-12-25
