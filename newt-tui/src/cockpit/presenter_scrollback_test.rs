//! The primary terminal log must survive movement of the reader and
//! repeated changes of size. The editor and scroll bar stay transient.
use super::super::tests::{
    screen_on, screen_with_block, test_chrome, transcript_rows, RealTerminal,
};
use super::*;

#[path = "presenter_terminal_laws.rs"]
mod laws;

fn visible_text(bytes: &[u8]) -> String {
    crate::cockpit::ansi::plain_cells(bytes)
        .into_iter()
        .map(|(c, _)| c)
        .collect()
}

/// Commit through the real session archive. Dragging across a wrapped human
/// prompt must copy only the submitted text, even when starting on its cue.
#[test]
#[serial_test::serial(tty_arbiter)]
fn a_prompt_drag_preserves_the_submitted_text_across_wraps() {
    use crate::completed_spill::CompletedSpillArchive;
    use crate::session_history::Submission;
    let text = "find every worktree recursively. Group them by source | keep  both\n\n  ❯ literal";
    let (mut screen, log) = screen_with_block(35, 24, 21, 3, &[], (0, 21));
    let mut session = Session::new(true);
    let archive = Arc::new(CompletedSpillArchive::default());
    let history = archive.enable_history();
    session.set_history(history.clone());
    session.signal(Signal::Configure {
        sticky: true,
        header: Default::default(),
        percent: 40,
        preview: 0,
        color: newt_core::ColorMode::Dark,
    });
    session.transition(Phase::Ready);
    session.measure(35, 24, 3);
    session.finished_lines();
    assert_eq!(history.prompt(text, || true), Submission::Recorded);
    screen.commit_session(&mut session, "test").unwrap();
    let (_, ys) = screen.on_screen();
    screen.pointer_down(0, ys[0]).unwrap();
    screen.pointer_drag(34, screen.top - 1).unwrap();
    assert_eq!(
        screen.pointer_up().unwrap(),
        pointer_on_screen::Release::Copy(text.into())
    );
    screen.pointer_down(34, screen.top - 1).unwrap();
    screen.pointer_drag(0, ys[0]).unwrap();
    assert!(log.text().contains("\x1b[3G\x1b[7mfind every"));
    assert_eq!(
        screen.pointer_up().unwrap(),
        pointer_on_screen::Release::Copy(text.into())
    );
    for width in [34, 17, 28, 98] {
        screen.read_page(1, width);
        let page = &screen.scrollback.page;
        assert!(visible_text(&page[0].1).starts_with("❯ find"));
        let mut copied = String::new();
        for (i, (_, row, join, _, authored)) in page.iter().enumerate() {
            if i > 0 && *join == Join::Newline {
                copied.push('\n');
            }
            if std::env::var_os("NO_COLOR").is_none()
                && std::env::var("TERM").as_deref() != Ok("dumb")
            {
                assert!(String::from_utf8_lossy(row).contains("48;2;42;44;48"));
            }
            let cells = authored.clone().unwrap();
            copied.extend(
                visible_text(row)
                    .chars()
                    .skip(cells.start)
                    .take(cells.len()),
            );
        }
        assert_eq!(copied, text, "width {width}");
    }
}

#[test]
#[serial_test::serial(tty_arbiter)]
fn prompt_selection_uses_editor_cells_and_preserves_literal_characters() {
    use crate::completed_spill::CompletedSpillArchive;
    use crate::session_history::Submission;
    let (mut screen, _) = screen_with_block(102, 30, 27, 3, &[], (0, 27));
    let mut session = Session::new(true);
    let archive = Arc::new(CompletedSpillArchive::default());
    let history = archive.enable_history();
    session.set_history(history.clone());
    session.signal(Signal::Configure {
        sticky: true,
        header: Default::default(),
        percent: 40,
        preview: 0,
        color: newt_core::ColorMode::Mono,
    });
    session.transition(Phase::Ready);
    session.measure(102, 30, 3);
    session.finished_lines();
    let text = "東 💻 cafe\u{301}\n  > | input  \n\nlast  ";
    assert_eq!(history.prompt(text, || true), Submission::Recorded);
    screen.commit_session(&mut session, "test").unwrap();
    let (_, ys) = screen.on_screen();
    let mut copy = |from, to, end| {
        screen.pointer_down(from, ys[0]).unwrap();
        screen.pointer_drag(to, end).unwrap();
        screen.pointer_up().unwrap()
    };
    use pointer_on_screen::Release::Copy;
    assert_eq!(copy(0, 101, *ys.last().unwrap()), Copy(text.into()));
    assert_eq!(copy(0, 1, ys[0]), pointer_on_screen::Release::Nothing);
    assert_eq!(copy(3, 6, ys[0]), Copy("東 💻".into()));
    assert_eq!(copy(8, 11, ys[0]), Copy("cafe\u{301}".into()));
}

