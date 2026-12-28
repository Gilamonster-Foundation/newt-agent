//! Exercise the same writer, editor and terminal as the live presenter.
use super::super::tests::{
    screen_on, screen_with_block, test_chrome, transcript_rows, RealTerminal,
};
use super::*;

/// Closing two successive approvals over a full table must not trade any
/// visible rows for layout padding or archive another copy of the table.
#[test]
#[serial_test::serial(tty_arbiter)]
fn inline_approval_restores_the_visible_transcript() {
    let (mut screen, log) = screen_with_block(103, 57, 54, 3, &[], (0, 55));
    screen.anchor_footer = true;
    screen
        .tail
        .extend((0..80).map(|i| format!("T{i:02}").into_bytes()));
    for rows in [23, 39, 57] {
        let panel = screen.reserve_modal_rows(rows).unwrap();
        screen.release_modal(&panel).unwrap();
        screen.tty.release().unwrap();
        assert_eq!(screen.padding, 0, "closing a {rows}-row question");
        assert_eq!(screen.top, 54);
        assert_eq!(screen.tail.len(), 80);
    }
    let output = log.text();
    assert!(!output.contains('\n'), "a modal archived transcript rows");
    assert!(output.contains("T26") && output.contains("T79"));
    assert!(!output.contains("T25"), "duplicated native history");
}

/// #3834. Opening and closing a second approval both redraw the same
/// stop notice. Only committing a second result can add it to history.
#[test]
#[serial_test::serial(tty_arbiter)]
fn one_stop_remains_one_history_row_across_another_approval() {
    const STOP: &str =
        ">  shepherd: stopped at step-1 after 0 step(s) landed; handing it to the planner.";
    let (mut screen, log) = screen_with_block(189, 54, 51, 3, &[], (0, 52));
    screen.anchor_footer = true;
    screen
        .tail
        .extend((0..51).map(|i| format!("T{i:02}").into_bytes()));
    screen.insert_rows(vec![STOP.as_bytes().to_vec()]).unwrap();
    let once = screen.tail.clone();
    assert_eq!(log.text().matches(STOP).count(), 1);
    let panel = screen.reserve_modal_rows(19).unwrap();
    assert_eq!(panel.redraw_from, Some(0));
    assert_eq!(log.text().matches(STOP).count(), 2);
    assert_eq!(screen.tail, once);
    screen.release_modal(&panel).unwrap();
    screen.tty.release().unwrap();
    assert_eq!(log.text().matches(STOP).count(), 3);
    assert_eq!(screen.tail, once);
    assert_eq!(
        screen
            .tail
            .iter()
            .filter(|row| row.as_slice() == STOP.as_bytes())
            .count(),
        1
    );
}

/// #3834. A growing editor borrowed three rows before the second
/// approval. Returning the middle row looked like another stop result.
#[test]
#[serial_test::serial(tty_arbiter)]
fn a_covered_stop_is_repainted_in_place_before_the_next_approval() {
    const STOP: &str = ">  shepherd: stopped";
    let (mut screen, log) = screen_with_block(189, 54, 49, 5, &[], (0, 52));
    screen.anchor_footer = true;
    let rows = ["before", STOP, "after"].map(|s| s.as_bytes().to_vec());
    screen.insert_rows(rows.to_vec()).unwrap();
    screen.relayout(28, 1).unwrap();
    assert_eq!(screen.covered, rows);
    let start = log.text().len();
    let panel = screen.reserve_modal_rows(19).unwrap();
    let output = log.text();
    let restored = &output[start..];
    assert!(
        restored.contains(&format!("\x1b[27;1H\x1b[2K{STOP}")),
        "{restored:?}"
    );
    assert!(!restored.contains('\n'), "a repaint must not scroll");
    assert!(screen.covered.is_empty());
    assert_eq!(screen.tail, rows);
    screen.release_modal(&panel).unwrap();
    screen.insert_rows(vec![STOP.as_bytes().to_vec()]).unwrap();
    assert_eq!(
        screen
            .tail
            .iter()
            .filter(|r| r.as_slice() == STOP.as_bytes())
            .count(),
        2
    );
}

