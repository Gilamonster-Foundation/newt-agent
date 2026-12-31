//! #3792. Ground the keyboard route and single scrollback handoff in a
//! disposable real terminal. Ground the history selection and wheel tests
//! in the actual viewport. No clipboard writes or commands are performed.
use super::*;
use crate::cockpit::test_tty::{modes_equal, termios_of, TestTty};
use crate::completed_spill::CompletedSpillArchive;
use newt_core::agentic::{ActionOutcome, CompletedSpillRenderer, LiveOutputStream};

/// #3806. Docked keeps the same subject, plan, draft and status while
/// tools stream into history and an earlier result is being inspected.
#[test]
#[ignore = "real-PTY acceptance tier; weekly, release, and scoped PTY CI only"]
fn rich_actions_hold_the_draft_and_commit_once() {
    crate::interaction_view_pty_test::drive_cockpit_case("rich_actions");
}

pub(crate) fn rich_actions_case() {
    use newt_core::StepLedger;

    let tty = TestTty::for_session();
    let before = termios_of(0);
    let mut presenter = Presenter::open(RichSurface::new(None).unwrap()).unwrap();
    presenter.begin_session(false).unwrap();
    presenter.capture_mouse(true).unwrap();
    assert_eq!((presenter.screen.cols, presenter.screen.rows), (80, 24));
    presenter
        .handle_request(SurfaceRequest::Startup(Signal::Configure {
            sticky: false,
            header: Default::default(),
            percent: 40,
            preview: 3,
            color: newt_core::ColorMode::Never,
        }))
        .unwrap();
    presenter
        .handle_request(SurfaceRequest::SetRuntimeContext(
            crate::session_view::SessionView::new(
                "fixture-model",
                "",
                Some((128, Some(1024))),
                "Investigate build",
            ),
        ))
        .unwrap();
    let ledger = Arc::new(newt_core::SessionStepLedger::default());
    ledger.set_plan(&["Build".into(), "Verify".into()]);
    presenter
        .handle_request(SurfaceRequest::Startup(Signal::Plan(
            crate::cockpit::session::plan::reader(ledger.clone()),
        )))
        .unwrap();
    let archive = Arc::new(CompletedSpillArchive::default());
    presenter
        .handle_request(SurfaceRequest::SetSpillArchive(archive.clone()))
        .unwrap();
    presenter
        .handle_request(SurfaceRequest::Startup(Signal::Finish(Phase::Ready)))
        .unwrap();
    presenter.draw().unwrap();
    tty.type_bytes(b"keep draft\x1b[D\x1b[D\x1b[D\x1b[D\x1b[D");
    presenter.poll_keys().unwrap();
    assert_eq!(presenter.editor.draft(), "keep draft");

    let first = archive
        .begin_action(None, "run_command", "cargo test")
        .unwrap();
    let retry = archive
        .begin_action(None, "run_command", "cargo test")
        .unwrap();
    let result = |code| ActionOutcome::Returned {
        ok: code == 0,
        execution: None,
        exit_code: Some(code),
    };
    first.complete(result(101), &"an earlier failure\n".repeat(28), None);
    retry.start(2);
    let write_progress = |bytes: &[u8]| retry.write(2, LiveOutputStream::Stdout, bytes);
    write_progress(b"retry in progress\n");
    // Ratatui can skip blanks with cursor motion. Inspect the completed
    // terminal grid rather than searching the encoded updates for prose.
    let paint = |p: &mut Presenter| {
        let from = tty.painted().len();
        p.draw().unwrap();
        // A prior redraw can still be in the pty when we record the
        // offset. Wait for this frame's own marker before reading the grid.
        const FRAME: &str = "\x1b[0m\x1b[0m\x1b[0m\x1b[0m";
        p.screen.tty.write_all(FRAME.as_bytes()).unwrap();
        assert!(tty.wait_for_painted_after(from, FRAME, Duration::from_secs(2)));
        crate::interaction_view_pty_test::erasing_grid(&tty.painted(), 24).join("\n")
    };
    let live = paint(&mut presenter);
    assert!(live.contains("retry in progress"), "{live}");
    let check_footer = |grid: &str, plan: &str, draft: &str| {
        assert!(grid.contains(plan), "{grid}");
        assert!(grid.contains("[Investigate build]"), "{grid}");
        assert!(grid.contains(draft), "{grid}");
        assert!(grid.find(plan) < grid.find("[Investigate build]"), "{grid}");
        assert!(
            grid.find("[Investigate build]") < grid.find(draft),
            "{grid}"
        );
        assert!(
            grid.lines().last().unwrap().contains("fixture-model"),
            "{grid}"
        );
    };
    check_footer(&live, "▼ Plan 0/2", "❯ keep draft");
    tty.type_bytes(b"\x1b[18~\x1b[D\x1b");
    presenter.poll_keys().unwrap();
    ledger.advance();
    write_progress(b"verifying results\n");
    let folded = paint(&mut presenter);
    check_footer(&folded, "▶ Plan 1/2", "❯ keep draft");
    assert!(folded.contains("verifying results"), "{folded}");
    tty.type_bytes(b"\x1b[17~\x1b[Z\x1b[C");
    presenter.poll_keys().unwrap();
    let old = paint(&mut presenter);
    assert!(old.contains("an earlier failure"), "{old}");
    let row = old
        .lines()
        .position(|r| r.contains("an earlier failure"))
        .unwrap() as u16;
    presenter.screen.pointer_down(0, row).unwrap();
    presenter.screen.pointer_drag(79, row + 1).unwrap();
    assert_eq!(
        presenter.screen.pointer_up().unwrap(),
        pointer_on_screen::Release::Copy("an earlier failure\nan earlier failure".into()),
        "{old}"
    );
    tty.type_bytes(b"\x1b[6~\r \x1b[200~do not submit\x1b[201~");
    presenter.poll_keys().unwrap();
    assert_eq!(presenter.editor.draft(), "keep draft");
    assert_eq!(presenter.queued.len(), 0);
    // An approval borrows the same terminal while we are away from
    // the draft. Its reply belongs to that question alone.
    {
        let window = newt_core::tty::Terminal::suspend_for_prompt_to(
            presenter.screen.tty.try_clone().unwrap(),
            newt_core::tty::TerminalTaker::PermissionAuthorization,
        );
        window.ask("Allow fixture? [y/N] ").unwrap();
        tty.type_bytes(b"n\n");
        presenter.poll_keys().unwrap();
        assert_eq!(window.read_line().unwrap().trim_end(), "n");
    }
    assert!(presenter.session.as_ref().unwrap().inspecting());
    assert_eq!(presenter.editor.draft(), "keep draft");
    assert_eq!(presenter.queued.len(), 0);
    retry.complete(result(0), "42 passed", None);
    presenter.show(b"assistant reply\r\n").unwrap();
    presenter.show(b"another reply\r\n").unwrap();
    presenter.draw().unwrap();
    assert!(presenter.session.as_ref().unwrap().inspecting());
    tty.type_bytes(b"\x1b[F\x1b");
    presenter.poll_keys().unwrap();
    assert!(!presenter.session.as_ref().unwrap().inspecting());
    tty.type_bytes(b"this ");
    presenter.poll_keys().unwrap();
    assert_eq!(presenter.editor.draft(), "keep this draft");
    check_footer(&paint(&mut presenter), "▶ Plan 1/2", "❯ keep this draft");
    assert_eq!(presenter.screen.viewport_rect().bottom(), 24);
    let transcript = presenter
        .screen
        .tail
        .iter()
        .map(|row| String::from_utf8_lossy(row))
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(
        transcript.matches("Ran cargo test").count(),
        2,
        "{transcript}"
    );
    assert_eq!(transcript.matches("exit 101").count(), 1);
    assert!(transcript.find("exit 101").unwrap() < transcript.find("OK Ran").unwrap());
    assert!(transcript.find("OK Ran").unwrap() < transcript.find("assistant reply").unwrap());
    assert!(!transcript.contains("an earlier failure") && !transcript.contains("42 passed"));
    assert_eq!(transcript.matches("assistant reply").count(), 1);
    assert_eq!(transcript.matches("another reply").count(), 1);
    assert!(!transcript.contains("Investigate build"));
    assert!(!transcript.contains("keep this draft"));

    // #3860. Once a report takes the action channel, there may be no
    // subsequent PTY line to wake the transcript until the model replies.
    let report = archive
        .begin_action(None, "render_report", "Status")
        .unwrap();
    assert!(report.report("Report ready\n\n| A | B |\n|---|---|\n| 1 | 2 |", true));
    report.complete(result(0), "done", None);
    presenter.draw().unwrap();
    let rows = &presenter.screen.tail;
    assert!(rows
        .iter()
        .any(|row| String::from_utf8_lossy(row).contains("Report ready")));
    assert_eq!(rows.back().unwrap(), "▶ OK render_report".as_bytes());
    presenter.show(b"next reply\r\n").unwrap();
    presenter.draw().unwrap();
    assert_eq!(
        presenter
            .screen
            .tail
            .iter()
            .filter(|r| *r == "▶ OK render_report".as_bytes())
            .count(),
        1
    );
    assert_eq!(presenter.editor.draft(), "keep this draft");

    // Ground the plan history handoff with no subsequent model output.
    // The last check must free the draft area and publish the fold once.
    ledger.advance();
    presenter.draw().unwrap();
    let completed = paint(&mut presenter);
    assert!(completed.contains("▶ Completed plan (2/2)"), "{completed}");
    assert!(!completed.contains("Plan 2/2") && !completed.contains("[x] Verify"));
    assert_eq!(presenter.session.as_ref().unwrap().plan_rows(), 0);
    assert_eq!(presenter.editor.draft(), "keep this draft");
    assert_eq!(
        presenter
            .screen
            .tail
            .iter()
            .filter(|r| *r == "▶ Completed plan (2/2)".as_bytes())
            .count(),
        1
    );

    // A tall paste is inserted at the restored cursor. Resize on each
    // side of the Docked minimum without accepting or repainting it as history.
    let paste = (1..=200).map(|i| format!("line {i}\n")).collect::<String>();
    presenter.on_event(Event::Paste(paste.clone())).unwrap();
    let expected = format!("keep this {paste}draft");
    // Resizing moves rows from the visible tail into the reader cache
    // or under the footer. Check their identity and order across all three.
    let rows = |p: &Presenter| {
        p.screen
            .scrollback
            .older
            .iter()
            .chain(&p.screen.tail)
            .chain(&p.screen.covered)
            .cloned()
            .collect::<Vec<_>>()
    };
    let retained = rows(&presenter);
    for size in [(11, 4), (12, 5), (80, 24)] {
        super::prompt_acceptance::resize(&mut presenter, size.0, size.1);
        assert_eq!(presenter.editor.draft(), expected);
        assert_eq!(rows(&presenter), retained);
        assert_eq!(presenter.queued.len(), 0);
    }
    let tall = paint(&mut presenter);
    assert!(tall.contains("line 200"), "{tall}");
    assert!(
        tall.lines().last().unwrap().contains("fixture-model"),
        "{tall}"
    );
    presenter.finish().unwrap();
    assert!(modes_equal(&before, &termios_of(0)));
}