/// A multiplexer may return its scrollbar column on the alternate screen.
/// The first prompt was published there at 103 columns, then displayed on
/// the 102-column primary. Reopening history on every resize copied the
/// last line of the pinned header over the conversation.
#[test]
#[serial_test::serial(tty_arbiter)]
fn a_prompt_that_fits_both_screens_does_not_reopen_the_reader() {
    use crate::completed_spill::CompletedSpillArchive;
    let (mut s, _) = screen_with_block(103, 57, 53, 4, &[], (0, 55));
    let mut session = Session::framed(true);
    let archive = Arc::new(CompletedSpillArchive::default());
    let history = archive.enable_history();
    session.set_history(history.clone());
    session.transition(Phase::Ready);
    session.measure(103, 57, 3);
    session.finished_lines();
    history.prompt(&"worktree ".repeat(27), || true);
    s.commit_session(&mut session, "test").unwrap();
    assert_eq!(s.scrollback.documents[0].original_width, 102);
    assert_eq!(s.tail.len(), 3);
    s.tail.push_back(vec![b'x'; 102]);
    for (cols, reader) in [(103, true), (102, false)] {
        s.cols = cols;
        s.scrollback.active = reader;
        assert!(!s.overflows(45), "short transcript at {cols}");
        assert!(!s.overflows(4), "four rows fit at {cols}");
        assert!(s.overflows(3), "the last row needs history");
    }
    for cols in [101, 104] {
        s.cols = cols;
        assert!(s.overflows(45), "reflow at {cols}");
    }
}

/// #3859. A report can be the first thing that needs the scrollbar.
/// Fit its rules and wide cells to the actual content area on that frame.
#[test]
#[serial_test::serial(tty_arbiter)]
fn the_first_long_report_leaves_room_for_the_rail_only_when_pinned() {
    use crate::completed_spill::CompletedSpillArchive;
    use newt_core::agentic::{ActionOutcome, CompletedSpillRenderer};

    let cell = "東西".repeat(12);
    let body = format!("| {cell} | {cell} | {cell} | {cell} |\n").repeat(21);
    let table = format!("| A | B | C | D |\n|---|---|---|---|\n{body}");
    for (cols, rows, sticky) in [(104, 57, true), (20, 12, true), (104, 57, false)] {
        let (mut screen, _) = screen_with_block(cols, rows, rows - 3, 3, &[], (0, rows - 3));
        let mut session = Session::new(true);
        let archive = Arc::new(CompletedSpillArchive::default());
        session.set_history(archive.enable_history());
        session.signal(Signal::Configure {
            sticky,
            header: Default::default(),
            percent: 40,
            preview: 3,
            color: newt_core::ColorMode::Mono,
        });
        session.transition(Phase::Ready);
        session.measure(cols, rows, 3);
        session.finished_lines();
        assert!(!screen.overflows(rows - 3));
        let call = archive.begin_action(None, "render_report", "").unwrap();
        assert!(call.report(&table, true));
        call.complete(
            ActionOutcome::Returned {
                ok: true,
                execution: None,
                exit_code: None,
            },
            "done",
            None,
        );
        screen.commit_session(&mut session, "test").unwrap();
        let width = usize::from(cols) - usize::from(sticky);
        let rows_in_table = screen
            .tail
            .iter()
            .map(|r| visible_text(r))
            .take_while(|line| !line.starts_with("> OK"));
        let mut chars = 0;
        for line in rows_in_table {
            assert_eq!(newt_core::tty::str_width(&line), width, "{line}");
            chars += line.matches('東').count();
        }
        assert_eq!(chars, 21 * 4 * 12);
        if sticky {
            assert!(screen.overflows(rows - 3));
            screen.read_page(0, width);
            assert_eq!(screen.scrollback.bar.unwrap().area().x, cols - 1);
            assert!(screen.scrollback.page.iter().all(|r| r.2 == Join::Newline));
        }
    }
}