/// A previous shell owns the rows above this short suffix. A small
/// approval fits, but a tall one has to leave those bytes to the terminal.
#[test]
#[serial_test::serial(tty_arbiter)]
fn inline_approval_borrows_only_the_suffix_newt_owns() {
    let (mut s, log) = screen_with_block(80, 24, 21, 3, &[], (0, 22));
    s.anchor_footer = true;
    s.tail
        .extend((0..6).map(|i| format!("T{i:02}").into_bytes()));
    let panel = s.reserve_modal_rows(8).unwrap();
    assert_eq!(panel.redraw_from, Some(15));
    s.release_modal(&panel).unwrap();
    s.tty.release().unwrap();
    assert!(!log.text().contains('\n'));
    let panel = s.reserve_modal_rows(15).unwrap();
    assert!(panel.redraw_from.is_none());
    s.release_modal(&panel).unwrap();
    s.tty.release().unwrap();
    assert!(log.text().contains('\n'));
}

/// Ground inline_approval_restores_the_visible_transcript in tmux's
/// primary screen and scrollback. The gap was visible only at the live end.
#[test]
#[serial_test::serial(tty_arbiter)]
#[ignore = "real tmux terminal; weekly/release real-resource tier"]
fn a_real_terminal_keeps_table_rows_together_after_inline_approvals() {
    let Some(term) = RealTerminal::open() else {
        return;
    };
    let mut screen = screen_on((term.tty(), term.tty()), 80, 24, 21, 3, &[], (0, 22));
    screen.anchor_footer = true;
    let mut expected: Vec<_> = (0..40).map(|i| format!("T{i:02}")).collect();
    screen
        .insert_rows(expected.iter().map(|s| s.as_bytes().to_vec()).collect())
        .unwrap();
    for height in [13, 22, 24] {
        let panel = screen.reserve_modal_rows(height).unwrap();
        execute!(
            screen.tty,
            MoveTo(0, panel.start),
            crossterm::style::Print("approval")
        )
        .unwrap();
        let during = term.screen(|r| r[usize::from(panel.start)] == "approval");
        if panel.start > 0 {
            assert_eq!(
                during[usize::from(panel.start - 1)],
                *expected.last().unwrap()
            );
        }
        screen.release_modal(&panel).unwrap();
        screen.tty.release().unwrap();
        let next = format!("T{height} done");
        screen.insert_rows(vec![next.as_bytes().to_vec()]).unwrap();
        expected.push(next);
        let shown = term.screen(|r| r[20] == *expected.last().unwrap());
        assert_eq!(&shown[..21], &expected[expected.len() - 21..]);
        let history = term.history(|_| true);
        assert_eq!(transcript_rows(&history), expected);
    }
}

/// Restoring a pinned header after writing one row into the space it
/// vacated overwrote the first transcript line instead of scrolling it.
#[test]
#[serial_test::serial(tty_arbiter)]
fn header_reclaims_padding_before_scrolling_the_next_row() {
    let (mut s, log) = screen_with_block(80, 24, 21, 3, &[], (0, 21));
    let mut session = Session::new(false);
    session.signal(Signal::Configure {
        sticky: true,
        header: Default::default(),
        percent: 40,
        preview: 3,
        color: newt_core::ColorMode::Mono,
    });
    session.transition(Phase::Ready);
    session.finished_lines();
    session.measure(80, 24, 3);
    s.anchor_footer = true;
    s.padding = 7;
    s.tail
        .extend((0..14).map(|n| format!("T{n:02}").into_bytes()));
    s.paint_banner(&session, "test", false).unwrap();
    let bytes = log.text();
    assert!(bytes.contains("\x1b[7M"), "{bytes:?}");
    assert!(bytes.contains("\x1b[8T"), "{bytes:?}");
    assert_eq!(s.padding, 0);
}

/// Returning a scrollbar column while the draft shrinks must keep the
/// existing spacer as well as the rows the draft just gave back.
#[test]
#[serial_test::serial(tty_arbiter)]
fn resizing_after_submission_keeps_padding_out_of_history() {
    let (mut s, log) = screen_with_block(103, 57, 51, 6, &[], (0, 55));
    s.anchor_footer = true;
    s.padding = 50;
    s.tail.push_back(b"prompt".to_vec());
    let mut session = Session::framed(false);
    session.transition(Phase::Ready);
    session.measure(103, 57, 6);
    s.paint_banner(&session, "test", true).unwrap();
    s.resize(102, 57, 3, 1, None).unwrap();
    session.measure(102, 56, 3);
    s.paint_banner(&session, "test", true).unwrap();
    assert_eq!(s.padding, s.top - s.banner.height() - 1);
    assert!(!log.text().contains('\n'), "archived layout rows");
}

