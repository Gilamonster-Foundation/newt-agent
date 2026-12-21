//! The display and pointer must follow the bound slots, including when
//! the inline block is much shorter than the terminal.
use super::*;
use newt_core::StepLedger;
use newtui::interface::documents::Format;
use ratatui::{backend::TestBackend, Terminal};
use std::sync::Arc;

const PLAN_FIRST: &str = r#"
version: 1
root:
  id: session
  kind: frame
  children:
    - { id: history, kind: accordion, slot: above_input, source: events, window_percent: 60 }
    - { id: plan, kind: accordion, slot: body, source: steps, hide_when_empty: true }
    - { id: prompt, kind: input, slot: footer, source: draft, enabled: ready, max_rows: 4 }
"#;

fn plan_first() -> Session {
    let mut session = Session::new(false);
    let json = include_str!("../../../assets/plan-first.json");
    session.ui = Runtime::new(layout::parse(json, Format::Json).unwrap(), PROMPT);
    let ledger = Arc::new(newt_core::SessionStepLedger::default());
    ledger.set_plan(&["Build".into(), "Verify".into()]);
    session.signal(Signal::Plan(plan::reader(ledger)));
    session.capture(&[b"loading".to_vec()]);
    session.transition(Phase::Ready);
    session
}

/// The old painter put history first even when the layout placed it directly
/// above the draft. Check the rendered cells as well as the editor rectangle.
#[test]
fn render_follows_slots_instead_of_declaration_order() {
    let mut s = plan_first();
    let height = s.measure(80, 24, 8);
    let mut term = Terminal::new(TestBackend::new(80, height)).unwrap();
    term.draw(|frame| {
        let input = s.paint(frame, "model", false).unwrap();
        assert_eq!((input.height, input.bottom()), (4, height));
    })
    .unwrap();
    let rows: Vec<String> = term
        .backend()
        .buffer()
        .content()
        .chunks(80)
        .map(|row| row.iter().map(|c| c.symbol()).collect())
        .collect();
    assert!(rows[0].starts_with("▼ Plan 0/2"), "{rows:?}");
    assert!(rows[usize::from(height - 5)].starts_with("▶ Session ready"));
}

/// The old pointer dispatched to history when a plan occupied the first row.
#[cfg(feature = "live-spill")]
#[test]
fn click_follows_plan_slot_in_an_offset_viewport() {
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    let mut s = plan_first();
    let height = s.measure(80, 24, 8);
    let area = ratatui::layout::Rect::new(5, 24 - height, 80, height);
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        assert!(s.pointer(
            MouseEvent {
                kind,
                column: area.right() - 1,
                row: area.y,
                modifiers: KeyModifiers::NONE
            },
            area
        ));
    }
    assert_eq!(s.ui.focused(), Some(PLAN));
}

/// A layout that binds in a general-purpose NewtUI host may have an
/// always-enabled or hidden editor. Neither is a valid Newt session.
#[test]
fn reject_unsafe_session_shapes_before_they_reach_the_presenter() {
    for (from, to) in [
        ("enabled: ready, ", ""),
        ("enabled: ready", "enabled: ready, visible: ready"),
        ("id: session", "id: other"),
        ("id: history", "id: history, visible: ready"),
        ("source: events", "source: steps"),
        ("source: steps", "source: events"),
        ("id: plan", "id: plan, id: second"),
        ("slot: above_input", "slot: footer"),
        ("max_rows: 4", "max_rows: 0"),
        ("max_rows: 4", "command: submit"),
        ("source: draft", "source: other"),
        ("version: 1", "version: 2"),
    ] {
        let text = PLAN_FIRST.replace(from, to);
        assert_ne!(text, PLAN_FIRST);
        assert!(
            layout::parse(&text, Format::Yaml).is_err(),
            "accepted {to:?}"
        );
    }
}

/// A config signal arriving after the first frame must not reset an
/// explicitly selected layout or enable submission during startup.
#[test]
fn explicit_file_supplies_layout_while_the_host_owns_readiness_and_color() {
    let mut s = Session::new(true);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("screen.yml");
    std::fs::write(&path, PLAN_FIRST).unwrap();
    s.load_layout(&path).unwrap();
    s.signal(Signal::Configure {
        sticky: true,
        percent: 21,
        preview: 9,
        color: ColorMode::Mono,
    });
    s.measure(60, 18, 8);
    assert!(s.ui.region("banner").is_none());
    assert_eq!(s.region_height(PROMPT), 4);
    assert!(!s.ui.region(PROMPT).unwrap().enabled);
    assert!(s.intercept(&Event::Paste("future".into())));
    assert_eq!(s.color, ColorMode::Mono);
    assert!(s.transition(Phase::Ready));
    s.measure(60, 18, 8);
    assert!(s.ui.region(PROMPT).unwrap().enabled);
}