#[test]
#[serial_test::serial(tty_arbiter)]
fn page_up_refits_whole_documents_and_preserves_issue_targets_until_expiry() {
    use crate::cockpit::documents::Published;
    use crate::session_history::Document;
    let (mut screen, _) = screen_with_block(104, 24, 21, 3, &[], (0, 21));
    let url = "https://github.com/owner/repo/issues/1761";
    let body = format!(
        "| Issue | Subject |\n| --- | --- |\n| [#1761]({url}) | The grouped results should stay aligned inside the available width without breaking any words at the edge of a column. |"
    );
    let source = Document {
        source: body.into(),
        color: true,
        reply: false,
    };
    let mut rows = Vec::new();
    let document = Published::with_links(source.clone(), 103, &mut rows, true);
    screen.scrollback.documents.push_back(document);
    screen.tail.extend(rows.into_iter().map(String::into_bytes));
    screen
        .tail
        .extend((0..30).map(|i| format!("later {i}").into_bytes()));
    let original = screen.tail.clone();
    screen.read_page(1, 103);
    assert_eq!(screen.scrollback.page.last().unwrap().1, b"later 29");
    screen.scrollback.seek(0);
    for width in [103, 49, 180, 103] {
        screen.read_page(1, width);
        let page = &screen.scrollback.page;
        let row = page
            .iter()
            .find(|p| visible_text(&p.1).contains("#1761"))
            .unwrap();
        let link = crate::terminal_hyperlink::render_link_osc8("#1761", url);
        assert!(std::str::from_utf8(&row.1).unwrap().contains(&link));
        let table = page
            .iter()
            .map(|p| visible_text(&p.1))
            .take_while(|r| !r.starts_with("later"))
            .collect::<Vec<_>>();
        assert!(table.last().unwrap().ends_with('┘'), "{table:?}");
        assert!(table
            .iter()
            .all(|r| !r.contains("github.com") && newt_core::tty::str_width(r) <= width));
        assert_eq!(table.len() == 5, width == 180, "{table:?}");
        assert_eq!(screen.tail, original);
    }
    let mut plain = Vec::new();
    Published::with_links(source, 180, &mut plain, false);
    assert!(plain.join("\n").contains(url));
    screen.tail.resize(TAIL_ROWS + 1, vec![]);
    screen.trim_tail();
    assert!(screen.scrollback.documents.is_empty());
}

#[test]
#[serial_test::serial(tty_arbiter)]
fn assistant_paragraph_reflows_from_source_and_has_just_one_marker() {
    use crate::completed_spill::CompletedSpillArchive;
    let (mut screen, _) = screen_with_block(44, 24, 21, 3, &[], (0, 21));
    let mut session = Session::new(true);
    let archive = Arc::new(CompletedSpillArchive::with_limits(8, 32768, 8192));
    session.set_history(archive.enable_history());
    session.transition(Phase::Ready);
    session.measure(44, 24, 3);
    session.finished_lines();
    let prose =
        "Grouped results should wrap between words even when the terminal becomes much narrower.";
    assert!(archive.reply(prose, true));
    screen.commit_session(&mut session, "test").unwrap();
    assert!(session.finished_lines().is_empty());
    for width in [43, 24, 140, 32, 140] {
        screen.read_page(1, width);
        let lines = screen
            .scrollback
            .page
            .iter()
            .map(|r| visible_text(&r.1))
            .collect::<Vec<_>>();
        assert_eq!(
            lines.join(" "),
            format!("{}{prose}", newt_core::agentic::REPLY_MARKER)
        );
        assert_eq!(lines.len() == 1, width == 140);
    }
}

