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
fn drafting_never_flashes_new_steps_in_the_progress_panel() {
    use newt_core::agentic::{PlanModeControl, PromptDisposition};
    let (mut s, ledger) = setup();
    let mode = crate::PlanModeState::default();
    s.signal(Signal::Plan(plan::reader(ledger.clone()).watch(&mode)));
    for disposition in [PromptDisposition::Plan, PromptDisposition::Act] {
        mode.begin_plan_display(disposition);
        if disposition == PromptDisposition::Act {
            mode.set_plan_mode(true).unwrap();
        }
        ledger.set_plan(&["draft".into(), "test".into()]);
        // Repaint while the model is still writing the explanation.
        s.measure(68, 24, 3);
        assert!(s.ui.region(PLAN).is_none());
        assert!(s.plan.progress.is_none());
        assert_eq!(s.pending_plan().unwrap().len(), 2);
        let mount = ledger.display_plan().0;
        s.signal(Signal::ProposedPlan(mount));
        s.signal(Signal::ApprovedPlan(mount));
        s.measure(68, 24, 3);
        assert!(s.ui.region(PLAN).is_some());
        mode.clear();
    }
}

#[test]
fn proposed_steps_belong_to_review_until_this_plan_is_approved() {
    let (mut s, ledger) = setup();
    ledger.set_plan(&["read *literally*".into(), "write\x1b[2J".into()]);
    let mount = ledger.display_plan().0;
    s.measure(68, 24, 3);
    assert!(event(&mut s, KeyCode::F(7)));
    s.signal(Signal::ProposedPlan(mount));
    s.measure(68, 24, 3);
    assert_eq!(s.ui.focused(), Some(PROMPT));
    assert!(s.ui.region(PLAN).is_none());
    assert!(s.plan.progress.is_none());
    let rows = s.pending_plan().unwrap();
    assert!(rows[0].contains("read *literally*"));
    assert!(!rows[1].contains('\x1b'));
    // Closing a question (including discussion, decline or Escape) is
    // independent of the verdict the chat loop eventually receives.
    s.window_opened();
    s.window_closed();
    s.measure(68, 24, 3);
    assert!(s.ui.region(PLAN).is_none());
    s.signal(Signal::ApprovedPlan(mount));
    s.measure(68, 24, 3);
    assert!(s.pending_plan().is_none());
    assert!(s.ui.region(PLAN).is_some());
    ledger.advance();
    s.measure(68, 24, 3);
    assert_eq!(s.plan.progress.as_deref(), Some("1 of 2 steps done"));
    // Identical text in a replacement plan is still a fresh proposal.
    ledger.set_plan(&["read *literally*".into(), "write\x1b[2J".into()]);
    s.signal(Signal::ProposedPlan(ledger.display_plan().0));
    s.signal(Signal::ApprovedPlan(mount));
    s.measure(68, 24, 3);
    assert!(s.ui.region(PLAN).is_none());
    ledger.set_plan(&["ordinary scheduled work".into()]);
    s.measure(68, 24, 3);
    assert!(s.pending_plan().is_none());
    assert!(s.ui.region(PLAN).is_some());
    // Abandon clears the ledger instead of releasing the proposal.
    s.signal(Signal::ProposedPlan(ledger.display_plan().0));
    s.measure(68, 24, 3);
    ledger.clear();
    s.measure(68, 24, 3);
    assert!(s.pending_plan().is_none());
    assert!(s.plan.progress.is_none() && s.plan.rows.is_empty());
    assert!(s.ui.region(PLAN).is_none());
}

#[test]
fn completing_a_pinned_plan_returns_focus_and_releases_the_whole_panel() {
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
    assert!(s.ui.region(PLAN).is_none());
    assert!(s.plan.progress.is_none());
    assert_eq!(s.ui.focused(), Some(PROMPT));
    let transcript = s.finished_lines();
    assert!(transcript
        .iter()
        .any(|line| line == "Completed plan (23/23)"));
    assert_eq!(transcript.last().unwrap(), " [x] step 22");
    assert!(s.finished_lines().is_empty());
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
fn a_completed_plan_frees_the_footer_even_at_small_heights() {
    let (mut s, ledger) = setup();
    ledger.set_plan(&["one".into(), "two".into()]);
    s.measure(62, 20, 3);
    assert!(s.region_height(PLAN) > 1);
    ledger.advance();
    ledger.advance();
    s.measure(62, 20, 3);
    assert_eq!(s.region_height(PLAN), 0);
    for height in 1..18 {
        let h = s.measure(33, height, 9);
        assert!(s.plan.progress.is_none());
        let footer = s.ui.region(PROMPT).unwrap();
        assert!(h <= height && footer.region.area.height > 0);
        assert_eq!(footer.region.area.y + footer.region.area.height, height);
    }
}

#[cfg(feature = "live-spill")]
#[test]
fn completion_waits_behind_an_earlier_tool_then_wakes_the_transcript() {
    let (mut s, ledger) = setup();
    let archive = Arc::new(crate::completed_spill::CompletedSpillArchive::default());
    let log = archive.enable_history();
    s.set_history(log.clone());
    s.finished_lines();
    let call = log.begin(None, "update_plan", "").unwrap();
    ledger.set_plan(&["publish".into()]);
    ledger.advance();
    // The final step can be observed before the tool itself returns.
    assert!(s.finished_lines().is_empty());
    assert!(!s.transcript_ready());
    drop(call);
    assert!(s.transcript_ready());
    let rows = s.finished_lines();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1], "▶ Completed plan (1/1)");
    assert!(!s.transcript_ready());
}