/// A bad edit must never change the active bindings or a reader's open folds.
#[test]
fn reload_keeps_the_live_session_and_rejects_incomplete_edits() {
    let mut s = plan_first();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("screen.yaml");
    std::fs::write(&path, PLAN_FIRST).unwrap();
    s.load_layout(&path).unwrap();
    s.measure(80, 24, 7);
    assert!(s.ui.enter(HISTORY));
    s.inspect(Key::Right);
    let previous = s.ui.snapshot();
    std::fs::write(&path, "version: 1\nroot: {").unwrap();
    let err = s.reload_layout().unwrap_err();
    assert!(err.to_string().contains("line"), "{err}");
    assert_eq!(s.ui.snapshot(), previous);
    std::fs::write(&path, PLAN_FIRST.replace("max_rows: 4", "max_rows: 6")).unwrap();
    s.reload_layout().unwrap();
    s.measure(80, 24, 7);
    assert_eq!(s.ui.focused(), Some(HISTORY));
    assert!(s.ui.list(HISTORY).unwrap().reading(START).unwrap().expanded);
    assert_eq!(s.region_height(PROMPT), 6);
}

#[test]
fn layout_files_are_bounded_regular_documents_with_safe_diagnostics() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = Session::new(false);
    for (name, text, reason) in [
        ("unknown.toml", PLAN_FIRST.to_owned(), ".json"),
        ("big.yaml", " ".repeat(65_537), "64 KiB"),
        (
            "bad.json",
            r#"{"private_content": false}"#.to_owned(),
            "layout",
        ),
        (
            "bad.yml",
            PLAN_FIRST.replace("source: events", "source: private_content"),
            "source",
        ),
    ] {
        let path = dir.path().join(name);
        std::fs::write(&path, text).unwrap();
        let error = s.load_layout(&path).unwrap_err().to_string();
        assert!(
            error.contains(reason) && !error.contains("private_content"),
            "{error}"
        );
    }
    let path = dir.path().join("directory.yaml");
    std::fs::create_dir(&path).unwrap();
    assert!(s
        .load_layout(&path)
        .unwrap_err()
        .to_string()
        .contains("regular"));
    assert!(s.layout_path.is_none());
}

/// A header cannot inject terminal commands via its label.
#[test]
fn reject_banner_controls() {
    let yaml = include_str!("../../../assets/session.yaml");
    let text = yaml.replace("label: Newt", r#"label: "Newt\u001b[2J""#);
    assert!(layout::parse(&text, Format::Yaml).is_err());
}

/// The plan-first example should keep short plans completely visible.
#[test]
fn a_small_plan_uses_the_available_body() {
    let mut s = plan_first();
    s.measure(80, 24, 3);
    assert_eq!(s.ui.region(PLAN).unwrap().region.rows.len(), 3);
}

/// The host can change or remove inspector shortcuts without modifying
/// a layout, the editor or the hints printed on the next frame.
#[test]
fn remapping_the_inspectors_updates_keys_and_their_hints() {
    use crossterm::event::KeyEvent;
    let mut s = Session::new(false);
    s.focus_keys
        .replace(HISTORY, [KeyCode::F(8), KeyCode::F(9)]);
    s.focus_keys.replace(PLAN, []);
    s.transition(Phase::Ready);
    s.finished_lines();
    let height = s.measure(80, 24, 3);
    let mut term = Terminal::new(TestBackend::new(80, height)).unwrap();
    term.draw(|frame| {
        s.paint(frame, "fixture", false);
    })
    .unwrap();
    let text: String = term
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(
        text.contains("F8 history") && !text.contains("F7 plan"),
        "{text}"
    );
    let key = |n| Event::Key(KeyEvent::new(KeyCode::F(n), KeyModifiers::NONE));
    assert!(!s.intercept(&key(6)));
    assert!(!s.intercept(&key(7)));
    assert!(s.intercept(&key(9)));
    assert!(s.reading_history());
    assert!(s.intercept(&key(8)));
    assert!(!s.inspecting());
}

/// Publication to scrollback must use the same preview as the live prompt.
#[cfg(feature = "live-spill")]
#[test]
fn prompt_disclosure_uses_the_file_limit_and_measures_the_triangle_in_cells() {
    use crate::{completed_spill::CompletedSpillArchive, session_history::Submission};
    let mut s = plan_first();
    let archive = Arc::new(CompletedSpillArchive::default());
    let log = archive.enable_history();
    s.set_history(log.clone());
    assert_eq!(
        log.prompt("a\n12345678\nc\nd", || true),
        Submission::Recorded
    );
    s.measure(20, 24, 1);
    let rows = s.finished_lines();
    assert_eq!(rows.last().unwrap(), " | 12345678 ▶ 2 more");
    assert!(s.finished_lines().is_empty());
}