/// Even one column of width change used to turn every unused layout row
/// into a blank line in the shell's history. Exercise the primary path
/// with mouse reporting disabled, in both header modes. Ground the padding
/// calculation above by shrinking the draft when the column is taken back.
#[test]
#[serial_test::serial(tty_arbiter)]
#[ignore = "real tmux terminal; weekly/release real-resource tier"]
fn resizing_the_ready_prompt_preserves_empty_space_as_layout() {
    for sticky in [true, false] {
        let Some(term) = RealTerminal::open() else {
            return;
        };
        let mut s = screen_on((term.tty(), term.tty()), 80, 24, 0, 24, &[], (0, 0));
        s.anchor_footer = true;
        let mut session = Session::new(false);
        session.signal(Signal::Configure {
            sticky,
            header: Default::default(),
            percent: 40,
            preview: 3,
            color: newt_core::ColorMode::Mono,
        });
        session.transition(Phase::Ready);
        let editor =
            MountedEditor::new(crate::rich_input::Edit::Emacs, Some(0), Vec::new(), "draft");
        s.relayout(session.measure(80, 24, 3), 0).unwrap();
        for i in 0..2 {
            s.draw(&editor, test_chrome(), false, Some((&session, false)))
                .unwrap();
            if i == 0 {
                let shown = term.screen(|r| r.iter().any(|l| l.contains("draft")));
                assert!(shown.iter().any(|l| l.contains("draft")), "{shown:?}");
                term.tmux(&["resize-window", "-x", "81"]);
                s.resize(81, 24, session.measure(81, 24, 5), 0, Some(s.top))
                    .unwrap();
            }
        }
        s.insert_rows(
            session
                .finished_lines()
                .into_iter()
                .map(String::into_bytes)
                .collect(),
        )
        .unwrap();
        term.tmux(&["resize-window", "-x", "80"]);
        s.resize(80, 24, session.measure(80, 24, 3), 0, None)
            .unwrap();
        s.draw(&editor, test_chrome(), false, Some((&session, false)))
            .unwrap();
        s.shutdown(b"done").unwrap();
        let all = term.history(|r| r.iter().any(|l| l == "done"));
        assert_eq!(
            &all[..2],
            ["Initialization - Session ready", "done"],
            "{all:?}"
        );
    }
}

