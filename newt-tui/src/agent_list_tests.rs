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
        member.set_tokens(116_200);
        match end {
            Some(state) => member.finish(*state, "completed"),
            None => live.push(member),
        }
    }
    now.store(200, Ordering::Relaxed);
    let list = AgentList {
        members: roster.rows(),
        now: roster.now(),
    };
    // Rows are copies; ending the handles afterwards does not change them.
    drop(live);
    list
}

#[test]
fn there_is_no_list_without_members() {
    for term_h in [0, 5, 24, 200] {
        assert_eq!(list_rows(0, term_h), 0);
        assert!(layout(&AgentList::default(), None, 80, term_h).is_empty());
        assert!(layout(&AgentList::default(), Some(&Focus::default()), 80, term_h).is_empty());
    }
}

#[test]
fn a_short_terminal_gets_one_summary_line() {
    let list = list(&[
        ("coder", "Extract a.rs", None),
        ("reviewer", "Extract a.rs", Some(MemberState::Done)),
        ("coder", "Extract b.rs", Some(MemberState::Done)),
    ]);
    assert_eq!(list_rows(3, MIN_FULL_HEIGHT - 1), 1);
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
        "  ○ coder  read_file (call 12)  3m 20s · ↓ 116.2k"
    );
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
    let cut = at(44);
    assert!(
        cut.contains('…') && cut.contains("3m 20s · ↓ 116.2k"),
        "{cut}"
    );
    let no_tokens = at(22);
    assert!(
        no_tokens.contains("3m 20s") && !no_tokens.contains('↓'),
        "{no_tokens}"
    );
    assert_eq!(at(10), "  ○ coder");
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
        let list = AgentList { members: roster.rows(), now };
        let mut focus = Focus::default();
        for key in keys {
            let at = focus.selected(&list);
            let action = focus.key(key, &list);
            prop_assert!(focus.selected(&list) <= list.members.len());
            match action {
                ListAction::Stop(id) | ListAction::View(id) => {
                    let selected = &list.members[at - 1];
                    prop_assert_eq!(selected.id, id);
                    if matches!(action, ListAction::Stop(_)) {
                        prop_assert!(selected.state.is_live());
                    }
                }
                ListAction::StopAll | ListAction::Leave | ListAction::None => {}
            }
            let lines = layout(&list, Some(&focus), width, term_h);
            prop_assert_eq!(lines.len(), list_rows(list.members.len(), term_h) as usize);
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
