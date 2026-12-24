//! The existing disposable child supplies fd 0 and fd 1 on a real PTY.
//! Ground the unit tests' disabled gate, reflow and one-way scrollback.
use super::*;
use crate::cockpit::test_tty::TestTty;

/// #3793. Ground the startup gate across MCP turn cleanup and real paste bytes.
#[test]
#[ignore = "real-PTY acceptance tier; weekly, release, and scoped PTY CI only"]
fn rich_startup_keeps_input_disabled_through_resize() {
    crate::interaction_view_pty_test::drive_cockpit_case("rich_startup");
}

pub(crate) fn rich_startup_case() {
    let tty = TestTty::for_session();
    let mut presenter = Presenter::open(RichSurface::new(None).unwrap()).unwrap();
    presenter.begin_session(false).unwrap();
    assert_eq!((presenter.screen.cols, presenter.screen.rows), (80, 24));
    assert!(tty.wait_for_painted_after(0, "disabled", Duration::from_secs(2)));
    assert_eq!(presenter.screen.viewport_rect().bottom(), 24);
    // MCP borrows the turn interrupt flag before the first ReadLine.
    presenter
        .handle_request(SurfaceRequest::TurnStarted {
            cancel: Arc::new(AtomicBool::new(false)),
        })
        .unwrap();
    presenter.show(b"Connecting MCP servers\r\n").unwrap();
    presenter.handle_request(SurfaceRequest::TurnEnded).unwrap();
    assert!(presenter.turn.is_none());
    assert!(presenter.session.as_ref().unwrap().starting());
    tty.type_bytes(b"early\r\x1b[200~not a prompt\x1b[201~\r");
    presenter.poll_keys().unwrap();
    for n in 0..60 {
        presenter
            .show(format!("loading stage {n}\r\n").as_bytes())
            .unwrap();
    }
    presenter.draw().unwrap();
    // #3793. The normal scroller stays on the primary screen. Only a
    // deliberate inspection can isolate live rows from terminal reflow.
    assert!(!tty.painted().contains("\x1b[?1049h"));
    tty.type_bytes(b"\x1b[17~\x1b[5~");
    presenter.poll_keys().unwrap();
    assert!(presenter.session.as_ref().unwrap().inspecting());
    presenter
        .handle_request(SurfaceRequest::Startup(Signal::Finish(Phase::Ready)))
        .unwrap();
    presenter
        .handle_request(SurfaceRequest::Resume(crate::resume_preview::Notice::new(
            "Resumed fixture".into(),
            &[newt_core::ConversationTurn::new(
                "last request",
                "last reply",
            )],
        )))
        .unwrap();
    assert!(presenter.session.as_ref().unwrap().inspecting());
    assert!(presenter.editor.draft().is_empty());
    assert_eq!(presenter.queued.len(), 0);
    presenter.draw().unwrap();
    // #3793. tmux keeps the cursor on a vertical shrink. Leaving the
    // invisible caret at the editor scrolls inspected rows into history.
    assert!(tty.wait_for_painted_after(0, "\x1b[?1049h", Duration::from_secs(2)));
    let screen = &presenter.screen;
    assert_eq!(
        screen.caret_frame.map(|c| (c.x, c.y)),
        Some((0, screen.top))
    );
    for (cols, rows) in [(34, 13), (80, 24)] {
        let size = libc::winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: fd 0 is this child's test slave, restored by TestTty.
        assert_eq!(unsafe { libc::ioctl(0, libc::TIOCSWINSZ, &size) }, 0);
        tests_pty::signal_winch(std::process::id());
        let deadline = Instant::now() + Duration::from_secs(2);
        while presenter.screen.cols != cols && Instant::now() < deadline {
            presenter.poll_keys().unwrap();
        }
        presenter.draw().unwrap();
        assert_eq!((presenter.screen.cols, presenter.screen.rows), (cols, rows));
        assert_eq!(presenter.screen.viewport_rect().bottom(), rows);
        assert!(presenter.session.as_ref().unwrap().inspecting());
    }
    tty.type_bytes(b"\x1b");
    assert!(
        !tty.painted().contains("last request"),
        "an inspector still owns the screen"
    );
    presenter.poll_keys().unwrap();
    assert!(!presenter.session.as_ref().unwrap().inspecting());
    presenter.draw().unwrap();
    assert!(tty.wait_for_painted_after(0, "\x1b[?1049l", Duration::from_secs(2)));
    let term = tty.painted();
    assert_eq!(
        term.matches("\x1b[?1049h").count(),
        term.matches("\x1b[?1049l").count()
    );
    // #3793. Do not restore and displace the primary transcript while
    // resizing an inspector. A single visit gets a single temporary screen.
    assert_eq!(term.matches("\x1b[?1049h").count(), 1);
    tty.type_bytes(b"accepted");
    presenter.poll_keys().unwrap();
    assert_eq!(presenter.editor.draft(), "accepted");
    assert!(tty.wait_for_painted_after(0, "/transcript", Duration::from_secs(2)));
    let (reply, read) = std::sync::mpsc::sync_channel(1);
    presenter
        .handle_request(SurfaceRequest::ReadLine {
            prompt: String::new(),
            reply,
        })
        .unwrap();
    tty.type_bytes(b"\x1b[19~");
    presenter.poll_keys().unwrap();
    assert!(matches!(read.try_recv(), Ok(Ok(ReadOutcome::Line(line))) if line == "/transcript"));
    assert_eq!(presenter.editor.draft(), "accepted");
    presenter.show(b"next event\r\nanother\r\n").unwrap();
    let tail = &presenter.screen.tail;
    for expected in ["last request", "last reply", "F8 full transcript"] {
        assert_eq!(
            tail.iter()
                .filter(|row| String::from_utf8_lossy(row).contains(expected))
                .count(),
            1
        );
    }
    assert_eq!(
        tail.iter()
            .filter(|row| row.as_slice() == "▶ Initialization · Session ready".as_bytes())
            .count(),
        1
    );
    assert!(!tail.iter().any(|row| row.starts_with(b"loading stage")));
    presenter.finish().unwrap();
}