/// Ground the inline fold, wheel direction and clipboard laws in a pinned
/// PTY with tracked mouse reporting and the actual source coordinates.
#[test]
#[ignore = "real-PTY acceptance tier; weekly, release, and scoped PTY CI only"]
fn inline_history_keeps_the_banner_and_scroll_direction() {
    crate::interaction_view_pty_test::drive_cockpit_case("inline_history");
}

pub(crate) fn inline_history_case() {
    let tty = TestTty::for_session();
    let before = termios_of(0);
    let mut presenter = Presenter::open(RichSurface::new(None).unwrap()).unwrap();
    presenter.begin_session(false).unwrap();
    presenter.capture_mouse(true).unwrap();
    presenter
        .handle_request(SurfaceRequest::Startup(Signal::Configure {
            sticky: true,
            header: Default::default(),
            percent: 40,
            preview: 3,
            color: newt_core::ColorMode::Dark,
        }))
        .unwrap();
    let archive = Arc::new(CompletedSpillArchive::default());
    presenter
        .handle_request(SurfaceRequest::SetSpillArchive(archive.clone()))
        .unwrap();
    presenter
        .handle_request(SurfaceRequest::Startup(Signal::Finish(Phase::Ready)))
        .unwrap();
    presenter.draw().unwrap();
    let first = archive
        .begin_action(None, "run_command", "cargo test")
        .unwrap();
    first.complete(
        ActionOutcome::Returned {
            ok: false,
            execution: None,
            exit_code: Some(101),
        },
        &"an earlier failure\n".repeat(28),
        None,
    );
    presenter.show(b"assistant reply\r\n").unwrap();
    presenter.draw().unwrap();
    let height = presenter.session.as_ref().unwrap().top_rows();
    assert!(height > 1);
    // The small grid emulator has no alternate-screen stack. Use the
    // primary receipt's real terminal coordinates before clicking.
    let (first, rows) = presenter.screen.on_screen();
    let y = presenter
        .screen
        .tail
        .range(first..)
        .zip(rows)
        .find(|(r, _)| String::from_utf8_lossy(r).contains("exit 101"))
        .unwrap()
        .1
        + 1;
    tty.type_bytes(format!("\x1b[<0;2;{y}M\x1b[<0;2;{y}m").as_bytes());
    presenter.poll_keys().unwrap();
    presenter.draw().unwrap();
    let session = presenter.session.as_ref().unwrap();
    assert_eq!(session.top_rows(), height);
    assert!(!session.inspecting());
    let lines = &presenter.screen.scrollback.page;
    let row = lines
        .iter()
        .find(|p| String::from_utf8_lossy(&p.1).contains("an earlier failure"))
        .unwrap()
        .0;
    let wheel = |p: &mut Presenter, code| {
        tty.type_bytes(format!("\x1b[<{code};2;{}M", row + 1).as_bytes());
        p.poll_keys().unwrap();
        p.draw().unwrap();
        p.screen
            .scrollback
            .page
            .iter()
            .find(|p| String::from_utf8_lossy(&p.1).contains("an earlier failure"))
            .unwrap()
            .0
    };
    assert_eq!(wheel(&mut presenter, 65), row - 1);
    assert_eq!(wheel(&mut presenter, 64), row);
    presenter.screen.pointer_down(0, row).unwrap();
    presenter.screen.pointer_drag(79, row + 1).unwrap();
    assert_eq!(
        presenter.screen.pointer_up().unwrap(),
        pointer_on_screen::Release::Copy("an earlier failure\nan earlier failure".into())
    );
    presenter.screen.scrollback.close();
    presenter.draw().unwrap();
    // Ground the reader hit test with a real SGR click. A newer archive
    // entry must not replace the selected one, even past the live tail.
    let old = archive.retain("ARCHIVED_RESULT\n").unwrap().tail();
    archive.retain("A_DIFFERENT_RESULT\n").unwrap();
    let marker = format!("▲ 1 line hidden  [F4 unfolds · /spill open [{old}]]");
    presenter
        .screen
        .insert_rows(vec![marker.into_bytes()])
        .unwrap();
    presenter
        .screen
        .insert_rows(vec![b"later".to_vec(); 80])
        .unwrap();
    presenter.draw().unwrap();
    tty.type_bytes(b"keep draft\x1b[5~\x1b[H");
    presenter.poll_keys().unwrap();
    presenter.draw().unwrap();
    let marker_row = |p: &Presenter| {
        p.screen
            .scrollback
            .page
            .iter()
            .find(|r| String::from_utf8_lossy(&r.1).contains(&old))
            .expect("the historical spill is in view")
            .0
            + 1
    };
    let y = marker_row(&presenter);
    let close = tty.type_when_painted("ARCHIVED_RESULT", b"\x1b");
    tty.type_bytes(format!("\x1b[<0;36;{y}M\x1b[<0;36;{y}m").as_bytes());
    presenter.poll_keys().unwrap();
    assert!(
        close.join().unwrap(),
        "click did not open the retained spill"
    );
    presenter.draw().unwrap();
    assert_eq!(marker_row(&presenter), y, "lost the reader's position");
    let before_key = tty.settled().len();
    tty.type_bytes(b"\x1bOS\x1b");
    presenter.poll_keys().unwrap();
    presenter.draw().unwrap();
    assert!(tty.settled()[before_key..].contains("ARCHIVED_RESULT"));
    assert_eq!(marker_row(&presenter), y, "F4 lost the reader's position");
    tty.type_bytes(b"\x1b[6~\x1b[6~");
    presenter.poll_keys().unwrap();
    presenter.draw().unwrap();
    assert!(presenter.screen.scrollback.reading());
    let first_row = presenter.screen.scrollback.page[0].3;
    assert!(presenter
        .screen
        .scrollback
        .page
        .iter()
        .all(|r| !String::from_utf8_lossy(&r.1).contains(&old)));
    tty.type_bytes(b"\x1bOS");
    presenter.poll_keys().unwrap();
    presenter.draw().unwrap();
    assert!(
        presenter.screen.scrollback.reading(),
        "F4 on a page without a spill must not jump to the end"
    );
    assert_eq!(presenter.screen.scrollback.page[0].3, first_row);
    assert_eq!(presenter.editor.draft(), "keep draft");
    presenter.finish().unwrap();
    assert!(modes_equal(&before, &termios_of(0)));
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 21:06 EST | Date: 2026-12-27
