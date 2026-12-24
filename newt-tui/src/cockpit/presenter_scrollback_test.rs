//! The primary terminal log must survive movement of the reader and
//! repeated changes of size. The editor and scroll bar stay transient.
use super::super::tests::{
    screen_on, screen_with_block, test_chrome, transcript_rows, RealTerminal,
};
use super::*;

/// After !date, the earlier controls were visible but their click
/// targets had been discarded with the old primary replay area.
#[test]
#[serial_test::serial(tty_arbiter)]
fn a_short_command_keeps_earlier_disclosures_clickable() {
    let (mut s, _) = screen_with_block(80, 24, 21, 3, &[], (0, 21));
    s.anchor_footer = true;
    s.padding = 17;
    s.tail
        .extend(["init", "first", "!date", ""].map(|r| r.as_bytes().to_vec()));
    s.disclosures.push((0, Disclosure::Initialization));
    for (end, y) in [(5, 15), (7, 13)] {
        s.shutdown(&[]).unwrap();
        s.finish_command(24, Some((0, end))).unwrap();
        s.resize(80, 24, 3, 0, None).unwrap();
        s.insert_rows(vec![vec![]]).unwrap();
        assert!(matches!(
            s.fold_click(y, &|_| None).unwrap(),
            Some(Disclosure::Initialization)
        ));
        assert!(s.fold_click(y + 1, &|_| None).unwrap().is_none());
        assert!(s.fold_click(19, &|_| None).unwrap().is_none());
    }
}

/// A long pinned conversation used to cover the real output of !date
/// with an older page as soon as the child returned the terminal.
#[test]
#[serial_test::serial(tty_arbiter)]
fn foreground_output_remains_on_the_live_primary_screen() {
    let (mut s, _) = screen_with_block(80, 24, 21, 3, &[], (0, 21));
    s.anchor_footer = true;
    s.tail
        .extend((0..30).map(|i| format!("T{i:02}").into_bytes()));
    assert!(s.overflows(13));
    s.shutdown(&[]).unwrap();
    s.finish_command(24, Some((0, 22))).unwrap();
    s.resize(80, 24, 3, 0, None).unwrap();
    assert!(!s.overflows(13), "the child owns the last row");
    assert!(
        s.tail.is_empty(),
        "stale targets must not cover shell output"
    );
    s.read_page(8, 79);
    s.scrollback.step(-3);
    s.read_page(8, 79);
    assert!(s.scrollback.page.iter().any(|p| p.1 == b"T24"));
    s.scrollback.close();
    s.insert_rows(vec![b"next".to_vec(); 12]).unwrap();
    assert!(!s.overflows(13));
    s.insert_rows(vec![b"new end".to_vec()]).unwrap();
    assert!(s.overflows(13));
    s.read_page(8, 79);
    assert_eq!(s.scrollback.page.last().unwrap().1, b"new end");
}

/// Repainting a pinned header must scroll a full screen of terminal
/// output first, including rows that never passed through the presenter.
#[test]
#[serial_test::serial(tty_arbiter)]
fn the_pinned_header_protects_rows_written_by_the_shell() {
    let (mut s, log) = screen_with_block(80, 24, 21, 3, &[], (0, 21));
    s.anchor_footer = true;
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
    s.shutdown(&[]).unwrap();
    s.finish_command(24, Some((0, 21))).unwrap();
    s.paint_banner(&session, "local", false).unwrap();
    assert_eq!(
        log.text().matches('\n').count(),
        usize::from(session.top_rows())
    );
}

/// A reader painted over empty terminal cells left a track and parts of
/// the resized header interleaved with completed turns on the primary screen.
#[test]
#[ignore = "real tmux terminal; weekly/release real-resource tier"]
fn resized_reader_leaves_only_completed_output_in_the_terminal() {
    crate::interaction_view_pty_test::drive_cockpit_case("rich_scrollback");
}