#[test]
#[serial_test::serial(tty_arbiter)]
fn a_reflowed_report_opens_only_from_its_marker() {
    use crate::completed_spill::CompletedSpillArchive;
    let (mut s, _) = screen_with_block(104, 24, 21, 3, &[], (0, 21));
    let mut session = Session::new(true);
    let archive = Arc::new(CompletedSpillArchive::with_limits(8, 32768, 8192));
    session.set_history(archive.enable_history());
    session.transition(Phase::Ready);
    session.measure(104, 24, 3);
    session.finished_lines();
    let reply =
        "▸ Observed · 12 lines hidden  [F4 unfolds · /spill open [uljhqv2y]]\n\nExplanation";
    assert!(archive.reply(reply, true));
    s.commit_session(&mut session, "test").unwrap();
    let first = s.top - s.tail.len() as u16;
    assert_eq!(s.click_target(first), [first], "short transcript");
    assert!(s.click_target(s.top - 1).is_empty());
    s.scrollback.active = true;
    for width in [103, 36, 24, 103] {
        s.read_page(1, width);
        let page = &s.scrollback.page;
        let end = page
            .iter()
            .position(|r| visible_text(&r.1).contains("]]"))
            .unwrap();
        let expected: Vec<_> = page[..=end].iter().map(|r| r.0).collect();
        for row in &page[..=end] {
            assert_eq!(s.click_target(row.0), expected, "width {width}");
        }
        assert!(page[end + 1..]
            .iter()
            .all(|r| s.click_target(r.0).is_empty()));
        assert!(visible_text(&page.last().unwrap().1).contains("Explanation"));
    }
}

/// #3858: the command preview borrows three rows for a frame. A terminal
/// can show every write, including an erase between two completed draws.
#[test]
#[serial_test::serial(tty_arbiter)]
fn changing_activity_height_never_flushes_a_blank_screen() {
    let (mut screen, log) = screen_with_block(104, 57, 53, 4, &[], (0, 54));
    let editor = MountedEditor::new(crate::rich_input::Edit::Emacs, None, Vec::new(), "draft");
    for editor_rows in [6, 3] {
        let before = log.text().len();
        screen.fit_inspection(104, 57, editor_rows, 1).unwrap();
        assert_eq!(log.text().len(), before, "cleared the pane before drawing");
        screen.draw(&editor, test_chrome(), false, None).unwrap();
        let output = log.text();
        let frame = &output[before..];
        assert!(frame.starts_with("\x1b[?2026h"));
        assert!(frame.contains("draft"), "{frame:?}");
        assert_eq!(frame.matches("\x1b[?2026l").count(), 1);
    }
}

/// #2049: a stale physical width left a single letter on the next line.
#[test]
#[serial_test::serial(tty_arbiter)]
fn history_wraps_prose_between_words_and_keeps_long_tokens() {
    let (mut s, _) = screen_with_block(18, 16, 13, 3, &[], (0, 13));
    s.tail
        .push_back(b"the broker neither asks nor explains".to_vec());
    s.tail.push_back(b"ABCDEFGHIJKLMNOPQRSTUVWXYZ".to_vec());
    s.read_page(1, 16);
    let text: Vec<_> = s
        .scrollback
        .page
        .iter()
        .map(|p| std::str::from_utf8(&p.1).unwrap().trim())
        .collect();
    assert_eq!(
        text,
        [
            "the broker",
            "neither asks nor",
            "explains",
            "ABCDEFGHIJKLMNOP",
            "QRSTUVWXYZ"
        ]
    );
}

#[test]
#[serial_test::serial(tty_arbiter)]
fn a_margin_space_survives_copy_even_when_the_next_word_fills_the_line() {
    let (mut s, _) = screen_with_block(10, 16, 13, 3, &[], (0, 13));
    s.tail.push_back(b"one two three".to_vec());
    s.read_page(1, 7);
    assert_eq!(s.scrollback.page.len(), 2);
    let line = &s.scrollback.page[1];
    assert_eq!(line.2, Join::Space);
    assert_eq!(line.1, b"three");
}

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