/// One presenter per child. A key can arrive on either side of the MCP
/// interrupt watch, or after the first idle frame but before ReadLine.
pub(crate) fn rich_startup_exit_case(mode: &str) {
    let tty = TestTty::for_session();
    let mut presenter = Presenter::open(RichSurface::new(None).unwrap()).unwrap();
    presenter.begin_session(false).unwrap();
    if mode == "disconnect" {
        presenter.show(b"setup diagnostic\r\n").unwrap();
        let start = tty.painted().len();
        presenter.finish().unwrap();
        assert!(tty.wait_for_painted_after(start, "Startup failed", Duration::from_secs(2)));
        assert!(tty.wait_for_painted_after(start, "setup diagnostic", Duration::from_secs(2)));
        return;
    }
    let cancel = Arc::new(AtomicBool::new(false));
    let connect = || SurfaceRequest::TurnStarted {
        cancel: cancel.clone(),
    };
    match mode {
        "before_connect" => {}
        "connecting" => presenter.handle_request(connect()).unwrap(),
        "ready" => presenter
            .handle_request(SurfaceRequest::Startup(Signal::Finish(Phase::Ready)))
            .unwrap(),
        _ => panic!("unknown startup test {mode}"),
    }
    presenter.draw().unwrap();
    tty.type_bytes(b"\x04");
    presenter.poll_keys().unwrap();
    if mode == "before_connect" {
        presenter.handle_request(connect()).unwrap();
    }
    if mode != "ready" {
        assert!(cancel.load(Ordering::SeqCst));
        presenter.handle_request(SurfaceRequest::TurnEnded).unwrap();
    }
    let (reply, read) = std::sync::mpsc::sync_channel(1);
    presenter
        .handle_request(SurfaceRequest::ReadLine {
            prompt: String::new(),
            reply,
        })
        .unwrap();
    assert!(matches!(read.try_recv(), Ok(Ok(ReadOutcome::Eof))));
    presenter.finish().unwrap();
}
