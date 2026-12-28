//! #3793. Grounded by the cockpit PTY test. Drive the same raw event gate
//! and assignments as the live presenter with a deterministic preamble.
use super::*;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

fn key(code: KeyCode) -> Event {
    Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
}
fn lines(n: usize) -> Vec<Vec<u8>> {
    (1..=n)
        .map(|i| format!("status line {i}: keeping a logical anchor").into_bytes())
        .collect()
}

fn window(session: &Session) -> std::ops::Range<usize> {
    session
        .ui
        .list("history")
        .unwrap()
        .window("startup")
        .unwrap()
}

#[test]
fn empty_initialization_has_no_disclosure_in_history() {
    let mut session = Session::new(true);
    session.transition(Phase::Ready);
    session.measure(80, 32, 3);
    let lines = session.finished_lines();
    assert_eq!(lines.len(), 1);
    assert!(lines[0].starts_with("Initialization"), "{lines:?}");
    #[cfg(feature = "live-spill")]
    assert!(session.take_disclosures().is_empty());
}

#[test]
fn fast_and_slow_launch_accept_no_typeahead_before_success() {
    for n in [0, 1, 75] {
        for (mut s, start) in [(Session::new(true), 68), (Session::framed(true), 71)] {
            assert_eq!(s.measure(80, 24, 3), 24);
            for event in [
                key(KeyCode::Char('x')),
                Event::Paste("future".into()),
                key(KeyCode::Enter),
            ] {
                assert!(s.intercept(&event));
            }
            assert!(s.capture(&lines(n)));
            s.measure(80, 24, 3);
            if n > 0 {
                assert_eq!(window(&s).end, n);
            }
            if n == 75 {
                // Docked can show seven preamble lines. Reserving the
                // eight-row logo in Framed leaves room for four.
                assert_eq!(window(&s), start..75);
            }
            assert!(s.transition(Phase::Ready));
            assert!(!s.transition(Phase::Ready));
            s.measure(80, 24, 3);
            assert!(!s.intercept(&key(KeyCode::Enter)));
            assert!(!s.capture(&lines(1)));
            assert!(window(&s).is_empty());
            assert_eq!(s.ui.list("history").unwrap().total_rows(), 1);
            assert!(s.intercept(&key(KeyCode::F(6))));
            assert!(s.intercept(&key(KeyCode::Right)));
            assert_eq!(s.ui.focused(), Some("history"));
            assert!(s.intercept(&key(KeyCode::Enter)));
            assert!(s.intercept(&key(KeyCode::Esc)));
            assert_eq!(s.ui.focused(), Some("prompt"));
        }
    }
}

/// The disabled editor swallowed Ctrl-D even while MCP was connecting.
#[test]
fn startup_allows_exit_without_accepting_drafts() {
    let mut s = Session::new(false);
    let eof = Event::Key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL));
    assert!(s.intercept(&key(KeyCode::Char('d'))));
    assert!(!s.intercept(&eof));
    assert!(s.intercept(&key(KeyCode::F(6))));
    assert!(!s.intercept(&eof));
    assert!(s.transition(Phase::Ready));
    assert!(s.intercept(&eof));
    assert!(s.intercept(&key(KeyCode::Esc)));
    assert!(!s.intercept(&eof));
}

#[test]
fn reading_survives_readiness_and_rewrap_without_stealing_editor_focus() {
    let mut s = Session::new(true);
    s.capture(&lines(65));
    s.measure(80, 24, 3);
    s.intercept(&key(KeyCode::F(6)));
    s.intercept(&key(KeyCode::PageUp));
    let start = window(&s).start;
    assert!(start > 0);
    s.capture(&lines(8));
    s.transition(Phase::Ready);
    s.measure(80, 24, 3);
    assert_eq!(window(&s).start, start);
    assert_eq!(s.ui.focused(), Some("history"));
    assert!(s.ui.region("prompt").unwrap().enabled);
    s.measure(21, 14, 3);
    assert!(window(&s).start > start);
    s.measure(80, 24, 3);
    assert_eq!(window(&s).start, start);
    assert!(s.intercept(&Event::Paste("never edit while browsing".into())));
    s.intercept(&key(KeyCode::Esc));
    assert!(!s.intercept(&key(KeyCode::End)));
}

#[test]
fn failure_and_interruption_are_terminal_and_keep_permitted_diagnostics() {
    for phase in [Phase::Failed, Phase::Cancelled] {
        let mut s = Session::new(false);
        s.capture(&[b"\x1b[31msetup stopped\x1b[0m".to_vec()]);
        assert!(s.transition(phase));
        assert!(!s.transition(Phase::Ready));
        s.measure(60, 18, 3);
        assert!(s.intercept(&key(KeyCode::Enter)));
        let summary = s.finished_lines().join("\n");
        assert!(summary.contains(phase.label(s.color)));
        assert!(summary.contains("setup stopped"));
        assert!(!summary.contains('\x1b'));
    }
}

#[test]
fn narrow_banner_uses_the_measured_body_and_keeps_input_at_the_bottom() {
    for sticky in [true, false] {
        let mut s = Session::new(true);
        s.signal(Signal::Configure {
            sticky,
            header: Default::default(),
            percent: 40,
            preview: 3,
            color: ColorMode::Mono,
        });
        s.measure(40, 21, 3);
        assert!(s.ui.region("banner").unwrap().region.area.height > 1);
        s.capture(&lines(40));
        s.measure(40, 21, 3);
        assert_eq!(
            s.ui.region("banner").unwrap().region.area.height,
            u16::from(sticky)
        );
        for height in 1..=20 {
            s.measure(10, height, 3);
            let foot = s.ui.region("prompt").unwrap().region.area;
            assert_eq!(foot.y + foot.height, height);
            assert!(foot.height > 0);
        }
    }
}

/// #3793. The row before a wide detour may start mid-paragraph.
#[test]
fn resizing_wider_does_not_round_away_an_interior_reading_position() {
    let mut s = Session::new(true);
    s.capture(&lines(65));
    s.measure(20, 13, 3);
    s.intercept(&key(KeyCode::F(6)));
    s.intercept(&key(KeyCode::PageUp));
    s.intercept(&key(KeyCode::Up));
    let original = window(&s).start;
    assert_ne!(original % 3, 0);
    for width in [82, 75, 24, 50, 20] {
        s.measure(width, 13, 3);
    }
    assert_eq!(window(&s).start, original);
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 11:13 EST | Date: 2026-12-26