#[test]
fn returning_from_a_window_cannot_refocus_a_completed_plan() {
    let (mut s, ledger) = setup();
    ledger.set_plan(&["publish".into()]);
    s.measure(68, 24, 3);
    event(&mut s, KeyCode::F(7));
    assert_eq!(s.ui.focused(), Some(PLAN));
    s.window_opened();
    ledger.advance();
    s.measure(68, 24, 3);
    s.window_closed();
    s.measure(68, 24, 3);
    assert_eq!(s.ui.focused(), Some(PROMPT));
    assert!(!s.inspecting());
}

#[cfg(feature = "live-spill")]
#[test]
fn completed_plans_reopen_in_history_once_per_mount_including_resume() {
    use crate::completed_spill::CompletedSpillArchive;
    let (mut s, ledger) = setup();
    let archive = Arc::new(CompletedSpillArchive::default());
    let log = archive.enable_history();
    s.set_history(log.clone());
    s.finished_lines();
    let labels = ["read *literally*".into(), "write\x1b[2J".into()];
    ledger.set_plan(&labels);
    ledger.advance();
    s.measure(68, 24, 3);
    assert!(s.finished_lines().is_empty());
    ledger.advance();
    let mut saved = ledger.snapshot();
    saved.steps[0].verify = Some("never display this command".into());
    log.thought(std::time::Duration::from_secs(2));
    s.measure(68, 24, 3);
    assert_eq!(s.plan_rows(), 0);
    assert_eq!(
        s.finished_lines(),
        ["Thought for 2s", "▶ Completed plan (2/2)"]
    );
    let [(at, entry)] = s
        .take_disclosures()
        .try_into()
        .unwrap_or_else(|_| panic!("one disclosure"));
    assert_eq!(at, 1);
    ledger.restore(&saved);
    s.measure(40, 15, 3);
    assert!(s.finished_lines().is_empty());
    assert!(s.plan.progress.is_none());
    assert_eq!(ledger.snapshot(), saved);
    let id = entry.occurrence();
    let row = log.entry(id).unwrap();
    assert_eq!(&*row.lines, &[" [x] read *literally*", " [x] write"]);
    assert!(archive.latest().is_none());
    let open = |s: &Session| s.ui.list(HISTORY).unwrap().reading(id).unwrap().expanded;
    assert!(!open(&s));
    s.expand_entry(&entry);
    assert!(open(&s));
    assert!(event(&mut s, KeyCode::Left));
    assert!(!open(&s));
    assert!(event(&mut s, KeyCode::Esc));
    ledger.clear();
    s.measure(60, 20, 3);
    assert!(s.finished_lines().is_empty());
    // First observation of a previously saved, fully checked plan.
    ledger.restore(&saved);
    s.measure(60, 20, 3);
    assert_eq!(s.finished_lines(), ["▶ Completed plan (2/2)"]);
    assert_ne!(s.take_disclosures()[0].1.occurrence(), id);
    assert!(s.finished_lines().is_empty());
}

#[test]
fn a_completed_proposal_waits_for_its_own_approval() {
    let (mut s, ledger) = setup();
    s.finished_lines();
    for approve in [false, true] {
        ledger.set_plan(&["deferred".into()]);
        let mount = ledger.display_plan().0;
        s.signal(Signal::ProposedPlan(mount));
        ledger.advance();
        s.measure(68, 24, 3);
        assert!(s.finished_lines().is_empty());
        assert!(s.pending_plan().is_some());
        if approve {
            s.signal(Signal::ApprovedPlan(mount));
            s.measure(68, 24, 3);
            assert_eq!(
                s.finished_lines(),
                ["Completed plan (1/1)", " [x] deferred"]
            );
        } else {
            ledger.clear();
            s.measure(68, 24, 3);
            assert!(s.finished_lines().is_empty());
        }
    }
}
