//! Combined session behavior under live progress at two small widths.
use super::*;
use newt_core::StepLedger;

#[test]
fn plan_clicks_keep_the_two_reading_positions_independent() {
    let (mut s, a) = setup(12);
    let ledger = Arc::new(newt_core::SessionStepLedger::default());
    s.signal(Signal::Plan(plan::reader(ledger.clone())));
    let labels = (1..=19).map(|i| format!("task {i}")).collect::<Vec<_>>();
    ledger.set_plan(&labels);
    let failed = a.begin_action(None, "run_command", "cargo test").unwrap();
    failed.complete(outcome(false), &output(), None);
    let first = a.begin_action(None, "run_command", "cargo test").unwrap();
    let last = a.begin_action(None, "read_file", "build.yml").unwrap();
    frame(&mut s, 72, 25);
    press(&mut s, KeyCode::F(6));
    press(&mut s, KeyCode::BackTab);
    press(&mut s, KeyCode::BackTab);
    press(&mut s, KeyCode::Right);
    frame(&mut s, 72, 25);
    press(&mut s, KeyCode::PageDown);
    let shown = frame(&mut s, 72, 25);
    let pos = |s: &Session, id: &str| {
        let list = s.ui.list(id).unwrap();
        list.reading(list.selected_id().unwrap()).unwrap()
    };
    let held = pos(&s, HISTORY);
    assert!(held.offset > 0 && held.manual == Some(true));
    let top = shown.lines().position(|l| l.contains("Plan 0/19")).unwrap() as u16;
    let view = ratatui::layout::Rect::new(0, 4, 72, s.height);
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        assert!(s.pointer(
            MouseEvent {
                kind,
                column: 3,
                row: view.y + top,
                modifiers: KeyModifiers::NONE
            },
            view
        ));
    }
    frame(&mut s, 72, 25);
    assert_eq!(s.ui.focused(), Some(PLAN));
    assert_eq!(pos(&s, PLAN).manual, Some(false));
    press(&mut s, KeyCode::Right);
    frame(&mut s, 72, 25);
    press(&mut s, KeyCode::PageUp);
    frame(&mut s, 72, 25);
    let step = pos(&s, PLAN);
    assert!(step.offset > 0 && step.manual == Some(true));
    ledger.advance();
    last.complete(outcome(true), "contents", None);
    frame(&mut s, 36, 14);
    first.complete(outcome(true), "42 passed", None);
    let updated = frame(&mut s, 72, 25);
    assert!(
        updated.contains("Plan 1/19") && updated.contains("failure "),
        "{updated}"
    );
    assert_eq!(pos(&s, HISTORY), held);
    assert_eq!(pos(&s, PLAN), step);
    ledger.set_plan(&labels);
    frame(&mut s, 72, 25);
    assert_eq!(s.ui.focused(), Some(HISTORY));
    press(&mut s, KeyCode::F(7));
    assert_eq!(pos(&s, PLAN).manual, None);
    press(&mut s, KeyCode::Left);
    assert_eq!(pos(&s, PLAN).manual, Some(false));
    press(&mut s, KeyCode::Esc);
    assert_eq!(s.ui.focused(), Some(HISTORY));
    assert_eq!(pos(&s, HISTORY), held);
    press(&mut s, KeyCode::Esc);
    assert_eq!(s.ui.focused(), Some(PROMPT));
}

#[test]
fn prompt_and_ready_editor_cover_their_full_color_roles_including_spaces() {
    use crate::session_history::Submission;
    for mode in [ColorMode::Light, ColorMode::Dark, ColorMode::Mono] {
        let (mut s, a) = setup(8);
        s.color = mode;
        let log = a.enable_history();
        assert_eq!(
            log.prompt("  original  text", || true),
            Submission::Recorded
        );
        let height = s.measure(50, 15, 8);
        let mut terminal = Terminal::new(TestBackend::new(50, height)).unwrap();
        let mut area = ratatui::layout::Rect::default();
        terminal
            .draw(|f| area = s.paint(f, "fixture", false).unwrap())
            .unwrap();
        assert!(area.height <= 7 && area.bottom() == height);
        let buf = terminal.backend().buffer();
        let bg = super::super::paint::input_style(mode)
            .bg
            .unwrap_or(ratatui::style::Color::Reset);
        for y in area.top()..area.bottom() {
            for x in 0..50 {
                assert_eq!(buf[(x, y)].bg, bg);
            }
        }
        let y = (0..area.y)
            .find(|&y| {
                (0..50)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
                    .starts_with(if mode.is_mono() {
                        ">   original  text"
                    } else {
                        "❯   original  text"
                    })
            })
            .unwrap();
        assert_eq!(buf[(49, y)].bg, bg);
        if !mode.is_mono() {
            assert_eq!(buf[(0, y)].fg, crate::theme::color(crate::theme::Role::Dim));
            assert_ne!(buf[(0, y)].fg, buf[(4, y)].fg);
        }
    }
}

/// #3794. Monochrome still used triangle glyphs on the plan and long
/// prompts. Only controls are substituted, never the operator's text.
#[test]
fn plan_and_prompt_controls_respect_the_ascii_setting() {
    for (mode, open, closed, more) in [
        (ColorMode::Mono, 'v', '>', "> more..."),
        (ColorMode::Never, '▼', '▶', "▸ more..."),
        (ColorMode::Light, '▼', '▶', "▸ more..."),
        (ColorMode::Dark, '▼', '▶', "▸ more..."),
    ] {
        let (mut s, a) = setup(12);
        s.color = mode;
        let ledger = Arc::new(newt_core::SessionStepLedger::default());
        s.signal(Signal::Plan(plan::reader(ledger.clone())));
        ledger.set_plan(&["first".into(), "next".into()]);
        let log = a.enable_history();
        log.prompt("one ▶\ntwo\nthree\nfour", || true);
        let cue = if mode.is_mono() {
            "> one ▶"
        } else {
            "❯ one ▶"
        };
        let active = frame(&mut s, 80, 24);
        assert!(active.contains(&format!("{open} Plan 0/2")), "{active}");
        assert!(active.contains(more) && active.contains(cue), "{active}");
        press(&mut s, KeyCode::F(7));
        press(&mut s, KeyCode::Left);
        let folded = frame(&mut s, 80, 24);
        assert!(folded.contains(&format!("{closed} Plan 0/2")), "{folded}");
        let history = s.finished_lines();
        assert_eq!(history.last().map(String::as_str), Some(more));
        assert_eq!(
            history
                .iter()
                .filter(|line| newt_core::tty::width::strip_ansi(line).trim_end() == cue)
                .count(),
            1
        );
        assert!(s.finished_lines().is_empty());
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 10:47 EST | Date: 2026-12-25