/// A short scroll-away session used to archive the screenful of blank
/// layout rows between the artwork and the first committed prompt. A
/// draft height change could even split the logo between two lines.
#[test]
#[serial_test::serial(tty_arbiter)]
#[ignore = "real tmux terminal; weekly/release real-resource tier"]
fn a_real_terminal_commits_initialization_without_layout_padding() {
    for sticky in [true, false] {
        let Some(term) = RealTerminal::open() else {
            return;
        };
        let mut s = screen_on((term.tty(), term.tty()), 80, 24, 0, 24, &[], (0, 0));
        s.anchor_footer = true;
        let mut session = Session::new(false);
        session.signal(Signal::Configure {
            sticky,
            header: Default::default(),
            percent: 40,
            preview: 3,
            color: newt_core::ColorMode::Mono,
        });
        session.capture(&[b"checking local configuration".to_vec()]);
        session.transition(Phase::Ready);
        let editor =
            MountedEditor::new(crate::rich_input::Edit::Emacs, Some(0), Vec::new(), "draft");
        for lines in [3, 6, 3] {
            s.relayout(session.measure(80, 24, lines), 0).unwrap();
            s.draw(&editor, test_chrome(), false, Some((&session, false)))
                .unwrap();
        }
        let init = session.finished_lines();
        s.insert_rows(init.iter().map(|line| line.as_bytes().to_vec()).collect())
            .unwrap();
        for i in 0..32 {
            s.insert_rows(vec![format!("T{i:02}").into_bytes()])
                .unwrap();
            s.relayout(session.measure(80, 24, 3 + i % 2), 0).unwrap();
            s.draw(&editor, test_chrome(), false, Some((&session, false)))
                .unwrap();
        }
        // The last taller draft borrowed one transcript row. Give it
        // back before reading the entire native transcript.
        s.relayout(session.measure(80, 24, 3), 0).unwrap();
        s.draw(&editor, test_chrome(), false, Some((&session, false)))
            .unwrap();
        let all = term.history(|r| r.iter().any(|line| line == "T31"));
        let start = all
            .iter()
            .position(|l| l.contains("Session ready"))
            .unwrap();
        assert_eq!(start, 0, "blank rows or startup art in scrollback: {all:?}");
        assert!(all[start].starts_with("> Initialization"), "{all:?}");
        assert_eq!(
            all.iter().filter(|l| l.contains("New Tech Agent")).count(),
            usize::from(sticky)
        );
        let expected: Vec<_> = (0..32).map(|i| format!("T{i:02}")).collect();
        assert_eq!(transcript_rows(&all), expected, "{all:?}");
        assert_eq!(s.viewport_rect().bottom(), 24);
    }
}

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
    let mut session = Session::framed(true);
    for (phase, working, cue) in [
        (Phase::Starting, false, "input disabled"),
        (Phase::Ready, false, "Newt  ready"),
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
            header: Default::default(),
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
            usize::from(sticky),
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
    let mut session = Session::framed(false);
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

/// A scrolling logo used to flash on startup and disappear on the first
/// turn. The launching command, complete artwork and Initialization must
/// stay together after a short conversation, a long one and exit.
#[test]
#[ignore = "real tmux terminal; weekly/release real-resource tier"]
#[serial_test::serial(tty_arbiter)]
fn scrolling_logo_marks_the_launch_once_in_native_history() {
    let Some(term) = RealTerminal::open() else {
        return;
    };
    let mut s = screen_on((term.tty(), term.tty()), 80, 24, 0, 24, &[], (0, 0));
    s.anchor_footer = true;
    let mut session = Session::new(false);
    session.signal(Signal::Configure {
        sticky: false,
        header: Default::default(),
        percent: 40,
        preview: 3,
        color: newt_core::ColorMode::Mono,
    });
    // Only a summary with real detail should be a click target.
    session.capture(&[b"checking local configuration".to_vec()]);
    session.transition(Phase::Ready);
    let editor = MountedEditor::new(crate::rich_input::Edit::Emacs, Some(0), Vec::new(), "draft");
    s.relayout(session.measure(80, 24, 3), 0).unwrap();
    s.insert_rows(vec![b"LAUNCH".to_vec()]).unwrap();
    s.draw(&editor, test_chrome(), false, Some((&session, false)))
        .unwrap();
    let mark: Vec<_> = session
        .banner_lines("local", false)
        .iter()
        .map(|line| line.to_string().trim_end().to_owned())
        .collect();
    assert_eq!(mark.len(), 8);
    s.commit_session(&mut session, "local").unwrap();
    s.commit_session(&mut session, "local").unwrap();
    s.insert_rows(vec![b"FIRST".to_vec()]).unwrap();
    s.relayout(session.measure(80, 24, 3), 0).unwrap();
    s.draw(&editor, test_chrome(), false, Some((&session, false)))
        .unwrap();
    let live = term.screen(|r| r[20] == "FIRST");
    assert_eq!(live[10], "LAUNCH", "{live:?}");
    assert_eq!(live[11..19], mark, "{live:?}");
    assert_eq!(live[19], "> Initialization - Session ready");
    #[cfg(feature = "live-spill")]
    assert!(s.click_target(19).contains(&19));
    s.insert_rows((0..32).map(|n| format!("T{n:02}").into_bytes()).collect())
        .unwrap();
    s.shutdown(b"done").unwrap();
    let all = term.history(|r| r.iter().any(|l| l == "done"));
    assert_eq!(all[0], "LAUNCH", "{all:?}");
    assert_eq!(all[1..9], mark, "{all:?}");
    assert_eq!(all[9..11], ["> Initialization - Session ready", "FIRST"]);
    assert_eq!(
        all.iter().filter(|l| l.contains("New Tech Agent")).count(),
        1
    );
    assert_eq!(transcript_rows(&all).len(), 32);
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 20:36 EST | Date: 2026-12-27
