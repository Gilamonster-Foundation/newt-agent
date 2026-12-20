//! #3794. Observe a real scheduled ledger without exposing commands, tools
//! or mutation controls to the session.
use super::*;
use crossterm::event::{KeyCode, KeyEvent};
use newt_core::StepLedger;
use std::sync::Arc;

fn event(s: &mut Session, key: KeyCode) -> bool {
    s.intercept(&Event::Key(KeyEvent::new(key, KeyModifiers::NONE)))
}

fn setup() -> (Session, Arc<newt_core::SessionStepLedger>) {
    let ledger = Arc::new(newt_core::SessionStepLedger::default());
    let mut session = Session::new(false);
    session.signal(Signal::Plan(plan::reader(ledger.clone())));
    session.transition(Phase::Ready);
    session.measure(68, 24, 3);
    (session, ledger)
}

#[test]
fn a_plan_can_finish_while_pinned_then_be_dismissed() {
    let (mut s, ledger) = setup();
    assert!(s.ui.region(PLAN).is_none());
    assert!(event(&mut s, KeyCode::F(7)));
    assert!(!s.inspecting());
    ledger.set_plan(&(0..23).map(|i| format!("step {i}")).collect::<Vec<_>>());
    s.measure(68, 24, 3);
    assert!(event(&mut s, KeyCode::F(7)));
    assert_eq!(s.ui.focused(), Some(PLAN));
    assert!(event(&mut s, KeyCode::Right));
    assert!(event(&mut s, KeyCode::PageUp));
    let reading = |s: &Session| {
        let list = s.ui.list(PLAN).unwrap();
        let id = list.selected_id().unwrap();
        list.reading(id).unwrap()
    };
    let held = reading(&s);
    assert!(held.expanded && held.offset > 0);
    ledger.advance();
    s.measure(68, 24, 3);
    assert_eq!(reading(&s), held);
    assert!(event(&mut s, KeyCode::Delete));
    assert_eq!(s.ui.focused(), Some(PLAN));
    for _ in 1..23 {
        ledger.advance();
    }
    s.measure(68, 24, 3);
    assert!(reading(&s).expanded);
    assert_eq!(reading(&s).offset, held.offset);
    assert!(s.ui.list(PLAN).unwrap().items()[0]
        .summary
        .contains("23/23"));
    assert!(event(&mut s, KeyCode::Delete));
    s.measure(68, 24, 3);
    assert!(s.ui.region(PLAN).is_none());
    assert_eq!(s.ui.focused(), Some(PROMPT));
    ledger.set_plan(&["new goal".into()]);
    s.measure(68, 24, 3);
    assert_eq!(reading(&s).manual, None);
}

#[test]
fn replacing_or_clearing_the_focused_plan_cannot_submit_or_inherit_an_override() {
    let (mut s, ledger) = setup();
    ledger.set_plan(&["one".into(), "two".into()]);
    s.measure(54, 16, 3);
    event(&mut s, KeyCode::F(7));
    event(&mut s, KeyCode::Left);
    ledger.advance();
    s.measure(54, 16, 3);
    assert_eq!(s.region_height(PLAN), 1);
    assert!(s.intercept(&Event::Paste("do not submit".into())));
    ledger.set_plan(&["replacement".into(), "three".into()]);
    s.measure(54, 16, 3);
    assert_eq!(s.ui.focused(), Some(PROMPT));
    assert!(s.region_height(PLAN) > 1);
    event(&mut s, KeyCode::F(7));
    assert!(event(&mut s, KeyCode::Enter));
    ledger.clear();
    s.measure(54, 16, 3);
    assert!(s.ui.region(PLAN).is_none());
    assert_eq!(s.ui.focused(), Some(PROMPT));
    assert!(!event(&mut s, KeyCode::End));
}

#[test]
fn an_unpinned_completed_plan_keeps_only_a_summary() {
    let (mut s, ledger) = setup();
    ledger.set_plan(&["one".into(), "two".into()]);
    s.measure(62, 20, 3);
    assert!(s.region_height(PLAN) > 1);
    ledger.advance();
    ledger.advance();
    s.measure(62, 20, 3);
    assert_eq!(s.region_height(PLAN), 1);
    for height in 1..18 {
        let h = s.measure(33, height, 9);
        let footer = s.ui.region(PROMPT).unwrap();
        assert!(h <= height && footer.region.area.height > 0);
        assert_eq!(footer.region.area.y + footer.region.area.height, height);
    }
}
