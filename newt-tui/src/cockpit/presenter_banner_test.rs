//! Exercise the same writer, editor and terminal as the live presenter.
use super::super::tests::{
    screen_on, screen_with_block, test_chrome, transcript_rows, RealTerminal,
};
use super::*;

/// The launch art used to scroll away before the first prompt and
/// leave a stale starting message in the transcript. The Rich session
/// should hold one live header above the whole conversation.
#[test]
#[serial_test::serial(tty_arbiter)]
fn active_brand_occupies_the_top_rows_and_tracks_readiness() {
    let (mut screen, log) = screen_with_block(100, 36, 0, 36, &[], (0, 0));
    screen.anchor_footer = true;
    let editor = MountedEditor::new(
        crate::rich_input::Edit::Emacs,
        Some(0),
        Vec::new(),
        "my draft",
    );
    let mut session = Session::new(true);
    for (phase, working, cue) in [
        (Phase::Starting, false, "input disabled"),
        (Phase::Ready, false, "ready — type a task"),
        (Phase::Ready, true, "working"),
    ] {
        session.transition(phase);
        let height = session.measure(100, 36, 3);
        screen.relayout(height, 0).unwrap();
        screen
            .draw(&editor, test_chrome(), false, Some((&session, working)))
            .unwrap();
        let grid = crate::interaction_view_pty_test::erasing_grid(&log.text(), 36);
        let header = grid[..8].join("\n");
        assert!(
            header.contains("⢸⣿⣍") && header.contains("New Tech Agent"),
            "{grid:?}"
        );
        assert!(
            header.contains(crate::VERSION) && header.contains(cue),
            "{grid:?}"
        );
        assert_eq!(grid.join("\n").matches("New Tech Agent").count(), 1);
        if phase == Phase::Ready {
            assert!(grid[33..].join("\n").contains("my draft"), "{grid:?}");
        }
    }
}

/// A native terminal moves the header before it sends SIGWINCH. A cached
/// banner used to disappear on the first resize and overwrite part of a
/// reply on the next. Exercise real history with no spare transcript rows.
#[test]
#[serial_test::serial(tty_arbiter)]
#[ignore = "real tmux terminal; weekly/release real-resource tier"]
fn a_real_terminal_pins_or_releases_the_header_without_losing_replies() {
    for sticky in [true, false] {
        let Some(term) = RealTerminal::open() else {
            return;
        };
        let mut screen = screen_on((term.tty(), term.tty()), 80, 24, 0, 24, &[], (0, 0));
        let mut session = Session::new(false);
        session.signal(Signal::Configure {
            sticky,
            percent: 40,
            preview: 3,
            color: newt_core::ColorMode::Mono,
        });
        session.transition(Phase::Ready);
        screen.anchor_footer = true;
        let editor =
            MountedEditor::new(crate::rich_input::Edit::Emacs, Some(0), Vec::new(), "draft");
        let draw = |screen: &mut Screen, session: &Session| {
            screen
                .draw(&editor, test_chrome(), false, Some((session, false)))
                .unwrap();
        };
        screen.relayout(session.measure(80, 24, 3), 0).unwrap();
        draw(&mut screen, &session);
        let first = term.screen(|r| r[3].contains("New Tech Agent"));
        assert!(first[3].contains("New Tech Agent"), "{first:?}");
        session.finished_lines();
        let expected: Vec<String> = (0..36).map(|n| format!("T{n:02}")).collect();
        for batch in expected.chunks(6) {
            screen
                .insert_rows(batch.iter().map(|s| s.as_bytes().to_vec()).collect())
                .unwrap();
            screen.relayout(session.measure(80, 24, 3), 0).unwrap();
            draw(&mut screen, &session);
        }
        let archive = term.history(|r| r[20] == "T35" && r[22].contains("draft"));
        assert_eq!(transcript_rows(&archive), expected, "{archive:?}");
        assert_eq!(
            archive.join("\n").matches("New Tech Agent").count(),
            1,
            "{archive:?}"
        );
        for (cols, rows) in [(80, 24), (80, 21), (39, 13), (80, 24), (100, 35)] {
            if (cols, rows) != (screen.cols, screen.rows) {
                term.tmux(&[
                    "resize-window",
                    "-x",
                    &cols.to_string(),
                    "-y",
                    &rows.to_string(),
                ]);
                let frame = screen.caret_frame.unwrap();
                let measured = block_top_from_reply(term.cursor_row(), frame.y - frame.top);
                screen
                    .resize(cols, rows, session.measure(cols, rows, 3), 0, measured)
                    .unwrap();
                draw(&mut screen, &session);
            }
            let shown = term.screen(|r| r[usize::from(rows - 2)].contains("draft"));
            let header = shown[..8].join("\n");
            assert_eq!(
                header.contains("New Tech Agent") || header.contains("Newt  ready"),
                sticky,
                "{cols}x{rows}: {shown:?}"
            );
            assert_eq!(
                shown[usize::from(rows - 4)],
                "T35",
                "{cols}x{rows}: {shown:?}"
            );
            assert_eq!(
                transcript_rows(&term.history(|_| true)),
                expected,
                "{cols}x{rows}: {shown:?}"
            );
        }
    }
}

/// A question may need more space than the prompt. It used to scroll
/// the pinned logo away and leave the editor stranded halfway up the pane.
#[test]
#[serial_test::serial(tty_arbiter)]
#[ignore = "real tmux terminal; weekly/release real-resource tier"]
fn a_real_terminal_returns_the_header_and_prompt_after_inline_questions() {
    let Some(term) = RealTerminal::open() else {
        return;
    };
    let mut screen = screen_on((term.tty(), term.tty()), 80, 24, 0, 24, &[], (0, 0));
    screen.anchor_footer = true;
    let mut session = Session::new(false);
    session.transition(Phase::Ready);
    session.finished_lines();
    let height = session.measure(80, 24, 3);
    screen.relayout(height, 0).unwrap();
    let editor = MountedEditor::new(crate::rich_input::Edit::Emacs, Some(0), Vec::new(), "draft");
    let draw = |screen: &mut Screen| {
        screen
            .draw(&editor, test_chrome(), false, Some((&session, false)))
            .unwrap();
    };
    draw(&mut screen);
    let mut expected = Vec::new();
    for requested in [10, 19, 24, 6] {
        let batch: Vec<_> = (0..12).map(|n| format!("T{requested:02}-{n:02}")).collect();
        screen
            .insert_rows(batch.iter().map(|s| s.as_bytes().to_vec()).collect())
            .unwrap();
        expected.extend(batch);
        draw(&mut screen);
        let panel = screen.reserve_modal_rows(requested).unwrap();
        if panel.start >= 8 {
            let shown = term.screen(|r| !r[22].contains("draft"));
            assert!(shown[3].contains("New Tech Agent"), "{shown:?}");
        }
        screen.release_modal(&panel).unwrap();
        screen.tty.release().unwrap();
        screen.relayout(height, 0).unwrap();
        draw(&mut screen);
        let shown = term.screen(|r| r[22].contains("draft"));
        assert!(
            shown[3].contains("New Tech Agent") && shown[22].contains("draft"),
            "{shown:?}"
        );
        let archive = term.history(|_| true);
        assert_eq!(transcript_rows(&archive), expected, "{archive:?}");
        assert_eq!(
            archive.join("\n").matches("New Tech Agent").count(),
            1,
            "{archive:?}"
        );
    }
}