#[serial_test::serial(tty_arbiter)]
pub(crate) fn rich_scrollback_case() {
    let _tty = crate::cockpit::test_tty::TestTty::for_session();
    let Some(term) = RealTerminal::open() else {
        return;
    };
    let mut screen = screen_on((term.tty(), term.tty()), 80, 24, 0, 24, &[], (0, 0));
    // Only the output side belongs to tmux. Never query the test driver's stdin.
    screen.can_query_cursor = false;
    let mut session = Session::new(false);
    session.signal(Signal::Configure {
        sticky: true,
        header: Default::default(),
        percent: 40,
        preview: 3,
        color: newt_core::ColorMode::Mono,
    });
    session.transition(Phase::Ready);
    screen.anchor_footer = true;
    let editor = MountedEditor::new(
        crate::rich_input::Edit::Emacs,
        Some(0),
        Vec::new(),
        "unfinished draft",
    );
    screen.relayout(session.measure(80, 24, 3), 0).unwrap();
    screen
        .draw(&editor, test_chrome(), false, Some((&session, false)))
        .unwrap();
    session.finished_lines();
    let mut expected: Vec<_> = (0..52).map(|n| format!("T{n:02}")).collect();
    screen
        .insert_rows(expected.iter().map(|s| s.as_bytes().to_vec()).collect())
        .unwrap();
    screen.relayout(session.measure(80, 24, 3), 0).unwrap();
    screen
        .draw(&editor, test_chrome(), false, Some((&session, false)))
        .unwrap();
    for (cols, rows) in [(80, 24), (57, 16), (100, 32), (80, 24)] {
        let height = session.measure(cols, rows, 3);
        if (cols, rows) != (screen.cols, screen.rows) {
            term.tmux(&[
                "resize-window",
                "-x",
                &cols.to_string(),
                "-y",
                &rows.to_string(),
            ]);
            screen.resize(cols, rows, height, 0, None).unwrap();
        }
        screen.scrollback.active = true;
        screen.inspect_on(height, 0).unwrap();
        for beginning in [false, true] {
            let r = &mut screen.scrollback;
            if beginning {
                r.seek(0);
            } else {
                r.close();
            }
            screen
                .draw(&editor, test_chrome(), false, Some((&session, false)))
                .unwrap();
            let want = if beginning { "T00" } else { "T51" };
            let shown = term.screen(|page| page.iter().any(|l| l.starts_with(want)));
            assert!(shown.iter().any(|l| l.starts_with(want)), "{shown:?}");
            assert!(shown.iter().any(|l| l.ends_with(SCROLL_THUMB)), "{shown:?}");
            assert_eq!(screen.viewport_rect().bottom(), rows);
        }
    }
    // New output arrives after parking the header. Reclaiming one of
    // its empty rows before repaint used to overwrite the oldest turn.
    for i in 52..62 {
        let line = format!("T{i:02}");
        screen.insert_rows(vec![line.as_bytes().to_vec()]).unwrap();
        assert!(screen.inspection.is_some(), "output displaced the reader");
        expected.push(line);
        screen
            .draw(&editor, test_chrome(), false, Some((&session, false)))
            .unwrap();
        assert_eq!(screen.scrollback.page[0].1, b"T00");
        screen.scrollback.active = true;
        screen.inspect_on(session.measure(80, 24, 3), 0).unwrap();
        screen
            .draw(&editor, test_chrome(), false, Some((&session, false)))
            .unwrap();
    }
    // Simulate the last live draw on the way out, after the reader closes.
    screen.primary().unwrap();
    screen
        .draw(&editor, test_chrome(), false, Some((&session, false)))
        .unwrap();
    screen.shutdown(b"done").unwrap();
    let all = term.history(|r| r.iter().any(|l| l == "done"));
    assert_eq!(transcript_rows(&all), expected, "{all:?}");
    let saved = all.join("\n");
    assert!(saved.starts_with(&expected.join("\n")), "{saved}");
    assert!(
        !saved.contains([SCROLL_ABOVE, SCROLL_BELOW, SCROLL_THUMB, SCROLL_TRACK]),
        "{saved}"
    );
    assert!(
        !saved.contains("New Tech Agent") && !saved.contains("unfinished draft"),
        "{saved}"
    );
}

/// Once the lower arrow reached the live end, a wheel event could
/// transfer ownership to the terminal and move the footer off screen.
#[test]
#[serial_test::serial(tty_arbiter)]
fn arrows_wheel_and_thumb_stop_at_the_live_footer() {
    use MouseButton::Left;
    use MouseEventKind::{Down, Drag, Up};
    let (mut s, _) = screen_with_block(22, 12, 9, 3, &[], (0, 9));
    s.tail
        .extend((0..20).map(|i| format!("T{i:02}").into_bytes()));
    s.read_page(2, 21);
    let r = &mut s.scrollback;
    assert_eq!(r.end, 13);
    assert!(r.control(Down(Left), 21, 8));
    r.step(3);
    assert!(!r.reading());
    assert!(r.control(Down(Left), 21, 2));
    assert_eq!(r.offset, Some(12));
    assert!(r.control(Down(Left), 21, 5));
    assert_eq!(r.offset, Some(7));
    assert!(r.control(Down(Left), 21, 7));
    assert!(r.control(Drag(Left), 4, 0));
    assert_eq!(r.offset, Some(0));
    assert!(r.control(Drag(Left), 1, 11));
    assert!(!r.reading());
    assert!(r.control(Up(Left), 1, 11));
    assert!(!r.control(Drag(Left), 21, 3));
    s.read_page(2, 21);
    assert_eq!(s.scrollback.page.last().unwrap().1, b"T19");
    assert_eq!(s.viewport_rect().bottom(), 12);
}