/// A hosted review lends only the rows above its top to history.
#[test]
#[serial_test::serial(tty_arbiter)]
fn the_history_rail_can_move_while_the_decision_keeps_its_keys_and_rows() {
    use crossterm::event::{KeyEvent, MouseEvent};
    let (mut s, log) = screen_with_block(80, 24, 21, 3, &[], (0, 21));
    s.tail
        .extend((1..=32).map(|n| format!("T{n:02}").into_bytes()));
    s.scrollback.active = true;
    s.scrollback.lent = 12;
    s.read_page(2, 79);
    let wheel = |row| {
        Event::Mouse(MouseEvent {
            column: 10,
            row,
            kind: MouseEventKind::ScrollUp,
            modifiers: KeyModifiers::NONE,
        })
    };
    let page = |modifiers| Event::Key(KeyEvent::new(KeyCode::PageDown, modifiers));
    assert!(!s.review_scroll(&wheel(9)).unwrap());
    assert!(!s.review_scroll(&wheel(1)).unwrap());
    assert!(!s.review_scroll(&page(KeyModifiers::NONE)).unwrap());
    assert!(s.review_scroll(&wheel(8)).unwrap());
    assert_eq!(s.scrollback.page.last().unwrap().1, b"T31");
    assert!(log.text().contains("T31"));
    let mut down = wheel(8);
    if let Event::Mouse(m) = &mut down {
        m.kind = MouseEventKind::ScrollDown;
    }
    assert!(s.review_scroll(&down).unwrap());
    assert_eq!(s.scrollback.page.last().unwrap().1, b"T32");
    assert!(s.review_scroll(&wheel(8)).unwrap());
    assert!(!log.text().contains("\x1b[10;1H"), "overwrote the decision");
    assert!(s.review_scroll(&page(KeyModifiers::SHIFT)).unwrap());
    assert_eq!(s.scrollback.page.last().unwrap().1, b"T32");
    assert!(!s.scrollback.reading());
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
    grow_before_first_prompt();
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
    // A separator exactly past the 56-column reader margin has no cell.
    // A drag across the two painted lines must still copy it.
    expected[51] = format!("T51 {} three", "x".repeat(52));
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
            if cols == 57 && !beginning {
                let y = screen.scrollback.page.last().unwrap().0;
                screen.pointer_down(0, y - 1).unwrap();
                screen.pointer_drag(4, y).unwrap();
                assert_eq!(
                    screen.pointer_up().unwrap(),
                    pointer_on_screen::Release::Copy(expected[51].clone())
                );
            }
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

/// Ground the empty primary resize in tmux. While the ready screen owns
/// the alternate buffer a grow can pull shell rows back under the banner.
fn grow_before_first_prompt() {
    let Some(term) = RealTerminal::open() else {
        return;
    };
    let mut s = screen_on((term.tty(), term.tty()), 80, 24, 0, 24, &[], (0, 0));
    s.anchor_footer = true;
    s.can_query_cursor = false;
    let before = "shell\r\n".repeat(32);
    write!(term.tty(), "{before}{}", "\r\n".repeat(23)).unwrap();
    assert_eq!(
        term.history(|_| true)
            .iter()
            .filter(|r| *r == "shell")
            .count(),
        32
    );
    s.relayout(3, 0).unwrap();
    s.inspect_on(3, 0).unwrap();
    term.tmux(&["resize-window", "-x", "81", "-y", "41"]);
    s.resize(81, 41, 3, 0, None).unwrap();
    s.primary().unwrap();
    // A host can temporarily give the reader its scrollbar column.
    // The first primary frame must still fit when the host takes it back.
    assert_eq!((s.cols, s.rows), (80, 41));
    assert_eq!(s.primary_growth(), None, "wait for the first paint");
    let editor = MountedEditor::new(crate::rich_input::Edit::Emacs, Some(0), Vec::new(), "");
    s.draw(&editor, test_chrome(), false, None).unwrap();
    let width = s
        .primary_growth()
        .expect("a real grow remains after repaint");
    assert_eq!(width, 81);
    assert_eq!(s.primary_growth(), None, "one recheck only");
    s.resize(width, 41, 3, 0, Some(s.top)).unwrap();
    s.insert_rows(vec![b"first prompt".to_vec()]).unwrap();
    let shown = term.screen(|page| page.iter().any(|l| l == "first prompt"));
    assert_eq!(shown[37], "first prompt", "{shown:?}");
    assert!(!shown.iter().any(|l| l == "shell"), "{shown:?}");
    s.shutdown(b"done").unwrap();
    let all = term.history(|page| page.iter().any(|l| l == "done"));
    assert_eq!(&all[..32], vec!["shell"; 32], "{all:?}");
    assert_eq!(&all[32..34], ["first prompt", "done"], "{all:?}");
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

/// A dialog used to take the bottom rows of the screen, over the prompt
/// and, when tall, over the header. Hosted in the frame it borrows the foot
/// of the transcript window instead: the page ends above it, a short
/// transcript stays beside it, and the rows come back when it closes.
#[test]
#[serial_test::serial(tty_arbiter)]
fn a_hosted_dialog_borrows_the_foot_of_the_transcript_window() {
    let (mut s, _) = screen_with_block(22, 12, 9, 3, &[], (0, 9));
    s.tail
        .extend((0..20).map(|i| format!("T{i:02}").into_bytes()));
    let page = |s: &mut Screen<_>, lent| {
        s.scrollback.lent = lent;
        s.scrollback.invalidate();
        s.read_page(2, 21);
        let rows = s.scrollback.page.iter();
        rows.map(|(y, row, ..)| (*y, visible_text(row)))
            .collect::<Vec<_>>()
    };
    let rows = |from: u16, texts: &[&str]| -> Vec<(u16, String)> {
        (from..).zip(texts.iter().map(|t| t.to_string())).collect()
    };
    assert_eq!(page(&mut s, 4), rows(2, &["T17", "T18", "T19"]));
    assert_eq!(s.scrollback.bar.unwrap().area().height, 3);
    // The whole window lent: nothing is read into rows the dialog holds.
    assert_eq!(page(&mut s, 7), []);
    assert_eq!(page(&mut s, 0).last(), Some(&(8, "T19".into())));
    s.tail.truncate(2);
    assert_eq!(page(&mut s, 4), rows(3, &["T00", "T01"]));
    assert_eq!(page(&mut s, 0), rows(2, &["T00", "T01"]));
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

/// Read an actual retained occurrence, including a real diff prefix. The
/// reader owns its transient rows. Native history keeps only the receipt.
#[test]
#[serial_test::serial(tty_arbiter)]
fn a_detail_opens_in_place_and_copy_ignores_wrapping_and_gutters() {
    use crate::completed_spill::CompletedSpillArchive;
    use newt_core::agentic::{ActionOutcome, CompletedSpillRenderer};
    let (mut s, _) = screen_with_block(80, 40, 37, 3, &[], (0, 37));
    let mut session = Session::new(true);
    let archive = Arc::new(CompletedSpillArchive::default());
    session.set_history(archive.enable_history());
    session.signal(Signal::Configure {
        sticky: true,
        header: Default::default(),
        percent: 40,
        preview: 3,
        color: newt_core::ColorMode::Dark,
    });
    session.capture(&[b"startup ready".to_vec()]);
    session.transition(Phase::Ready);
    session.measure(80, 40, 3);
    let cmd = "cd work\nprintf 'one two' | sort";
    let output = "  +chore/add-uv-lock\n\n  | real pipe\nuser branch";
    archive
        .begin_action(None, "run_command", cmd)
        .unwrap()
        .complete(
            ActionOutcome::Returned {
                ok: true,
                execution: None,
                exit_code: Some(0),
            },
            output,
            None,
        );
    s.commit_session(&mut session, "fixture").unwrap();
    let before = s.tail.clone();
    let start = session.top_rows();
    s.scrollback.active = true;
    s.read_page(start, 79);
    let y = s.scrollback.targets.last().unwrap().0;
    s.toggle_history(&session, s.history_target(y).unwrap());
    assert!(
        s.scrollback.reading(),
        "mouse disclosure must stay in the reader"
    );
    for width in [79, 15, 48] {
        s.read_page(start, width);
        let page = &s.scrollback.page;
        let mut copied = String::new();
        for (_, bytes, join, _, cells) in page {
            let Some(cells) = cells else { continue };
            let text = visible_text(bytes);
            assert!(text.starts_with("  "), "{text:?}");
            if !copied.is_empty() && *join == Join::Newline {
                copied.push('\n');
            }
            copied.extend(text.chars().skip(cells.start).take(cells.len()));
        }
        assert_eq!(copied, format!("{cmd}\n{output}"), "{width}");
        assert!(page
            .iter()
            .any(|p| visible_text(&p.1).starts_with("▼ OK Ran")));
        assert_eq!(session.top_rows(), start);
        assert!(!session.inspecting());
        assert_eq!(s.tail, before);
    }
    // The same fold locality law applies to inline history as to approvals.
    let first = s.history_target(start).unwrap();
    s.toggle_history(&session, first);
    s.read_page(start, 79);
    let both: Vec<_> = s
        .scrollback
        .page
        .iter()
        .map(|p| visible_text(&p.1))
        .collect();
    assert!(both.iter().any(|s| s.trim() == "startup ready"), "{both:?}");
    assert!(both.iter().any(|s| s.trim() == "user branch"), "{both:?}");
    s.toggle_history(&session, first);
    s.read_page(start, 79);
    assert!(s
        .scrollback
        .page
        .iter()
        .any(|p| visible_text(&p.1).trim() == "user branch"));
    s.toggle_history(&session, s.history_target(y).unwrap());
    s.read_page(start, 79);
    assert!(!s.scrollback.reading());
    assert!(!s.scrollback.page.iter().any(|p| p.4.is_some()));
    s.toggle_history(&session, s.history_target(start).unwrap());
    s.read_page(start, 79);
    assert!(s
        .scrollback
        .page
        .iter()
        .any(|p| visible_text(&p.1).trim() == "startup ready"));
    assert_eq!(s.tail, before);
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
    assert_eq!(s.scrollback.page[2].2, Join::Adjacent);
    assert!(s.history_target(1).is_none());
    assert!(s.history_target(4).is_none());
    assert!(matches!(
        s.history_target(5).and_then(|at| s.entry(at)),
        Some(Disclosure::Initialization)
    ));
    s.read_page(1, 24);
    assert!(matches!(
        s.history_target(4).and_then(|at| s.entry(at)),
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

/// A visible historical marker belongs to the page being read, even
/// when the primary screen holds a different, newer result.
#[test]
#[serial_test::serial(tty_arbiter)]
fn scrolled_spill_keeps_a_click_target_across_wraps() {
    let (mut s, _) = screen_with_block(38, 16, 13, 3, &[], (0, 13));
    s.scrollback.older.extend([
        b"intro".to_vec(),
        "▲ 1 line hidden  [F4 unfolds · /spill open [uljhqv2y]]"
            .as_bytes()
            .to_vec(),
        b"next row".to_vec(),
    ]);
    s.tail_base = 3;
    s.tail
        .extend((0..20).map(|i| format!("T{i:02}").into_bytes()));
    s.tail.push_back(
        "▲ 5 lines hidden  [/spill open [abcd2345]]"
            .as_bytes()
            .to_vec(),
    );
    s.scrollback.active = true;
    s.read_page(4, 37);
    s.scrollback.seek(0);
    s.read_page(4, 37);
    assert_eq!(s.click_target(5), [5, 6]);
    assert_eq!(s.click_target(6), [5, 6]);
    assert!(s.click_target(4).is_empty());
    assert!(s.click_target(7).is_empty());
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 07:54 EST | Date: 2026-12-26