/// Retaining a second unbounded transcript or forgetting the clipped
/// suffix on resize would make older prompt rows disappear or move.
#[test]
#[serial_test::serial(tty_arbiter)]
fn clipped_rows_keep_the_reader_position_within_one_bounded_tail() {
    let (mut s, _) = screen_with_block(30, 14, 11, 3, &[], (0, 11));
    s.anchor_footer = true;
    s.tail
        .extend((0..TAIL_ROWS).map(|i| format!("T{i:03}").into_bytes()));
    s.disclosures.push((0, Disclosure::Initialization));
    s.clip_visible(8);
    s.read_page(3, 29);
    s.scrollback.seek(5);
    s.read_page(3, 29);
    assert_eq!(s.scrollback.page[0].1, b"T005");
    let step = |s: &mut Screen<_>| {
        s.tail.push_back(b"next".to_vec());
        s.trim_tail();
        s.clip_visible(8);
        s.read_page(3, 29);
        assert_eq!(s.scrollback.older.len() + s.tail.len(), TAIL_ROWS);
    };
    step(&mut s);
    assert_eq!(s.scrollback.page[0].1, b"T005");
    assert!(s.disclosures.is_empty());
    for _ in 0..5 {
        step(&mut s);
    }
    assert!(s.scrollback.page[0].1.starts_with(b"Earlier rows expired"));
    assert_eq!(s.scrollback.page[1].1, b"T006");
    assert_eq!(s.scrollback.offset, Some(0));
    s.scrollback.close();
    s.read_page(3, 29);
    assert_eq!(s.scrollback.page.last().unwrap().1, b"next");
}

/// Width changes preserve the wrapped text at the top, even when a
/// single received row occupies several physical lines.
#[test]
#[serial_test::serial(tty_arbiter)]
fn framed_reader_anchors_to_text_on_rewrap() {
    let (mut screen, _) = screen_with_block(9, 7, 4, 3, &[], (0, 4));
    screen
        .tail
        .push_back(b"aaaabbbbccccddddeeeeffffgggghhhhiiiijjjjkkkkllll".to_vec());
    screen.read_page(1, 8);
    screen.scrollback.seek(2);
    screen.read_page(1, 8);
    assert_eq!(screen.scrollback.page[0].1, b"eeeeffff");
    screen.read_page(1, 4);
    assert_eq!(screen.scrollback.page[0].1, b"eeee");
    // A brief grow can make the entire conversation fit. Shrinking
    // again must not silently put the reader back into follow mode.
    screen.read_page(1, 80);
    assert_eq!(screen.scrollback.page.len(), 1);
    screen.read_page(1, 8);
    assert_eq!(screen.scrollback.page[0].1, b"eeeeffff");
    screen.scrollback.close();
    screen.read_page(1, 8);
    assert_eq!(screen.scrollback.page.last().unwrap().1, b"kkkkllll");
}

/// Rows that merely look like controls can be selected and copied,
/// but only the occurrence registered by the session can be opened.
#[test]
#[serial_test::serial(tty_arbiter)]
fn reflow_does_not_promote_text_to_a_disclosure() {
    let (mut s, _) = screen_with_block(14, 14, 11, 3, &[], (0, 11));
    s.tail.extend(
        ["▸ more...", "0123456789界界", "▸ more...", "init"].map(|line| line.as_bytes().to_vec()),
    );
    s.disclosures.push((3, Disclosure::Initialization));
    s.read_page(1, 13);
    assert_eq!(s.scrollback.page.len(), 5);
    assert!(s.scrollback.page[2].2);
    assert!(s.toggle_history(1).is_none());
    assert!(s.toggle_history(4).is_none());
    assert!(matches!(
        s.toggle_history(5),
        Some(Disclosure::Initialization)
    ));
    s.read_page(1, 24);
    assert!(matches!(
        s.toggle_history(4),
        Some(Disclosure::Initialization)
    ));
}

/// The rail takes one column. A result that wraps beside it must still
/// hover and open as one excerpt in the live transcript.
#[test]
#[serial_test::serial(tty_arbiter)]
fn the_live_reader_keeps_spill_clicks_on_their_actual_rows() {
    let (mut s, _) = screen_with_block(45, 16, 13, 3, &[], (0, 13));
    s.tail
        .extend((0..20).map(|i| format!("T{i:02}").into_bytes()));
    s.tail.extend(
        [
            "▒ a",
            "▲ 70 lines hidden  [/spill open [uljhqv2y]]",
            "▓ z",
            "reply",
        ]
        .map(|s| s.as_bytes().to_vec()),
    );
    s.scrollback.active = true;
    s.read_page(4, 44);
    assert_eq!(s.click_target(10), [9, 10, 11]);
    assert!(s.click_target(12).is_empty());
}
