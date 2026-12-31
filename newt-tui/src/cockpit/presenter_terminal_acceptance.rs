use super::*;
use crate::cockpit::test_tty::{
    echoes, is_canonical, mode_diff, modes_equal, set_canonical_echo, termios_of, TestTty,
};

const CTRL_C: &[u8] = &[0x03];

/// Grounds the exit-word and flock routing tests in a presenter with a live
/// seat. Each child opens its own terminal and observes the session's read.
#[test]
#[ignore = "real-PTY acceptance tier; weekly, release, and scoped PTY CI only"]
fn flock_exit_ends_the_session_at_the_prompt_and_mid_turn() {
    for mode in ["flock_exit_idle", "flock_exit_busy"] {
        crate::interaction_view_pty_test::drive_cockpit_case(mode);
    }
}

/// #3607: entering a durable member whose row the agent list still
/// shows live — the roster copy the list drew is a frame old — must open the
/// member's read-only log instead of switching in. `switch_in` reads the live
/// roster, finds the member ended, and declines, so Enter must fall back to
/// the same view path any not-switched-in member takes.
#[test]
#[ignore = "real-PTY acceptance tier; weekly, release, and scoped PTY CI only"]
fn flock_enter_on_a_member_that_just_ended_opens_its_log() {
    crate::interaction_view_pty_test::drive_cockpit_case("flock_enter_ended");
}

pub(crate) fn flock_enter_ended_case() {
    let tty = TestTty::install();
    let surface = crate::rich_input::RichSurface::new(None).unwrap();
    let mut cockpit = Presenter::open(surface).unwrap();
    let (roster, flock, fake) = crate::flock_view::tests::setup();
    let id = {
        let _name = flock
            .start(Some("a"), &crate::commands::flock::test_authority())
            .unwrap();
        flock.id_of("a").unwrap()
    };
    cockpit
        .handle_request(SurfaceRequest::SetAgents(
            crate::session_view::SessionMembers::new(roster.clone()),
        ))
        .unwrap();
    cockpit
        .handle_request(SurfaceRequest::SetFlock(Arc::new(flock)))
        .unwrap();
    // The member ends after the list's frame: its row still reads live, but
    // the live roster the presenter consults for `SwitchIn` says ended.
    let (member, _rx) = fake.held.lock().unwrap().pop().unwrap();
    member.finish(newt_core::agentic::roster::MemberState::Done, "done");
    cockpit
        .agent_action(crate::agent_list::ListAction::SwitchIn(id))
        .unwrap();
    let view = cockpit.screen.pending_view.take();
    let switched = cockpit.switch.name().map(str::to_string);
    drop(cockpit);
    drop(tty);
    assert_eq!(
        view,
        Some(PendingView::Agent(id)),
        "Enter must open the ended member's log"
    );
    assert_eq!(switched, None, "an ended member must not be switched into");
}

/// Grounds the `:wq text` flock routing fix in the real cockpit: while
/// switched into a member the quit fires at the idle prompt instead of arming
/// and waiting for main's next request.
#[test]
#[ignore = "real-PTY acceptance tier; weekly, release, and scoped PTY CI only"]
fn flock_wq_while_switched_in_quits_at_the_idle_prompt() {
    crate::interaction_view_pty_test::drive_cockpit_case("flock_wq_idle");
}

pub(crate) fn flock_exit_case(busy: bool) {
    let tty = TestTty::install();
    let surface = crate::rich_input::RichSurface::new(None).unwrap();
    let mut cockpit = Presenter::open(surface).unwrap();
    let flock = crate::flock_view::tests::seat_member(&mut cockpit.switch);
    cockpit
        .handle_request(SurfaceRequest::SetFlock(Arc::new(flock)))
        .unwrap();
    let (reply, read) = std::sync::mpsc::sync_channel(1);
    let request = SurfaceRequest::ReadLine {
        prompt: String::new(),
        reply,
    };
    if busy {
        let cancel = Arc::new(AtomicBool::new(false));
        cockpit
            .handle_request(SurfaceRequest::TurnStarted {
                cancel: cancel.clone(),
            })
            .unwrap();
        cockpit.submit("exit".into());
        assert!(cancel.load(Ordering::SeqCst));
        cockpit.handle_request(SurfaceRequest::TurnEnded).unwrap();
        cockpit.handle_request(request).unwrap();
    } else {
        cockpit.handle_request(request).unwrap();
        cockpit.submit("exit".into());
    }
    let outcome = read.try_recv();
    drop(cockpit);
    drop(tty);
    println!("session read: {outcome:?}");
    assert!(
        matches!(outcome, Ok(Ok(ReadOutcome::Eof))),
        "session read: {outcome:?}"
    );
}

/// #3600: while switched into a member, Ctrl-C must NOT interrupt
/// main's turn — the prompt is the member's, so the escape falls through to
/// the editor instead of cancelling work the operator is not looking at.
#[test]
#[ignore = "real-PTY acceptance tier; weekly, release, and scoped PTY CI only"]
fn flock_ctrl_c_while_switched_in_leaves_mains_turn_running() {
    crate::interaction_view_pty_test::drive_cockpit_case("flock_ctrl_c_switched_in");
}

pub(crate) fn flock_ctrl_c_switched_in_case() {
    let tty = TestTty::install();
    let surface = crate::rich_input::RichSurface::new(None).unwrap();
    let mut cockpit = Presenter::open(surface).unwrap();
    let flock = crate::flock_view::tests::seat_member(&mut cockpit.switch);
    cockpit
        .handle_request(SurfaceRequest::SetFlock(Arc::new(flock)))
        .unwrap();
    // Start main's turn while the prompt is the member's.
    let cancel = Arc::new(AtomicBool::new(false));
    cockpit
        .handle_request(SurfaceRequest::TurnStarted {
            cancel: cancel.clone(),
        })
        .unwrap();
    tty.type_bytes(CTRL_C);
    cockpit.poll_keys().unwrap();
    assert!(!cancel.load(Ordering::SeqCst));
    cockpit.handle_request(SurfaceRequest::TurnEnded).unwrap();
    drop(cockpit);
    drop(tty);
}

/// Grounds #3611: a line sent to a sub-agent returns from `submit` without
/// answering main's pending read or queueing a line for it. The source-order
/// check this replaces proved the same claim only by where the `return` sat in
/// the text; a live seat drives the behaviour itself, asserting the session's
/// read is still pending, nothing was queued for main, and the member's roster
/// log recorded the accepted line.
#[test]
#[ignore = "real-PTY acceptance tier; weekly, release, and scoped PTY CI only"]
fn flock_sent_line_leaves_mains_read_pending() {
    crate::interaction_view_pty_test::drive_cockpit_case("flock_sent_line");
}

/// A line routed to a sub-agent never answers main's pending read: `submit`
/// returns through `Routed::Sent` before it takes the reply or queues the
/// line. The member's roster log is read straight off the shared roster, the
/// same way `flock_wq_case` asserts its text arrived.
pub(crate) fn flock_sent_line_case() {
    let tty = TestTty::for_session();
    let surface = crate::rich_input::RichSurface::new(None).unwrap();
    let mut cockpit = Presenter::open(surface).unwrap();
    cockpit.begin_session(false).unwrap();
    cockpit
        .handle_request(SurfaceRequest::Startup(Signal::Configure {
            sticky: false,
            header: Default::default(),
            percent: 40,
            preview: 3,
            color: newt_core::ColorMode::Never,
        }))
        .unwrap();
    cockpit
        .handle_request(SurfaceRequest::Startup(Signal::Finish(Phase::Ready)))
        .unwrap();
    let roster = newt_core::agentic::roster::Roster::monotonic();
    let flock =
        newt_core::agentic::flock::Flock::new(Arc::clone(&roster), Arc::new(KeepAlive::default()));
    let name = flock
        .start(Some("a"), &crate::commands::flock::test_authority())
        .unwrap();
    let id = flock.id_of(&name).unwrap();
    let members = crate::session_view::SessionMembers::new(roster.clone());
    cockpit.switch.switch_in(&members, id);
    cockpit
        .handle_request(SurfaceRequest::SetAgents(members))
        .unwrap();
    #[cfg(feature = "live-spill")]
    cockpit
        .handle_request(SurfaceRequest::SetSpillArchive(Arc::new(
            crate::completed_spill::CompletedSpillArchive::default(),
        )))
        .unwrap();
    cockpit
        .handle_request(SurfaceRequest::SetFlock(Arc::new(flock)))
        .unwrap();
    let (reply, read) = std::sync::mpsc::sync_channel(1);
    let request = SurfaceRequest::ReadLine {
        prompt: String::new(),
        reply,
    };
    cockpit.handle_request(request).unwrap();
    cockpit.publish_session().unwrap();
    cockpit.draw().unwrap();
    // #3809. The prompt echo and the member log must not commit the
    // same line twice, even across a second repaint.
    cockpit.on_event(Event::Paste("helloscout".into())).unwrap();
    cockpit
        .on_event(Event::Key(crossterm::event::KeyCode::Enter.into()))
        .unwrap();
    assert!(cockpit.editor.draft().is_empty());
    cockpit.draw().unwrap();
    cockpit.publish_session().unwrap();
    cockpit.draw().unwrap();
    cockpit.publish_session().unwrap();
    let transcript = cockpit
        .screen
        .tail
        .iter()
        .map(|row| String::from_utf8_lossy(row))
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(transcript.matches("helloscout").count(), 1, "{transcript}");
    assert!(
        matches!(read.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)),
        "main's read must stay pending while a member takes the line"
    );
    assert!(cockpit.queued.is_empty(), "nothing is queued for main");
    assert!(
        roster.log(id).iter().any(|line| line == "you: helloscout"),
        "the member's log: {:?}",
        roster.log(id)
    );

    // #3809. The member still holds its inbox while shutting down. Enter
    // must preserve a rejected draft without giving it to the main session.
    cockpit
        .on_event(Event::Paste("late message".into()))
        .unwrap();
    assert_eq!(cockpit.editor.draft(), "late message");
    assert!(roster.stop(id));
    cockpit
        .on_event(Event::Key(crossterm::event::KeyCode::Enter.into()))
        .unwrap();
    assert_eq!(cockpit.editor.draft(), "late message");
    assert_eq!(cockpit.switch.name(), None);
    assert!(matches!(
        read.try_recv(),
        Err(std::sync::mpsc::TryRecvError::Empty)
    ));
    assert!(cockpit.queued.is_empty());
    assert!(!roster
        .log(id)
        .iter()
        .any(|line| line.contains("late message")));
    drop(cockpit);
    drop(tty);
}

/// A durable-member launcher for the acceptance tier: it keeps each member's
/// handle and inbox alive the way a host process's task would, so `Flock::send`
/// finds the member live and records the operator's line on its roster log.
#[derive(Default)]
struct KeepAlive(
    std::sync::Mutex<
        Vec<(
            newt_core::agentic::roster::Member,
            tokio::sync::mpsc::UnboundedReceiver<newt_core::agentic::flock::Delivery>,
        )>,
    >,
);

impl newt_core::agentic::flock::FlockLauncher for KeepAlive {
    fn launch(
        &self,
        _: &str,
        member: newt_core::agentic::roster::Member,
        _: &newt_core::agentic::flock::MemberAuthority,
    ) -> Result<tokio::sync::mpsc::UnboundedSender<newt_core::agentic::flock::Delivery>, String>
    {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        self.0.lock().unwrap().push((member, rx));
        Ok(tx)
    }
}

/// Grounds the `:wq text` flock routing fix in a presenter with a live seat:
/// while switched into a member, a `:wq text` line goes to the member and the
/// quit must fire immediately the way a bare `:wq` does, instead of arming an
/// end-quit that waits for main's next request.
pub(crate) fn flock_wq_case() {
    let tty = TestTty::install();
    let surface = crate::rich_input::RichSurface::new(None).unwrap();
    let mut cockpit = Presenter::open(surface).unwrap();
    // Build the durable member and keep the roster the surface lists from, so
    // the assertion below reads the member's log directly. `Flock::send`
    // records the operator's line as `you: {text}` on this roster.
    let roster = newt_core::agentic::roster::Roster::monotonic();
    let flock =
        newt_core::agentic::flock::Flock::new(Arc::clone(&roster), Arc::new(KeepAlive::default()));
    let name = flock
        .start(Some("a"), &crate::commands::flock::test_authority())
        .unwrap();
    let id = flock.id_of(&name).unwrap();
    cockpit.switch.switch_in(
        &crate::session_view::SessionMembers::new(roster.clone()),
        id,
    );
    cockpit
        .handle_request(SurfaceRequest::SetFlock(Arc::new(flock)))
        .unwrap();
    let (reply, read) = std::sync::mpsc::sync_channel(1);
    let request = SurfaceRequest::ReadLine {
        prompt: String::new(),
        reply,
    };
    cockpit.handle_request(request).unwrap();
    cockpit
        .on_outcome(EditorOutcome::LineThenQuit("hi".into()))
        .unwrap();
    assert!(matches!(read.try_recv(), Ok(Ok(ReadOutcome::EndAndQuit))));
    assert!(!cockpit.surface.take_end_quit());
    assert!(cockpit.queued.is_empty());
    // A wrong fix that skips `submit` while switched in (but still answers
    // EndAndQuit) would leave the member empty. The text must have arrived.
    assert!(
        roster.log(id).iter().any(|line| line == "you: hi"),
        "the member's log: {:?}",
        roster.log(id)
    );
    drop(cockpit);
    drop(tty);
}

/// Grounds the pager's row model and modal reservation in the real cockpit:
/// cursor-addressed rows must reach the operator tty, own input through resize,
/// and disappear before the restored composer accepts its next submission.
/// Primary-screen history must survive both unchanged and resized pager visits.
///
/// Real-PTY tier: `#[ignore]`d in the unit run (it opens a real PTY or a real
/// subprocess and races libtest under load). Grounds the presenter's mocked row-model and mode-guard tests, which cannot observe a real terminal's modes, foreground group or size.
#[cfg(feature = "live-spill")]
#[test]
#[ignore = "real-PTY acceptance tier; weekly, release, and scoped PTY CI only"]
fn completed_spill_pager_owns_the_terminal_through_resize_and_close() {
    crate::interaction_view_pty_test::drive_cockpit_pager();
}

#[cfg(feature = "live-spill")]
pub(crate) fn cockpit_pager_case() {
    // This disposable child owns the tty queried by Crossterm's geometry API.
    assert!(unsafe { libc::setsid() } >= 0);
    assert_eq!(unsafe { libc::ioctl(0, libc::TIOCSCTTY as _, 0) }, 0);
    let before = termios_of(0);
    let surface = crate::rich_input::RichSurface::new(None).expect("rich surface");
    let mut cockpit = Presenter::open(surface).expect("cockpit");
    cockpit
        .screen
        .insert_rows(vec![b"HISTORY_BEFORE_PAGER".to_vec()])
        .unwrap();
    cockpit.draw().unwrap();
    let (to_ui, requests) = std::sync::mpsc::sync_channel(8);
    let worker = std::thread::spawn(move || {
        let mut remote = crate::session_worker::RemoteSurface::new(to_ui);
        let archive = crate::completed_spill::CompletedSpillArchive::default();
        let body = (0..50)
            .map(|i| format!("spill-row-{i:02}\n"))
            .collect::<String>();
        let id = archive.retain(&body).unwrap();
        crate::transcript_pager::run_output_pager(
            &archive.find(&id.to_handle()).unwrap(),
            &mut remote,
            true,
        )
        .unwrap();
        println!("PAGER_RETURNED");
        match remote.read_line("after pager").unwrap() {
            ReadOutcome::Line(line) => assert_eq!(line, "after-view", "modal keys leaked"),
            other => panic!("pager left the editor unusable: {other:?}"),
        }
    });
    cockpit.run(&requests).unwrap();
    worker.join().unwrap();
    assert!(
        modes_equal(&before, &termios_of(0)),
        "exact termios restore"
    );
    println!("PAGER_RESTORED");
    // Let the parent sample modes before session-leader exit hangs up the tty.
    std::io::stdin().read_line(&mut String::new()).unwrap();
}

/// #2489: `/psyche` once drew through its OWN inline viewport on the captured
/// stdout while the cockpit owned the screen — two writers, so the title
/// stacked and rows interleaved. Every other panel takes the presenter's lent
/// window; this pins that `/psyche` does too, on a real tty.
///
/// Real-PTY tier: `#[ignore]`d in the unit run (it opens a real PTY or a real
/// subprocess and races libtest under load). Grounds the seam test
/// `psyche_panel_uses_the_surface_window`, which is the fast-path gate.
#[cfg(feature = "rich-tui")]
#[serial_test::serial(tty_arbiter, prompt_stdin)]
#[test]
#[ignore = "real-PTY acceptance tier; weekly, release, and scoped PTY CI only"]
fn psyche_panel_draws_once_in_the_lent_rows_under_the_cockpit() {
    crate::interaction_view_pty_test::drive_cockpit_psyche();
}

#[cfg(feature = "rich-tui")]
pub(crate) fn cockpit_psyche_case() {
    use crate::chat::InputSurface as _;
    // This disposable child owns the tty queried by Crossterm's geometry API.
    assert!(unsafe { libc::setsid() } >= 0);
    assert_eq!(unsafe { libc::ioctl(0, libc::TIOCSCTTY as _, 0) }, 0);
    let surface = crate::rich_input::RichSurface::new(None).expect("rich surface");
    let mut cockpit = Presenter::open(surface).expect("cockpit");
    cockpit.draw().unwrap();
    let (to_ui, requests) = std::sync::mpsc::sync_channel(8);
    let worker = std::thread::spawn(move || {
        let mut remote = crate::session_worker::RemoteSurface::new(to_ui);
        let window = remote.open_panel(crate::session_worker::PanelMode::Inline(
            crate::config_panel::PANEL_HEIGHT,
        ));
        assert!(window.is_some(), "the cockpit must lend rows for /psyche");
        let seed = crate::config_panel::PanelSeed {
            via: "/psyche",
            personas: Vec::new(),
            current_persona: None,
            backend: Some("sol".to_string()),
            base_initiative: newt_core::initiative::Initiative::default(),
            initiative_from_family: false,
            models: None,
            current_model: String::new(),
            personality: Default::default(),
        };
        let outcome = crate::config_panel::run(
            seed,
            |_, _, _| crate::config_panel::SaveResult::Failed("unused".into()),
            window,
        )
        .unwrap();
        println!("PSYCHE_RETURNED:{outcome:?}");
        match remote.read_line("after panel").unwrap() {
            ReadOutcome::Line(line) => assert_eq!(line, "after-psyche", "panel keys leaked"),
            other => panic!("panel left the editor unusable: {other:?}"),
        }
    });
    cockpit.run(&requests).unwrap();
    worker.join().unwrap();
    println!("PSYCHE_RESTORED");
    std::io::stdin().read_line(&mut String::new()).unwrap();
}

/// Grounds the mounted editor's submission and escape-ladder key tests in a
/// real tty: crossterm may already hold input after a terminal query or poll,
/// leaving the kernel fd empty. Both Enter and Ctrl-C must work without a
/// subsequent key, while another stdin owner must still keep those events.
///
/// Real-PTY tier: `#[ignore]`d in the unit run (it opens a real PTY or a real
/// subprocess and races libtest under load). Grounds the presenter's mocked row-model and mode-guard tests, which cannot observe a real terminal's modes, foreground group or size.
#[test]
#[ignore = "real-PTY acceptance tier; weekly, release, and scoped PTY CI only"]
fn buffered_paste_enter_and_interrupt_do_not_need_another_key() {
    crate::interaction_view_pty_test::drive_cockpit_buffered_input();
}

pub(crate) fn cockpit_buffered_input_case() {
    let tty = TestTty::install();
    let surface = crate::rich_input::RichSurface::new(None).expect("rich surface");
    let mut cockpit = Presenter::open(surface).expect("cockpit");
    // Ground the fold and footer tests in the real capture guard. The cue
    // must go away when the keyboard restores clicks, even with a draft.
    #[cfg(feature = "live-spill")]
    {
        let paint = |cockpit: &mut Presenter| {
            let start = tty.painted().len();
            cockpit.draw().unwrap();
            assert!(tty.wait_for_painted_after(start, "\x1b[?2026l", Duration::from_secs(2)));
            crate::interaction_view_pty_test::erasing_grid(&tty.painted(), 24).join("\n")
        };
        cockpit.capture_mouse(true).unwrap();
        cockpit.on_event(Event::Paste("draft".into())).unwrap();
        tty.type_bytes(b"\x1b[D");
        cockpit.poll_keys().unwrap();
        assert!(!paint(&mut cockpit).contains("restores clicks"));
        let caret = cockpit.screen.caret_frame.unwrap();
        tty.type_bytes(b"\x1b[<64;1;1M");
        cockpit.poll_keys().unwrap();
        assert!(cockpit.mouse.is_none(), "the wheel handed the mouse back");
        let paused = paint(&mut cockpit);
        assert!(paused.contains("Right arrow restores clicks"), "{paused}");
        assert_eq!(cockpit.screen.caret_frame, Some(caret));
        tty.type_bytes(b"\x1b[C");
        cockpit.poll_keys().unwrap();
        assert!(cockpit.mouse.is_some(), "a key took it back");
        assert!(!paint(&mut cockpit).contains("restores clicks"));
        assert_eq!(cockpit.screen.caret_frame, Some(caret));
        assert_eq!(cockpit.editor.draft(), "draft");
        // A second Right is an ordinary editor key again.
        tty.type_bytes(b"\x1b[C");
        cockpit.poll_keys().unwrap();
        paint(&mut cockpit);
        assert_eq!(cockpit.screen.caret_frame.unwrap().x, caret.x + 1);
        tty.type_bytes(CTRL_C);
        cockpit.poll_keys().unwrap();
        tty.type_bytes(b"\x1b[<64;1;1M");
        cockpit.poll_keys().unwrap();
        assert!(cockpit.mouse.is_none());
    }
    let prefetch = |bytes: &[u8]| {
        let _stdin = newt_core::tty::try_watch_stdin().expect("prefetch owns stdin");
        tty.type_bytes(bytes);
        assert!(crossterm::event::poll(Duration::from_secs(1)).unwrap());
        let mut fd = libc::pollfd {
            fd: libc::STDIN_FILENO,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: fd 0 is the test's owned tty. This observes readiness only.
        assert_eq!(
            unsafe { libc::poll(&mut fd, 1, 0) },
            0,
            "input must already be buffered by crossterm"
        );
    };

    let (reply, received) = std::sync::mpsc::sync_channel(1);
    cockpit
        .handle_request(SurfaceRequest::ReadLine {
            prompt: "buffered input".into(),
            reply,
        })
        .unwrap();
    prefetch(b"\x1b[200~atomic paste\x1b[201~\r");
    cockpit.poll_keys().unwrap();
    #[cfg(feature = "live-spill")]
    assert!(cockpit.mouse.is_some(), "the paste also restored clicks");
    assert!(
        matches!(received.try_recv(), Ok(Ok(ReadOutcome::Line(line))) if line == "atomic paste"),
        "buffered paste and Enter must submit without another terminal byte"
    );
    // #3781: preparing the accepted prompt can itself take several seconds.
    // The cancellation handle has not reached the presenter yet.
    cockpit.draw().unwrap();
    assert!(String::from_utf8_lossy(&cockpit.screen.status).contains("working…"));

    let cancel = Arc::new(AtomicBool::new(false));
    cockpit
        .handle_request(SurfaceRequest::TurnStarted {
            cancel: Arc::clone(&cancel),
        })
        .unwrap();
    // Grounds the read-only key tests in a real tty: F4 during an active turn
    // with no spill excerpt on the screen must leave the mounted draft, the
    // pending read, and the cancellation flag untouched.
    #[cfg(feature = "live-spill")]
    {
        let archive = Arc::new(crate::completed_spill::CompletedSpillArchive::default());
        archive.retain("operator inspection payload");
        cockpit
            .handle_request(SurfaceRequest::SetSpillArchive(Arc::clone(&archive)))
            .unwrap();
        let (reply, inspected) = std::sync::mpsc::sync_channel(1);
        cockpit
            .handle_request(SurfaceRequest::ReadLine {
                prompt: "inspect".into(),
                reply,
            })
            .unwrap();
        use crossterm::event::{KeyCode, KeyEvent};
        // #3022 review: `/spill open ` + Tab completes a result retained AFTER
        // the cockpit mounted its editor (it once inserted spaces instead).
        let newest = archive.retain("retained after mount").unwrap();
        for c in "/spill open ".chars() {
            cockpit
                .on_event(Event::Key(KeyEvent::from(KeyCode::Char(c))))
                .unwrap();
        }
        cockpit
            .on_event(Event::Key(KeyEvent::from(KeyCode::Tab)))
            .unwrap();
        assert_eq!(
            cockpit.editor.draft(),
            format!("/spill open {}", newest.tail())
        );
        cockpit
            .on_event(Event::Paste("unsent draft".into()))
            .unwrap();
        let draft = cockpit.editor.draft();
        prefetch(b"\x1b[<64;1;1M");
        cockpit.poll_keys().unwrap();
        assert!(cockpit.mouse.is_none());
        prefetch(b"\x1bOS");
        cockpit.poll_keys().unwrap();
        assert!(cockpit.mouse.is_some(), "F4 still works after scrolling");
        assert_eq!(cockpit.editor.draft(), draft);
        assert!(cockpit.queued.is_empty());
        assert!(matches!(
            inspected.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Empty)
        ));
        assert!(!cancel.load(Ordering::SeqCst));
    }
    prefetch(CTRL_C);
    {
        let _other_reader = newt_core::tty::try_watch_stdin().expect("another reader owns stdin");
        cockpit.poll_keys().unwrap();
        assert!(
            !cancel.load(Ordering::SeqCst),
            "the cockpit must respect stdin ownership"
        );
    }
    cockpit.poll_keys().unwrap();
    assert!(
        cancel.load(Ordering::SeqCst),
        "buffered Ctrl-C must interrupt without another terminal byte"
    );

    // #3772: a line typed while a turn runs is the agent's at its next round.
    // It used to wait for the turn to end, however long that took. A command
    // stays the session's, and what the turn never read is the next prompt,
    // in the order typed.
    cockpit.handle_request(SurfaceRequest::TurnEnded).unwrap();
    let inbox = Arc::new(newt_core::agentic::SessionSteeringInbox::new());
    cockpit
        .handle_request(SurfaceRequest::SetSteering(Arc::clone(&inbox)))
        .unwrap();
    cockpit
        .handle_request(SurfaceRequest::TurnStarted {
            cancel: Arc::new(AtomicBool::new(false)),
        })
        .unwrap();
    cockpit.pending_read = None;
    cockpit
        .on_outcome(EditorOutcome::Line("steer the turn".into()))
        .unwrap();
    cockpit.sync_queued();
    assert_eq!(cockpit.screen.queued, 1, "it shows as queued until read");
    {
        use newt_core::agentic::SteeringInbox as _;
        assert_eq!(inbox.drain_for_round(), ["steer the turn"]);
    }
    cockpit.dirty = false;
    cockpit.sync_queued();
    assert_eq!(cockpit.screen.queued, 0, "the agent read it mid-turn");
    assert!(
        cockpit.dirty,
        "the chip must redraw without a key or a request"
    );
    cockpit
        .on_outcome(EditorOutcome::Line("typed in the last round".into()))
        .unwrap();
    cockpit
        .on_outcome(EditorOutcome::Line("/status".into()))
        .unwrap();
    cockpit.handle_request(SurfaceRequest::TurnEnded).unwrap();
    assert_eq!(inbox.pending(), 0, "a later turn must not read it as well");
    for expected in ["typed in the last round", "/status"] {
        let (reply, read) = std::sync::mpsc::sync_channel(1);
        cockpit
            .handle_request(SurfaceRequest::ReadLine {
                prompt: String::new(),
                reply,
            })
            .unwrap();
        assert!(
            matches!(read.try_recv(), Ok(Ok(ReadOutcome::Line(line))) if line == expected),
            "{expected:?} is the next prompt"
        );
    }
    assert!(cockpit.queued.is_empty());

    // `/exit` typed while a turn runs is the operator leaving, not one more
    // chat line to queue behind the turn. It was queued, and a line typed
    // after it ran as a whole further turn before the session ended. The turn
    // stops, the queue empties, the prompt takes no more input and says why,
    // and the session's next read is the exit.
    cockpit.handle_request(SurfaceRequest::TurnEnded).unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    cockpit
        .handle_request(SurfaceRequest::TurnStarted {
            cancel: Arc::clone(&cancel),
        })
        .unwrap();
    // The session is in its turn, not waiting on a read.
    cockpit.pending_read = None;
    cockpit
        .on_outcome(EditorOutcome::Line("typed before leaving".into()))
        .unwrap();
    assert_eq!(cockpit.queued.len(), 1);
    cockpit
        .on_outcome(EditorOutcome::Line("/exit".into()))
        .unwrap();
    assert!(
        cancel.load(Ordering::SeqCst),
        "an exit typed mid-turn must stop the turn"
    );
    assert!(cockpit.queued.is_empty(), "nothing queued may run after it");
    let draft = cockpit.editor.draft();
    cockpit.on_event(Event::Paste("hello?".into())).unwrap();
    cockpit
        .on_event(Event::Key(crossterm::event::KeyCode::Enter.into()))
        .unwrap();
    assert_eq!(cockpit.editor.draft(), draft, "the prompt is closed");
    assert!(cockpit.queued.is_empty());
    let shown = tty.painted().len();
    cockpit.draw().unwrap();
    assert!(
        tty.wait_for_painted_after(shown, "shutting down", std::time::Duration::from_secs(2)),
        "the status row must say the session is shutting down"
    );
    cockpit.handle_request(SurfaceRequest::TurnEnded).unwrap();
    let (reply, read) = std::sync::mpsc::sync_channel(1);
    cockpit
        .handle_request(SurfaceRequest::ReadLine {
            prompt: String::new(),
            reply,
        })
        .unwrap();
    assert!(
        matches!(read.try_recv(), Ok(Ok(ReadOutcome::Eof))),
        "the session's next read is the exit"
    );

    // An invalid tty must fail before crossterm can enter its EOF read loop.
    // Restore the owned fd before checking the result or dropping the cockpit.
    let saved = unsafe { libc::dup(libc::STDIN_FILENO) };
    assert!(saved >= 0);
    assert_eq!(unsafe { libc::close(libc::STDIN_FILENO) }, 0);
    let closed = cockpit.poll_keys();
    assert_eq!(unsafe { libc::dup2(saved, libc::STDIN_FILENO) }, 0);
    unsafe { libc::close(saved) };
    assert!(matches!(closed, Err(error) if error.kind() == io::ErrorKind::BrokenPipe));
}

/// #3334: on a real terminal, a running sub-agent's row updates under the
/// prompt while the prompt stays usable; the list's keys reach the roster and
/// never the draft; and the list leaves no rows behind when it empties.
///
/// Real-PTY tier: `#[ignore]`d in the unit run (it opens a real PTY). Grounds
/// the mocked checks in `agent_list_tests.rs` and
/// `the_sub_agent_list_sits_under_the_prompt_and_is_absent_when_empty`, which
/// cannot observe what a terminal was actually sent, a real key's bytes, or
/// the block's real height.
#[test]
#[ignore = "real-PTY acceptance tier; weekly, release, and scoped PTY CI only"]
fn the_sub_agent_list_updates_under_a_usable_prompt_and_stops_what_is_selected() {
    crate::interaction_view_pty_test::drive_cockpit_agent_list();
}

pub(crate) fn cockpit_agent_list_case() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use newt_core::agentic::roster::{MemberState, Roster};

    let tty = TestTty::install();
    let surface = crate::rich_input::RichSurface::new(None).expect("rich surface");
    let mut cockpit = Presenter::open(surface).expect("cockpit");
    let roster = Roster::monotonic();
    cockpit
        .handle_request(SurfaceRequest::SetAgents(
            crate::session_view::SessionMembers::new(Arc::clone(&roster)),
        ))
        .unwrap();
    cockpit.draw().unwrap();
    let empty_h = cockpit.screen.block_h;
    // The pty's reader thread trails the writer, so every read of the screen
    // waits for the bytes it is about to judge.
    let seen = |from: usize, needle: &str| {
        tty.wait_for_painted_after(from, needle, Duration::from_secs(2))
    };
    assert!(seen(0, "--INSERT--"), "the empty frame was painted");
    assert!(
        !tty.painted().contains("● main"),
        "no list is drawn without a sub-agent"
    );

    // A sub-agent starts: `main` and its row appear under the prompt.
    let coder = roster.start("coder", None, "Extract cap_exit.rs");
    cockpit.draw().unwrap();
    assert_eq!(cockpit.screen.block_h, empty_h + 2, "main plus one row");
    assert!(seen(0, "● main"), "{:?}", tty.painted());
    assert!(
        seen(0, "○ coder  Extract cap_exit.rs"),
        "{:?}",
        tty.painted()
    );
    // The empty prompt's hint now names the key that reaches the list.
    assert!(seen(0, "↓ agents"), "{:?}", tty.painted());

    // Its row follows what the harness writes about it. Only the changed
    // cells are repainted, so the new activity is what reaches the terminal.
    let before = tty.painted().len();
    coder.note("read_file (call 3)");
    cockpit.draw().unwrap();
    assert!(seen(before, "read_file (call 3)"), "{:?}", tty.painted());

    // The prompt is still the operator's while the sub-agent runs.
    cockpit
        .on_event(Event::Paste("still typing".into()))
        .unwrap();
    assert_eq!(cockpit.editor.draft(), "still typing");

    // Prefix then `a` gives the list the keys. Down selects the first
    // sub-agent; `x` asks exactly that one to stop.
    let reviewer = roster.start("reviewer", None, "Extract cap_exit.rs");
    let press = |cockpit: &mut Presenter, code, modifiers| {
        cockpit
            .on_event(Event::Key(KeyEvent::new(code, modifiers)))
            .unwrap();
    };
    press(&mut cockpit, KeyCode::Char(' '), KeyModifiers::CONTROL);
    press(&mut cockpit, KeyCode::Char('a'), KeyModifiers::NONE);
    let before = tty.painted().len();
    cockpit.draw().unwrap();
    assert!(
        seen(before, "enter view · x stop"),
        "the hint shows while the list has the keys: {:?}",
        tty.painted()
    );
    // Real bytes for the arrow and the stop key, read through the tty.
    tty.type_bytes(b"\x1b[Bx");
    cockpit.poll_keys().unwrap();
    assert!(
        coder.stop_requested(),
        "the selected sub-agent was asked to stop"
    );
    assert!(!reviewer.stop_requested(), "and only that one");
    assert_eq!(
        cockpit.editor.draft(),
        "still typing",
        "the list's keys never reach the draft"
    );

    // Enter on a sub-agent opens its log, read-only, and `q` closes it. The
    // view reads its own keys, so it must open after the key dispatch has
    // released stdin: opened from inside it, this is the hang a live run hit.
    // While it is open the member reports, and what arrives is painted with
    // no key pressed: the view is kept current, not a snapshot. Its log is
    // longer than any terminal is tall (the view is sized from the
    // controlling terminal, which can be a developer's), so what arrives is
    // on screen only if the view follows the end. This grounds
    // `a_reader_at_the_end_follows_new_lines_…` and the roster's crawl tests.
    // (A terminal is sent only the cells that changed, so the needle has no
    // space in it and shares no character with the lines it scrolls over:
    // its cells all change, and arrive together.)
    //
    // The session prints while the view is open, as a run does: more than
    // its pty holds, and more lines than the screen takes in one go. The
    // member reports only once that print has returned, so its report is
    // painted only if the session was not left blocked, and the printed
    // lines reach the transcript once the view closes. This grounds
    // `hold_until` and the pieces the hold is shown in.
    coder.record("── brief to the coder ──");
    for line in 0..300 {
        coder.record(&format!("brief line {line}"));
    }
    let before = tty.painted().len();
    let live = tty.when_painted("read-only", move || {
        use std::io::Write;
        let mut printed = ".\n".repeat(70_000);
        printed.push_str("QXJZHELD\n");
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(printed.as_bytes());
        let _ = out.flush();
        coder.progress(
            Some("the model is writing"),
            12,
            "the model's reply, as it arrives",
            "ZQXJZQXJ",
        );
        coder
    });
    // Patient: the view has to open, be seen, and refresh once first.
    let closer = tty.type_when_painted_within("ZQXJZQXJ", b"q", Duration::from_secs(6));
    tty.type_bytes(b"\r");
    cockpit.poll_keys().unwrap();
    // Drain until the session's print has returned, so that a failure below
    // is reported, not left blocked behind a full pty with its message.
    while !live.is_finished() {
        cockpit.drain_pty().unwrap();
        std::thread::sleep(Duration::from_millis(5));
    }
    // The end of what was painted: the whole of it is megabytes by now.
    let last = |painted: String| {
        let chars = painted.chars().count();
        painted
            .chars()
            .skip(chars.saturating_sub(2000))
            .collect::<String>()
    };
    assert!(
        closer.join().unwrap(),
        "the session printed while the view was open without blocking, and what the member \
         reported after that was painted in the view: {:?}",
        last(tty.painted())
    );
    let (opened, coder) = live.join().unwrap();
    assert!(
        opened,
        "the log view was painted: {:?}",
        last(tty.painted())
    );
    assert!(seen(before, "read-only"), "{:?}", last(tty.painted()));
    assert!(
        seen(before, "QXJZHELD"),
        "what the session printed while the view was open reached the transcript: {:?}",
        last(tty.painted())
    );
    assert_eq!(
        cockpit.editor.draft(),
        "still typing",
        "the view's keys never reach the draft either"
    );

    // Esc gives the keys back; it does not interrupt and the draft resumes.
    press(&mut cockpit, KeyCode::Esc, KeyModifiers::NONE);
    cockpit.on_event(Event::Paste("!".into())).unwrap();
    assert_eq!(cockpit.editor.draft(), "still typing!");

    // The list is under the prompt: a real Down arrow from the prompt's last
    // row moves the keys to it, with nothing else in the cockpit claiming
    // the arrow first. Two Ups go to `main` and then back to the prompt.
    // This grounds `down_from_the_prompt_reaches_the_agent_list_…`, which
    // drives the editor alone. (Paint the prompt-owned frame first: only
    // changed cells are repainted, so the list's hint is proof of the key
    // only if the frame before it did not already show it.)
    cockpit.draw().unwrap();
    let before = tty.painted().len();
    tty.type_bytes(b"\x1b[B");
    cockpit.poll_keys().unwrap();
    cockpit.draw().unwrap();
    assert!(
        seen(before, "enter view · x stop"),
        "Down from the prompt gave the list the keys: {:?}",
        tty.painted()
    );
    tty.type_bytes(b"\x1b[A\x1b[A");
    cockpit.poll_keys().unwrap();
    cockpit.on_event(Event::Paste("?".into())).unwrap();
    assert_eq!(
        cockpit.editor.draft(),
        "still typing!?",
        "Up from `main` returned the keys, and neither arrow touched the draft"
    );

    // Prefix then `k` stops every sub-agent from the prompt.
    press(&mut cockpit, KeyCode::Char(' '), KeyModifiers::CONTROL);
    press(&mut cockpit, KeyCode::Char('k'), KeyModifiers::NONE);
    assert!(reviewer.stop_requested());

    // When the sub-agents are gone the list takes its rows with it.
    coder.finish(MemberState::Stopped, "stopped");
    reviewer.finish(MemberState::Stopped, "stopped");
    roster.reset();
    cockpit.draw().unwrap();
    assert_eq!(
        cockpit.screen.block_h, empty_h,
        "the block is its old height"
    );
}

/// #2540 round 2 item 2 (red first): the clarification modal's real terminal
/// input path — the tier that caught NOTHING before this round, because
/// `clarification_modal`'s own unit tests drive `FreeTextInput` with
/// synthetic `Event::Key`/`Event::Paste` values, never a real device. Driven
/// live (Herdr pane, release build) the modal rendered correctly and then
/// could neither be answered nor left: a paste echoed as literal
/// `^[[200~…^[[201~`, Enter as literal `^M`, Esc/Ctrl-C/Ctrl-U did nothing.
/// This types an ordinal answer + Enter, pastes a bracketed `/discuss …` +
/// Enter, presses Esc, and checks `stty -g` afterward — the four things
/// measured broken live.
///
/// Real-PTY tier: `#[ignore]`d in the unit run (it opens a real PTY or a real
/// subprocess and races libtest under load). Grounds the presenter's mocked row-model and mode-guard tests, which cannot observe a real terminal's modes, foreground group or size.
#[test]
#[ignore = "real-PTY acceptance tier; weekly, release, and scoped PTY CI only"]
fn the_clarification_modal_can_be_answered_pasted_into_and_escaped() {
    crate::interaction_view_pty_test::drive_cockpit_clarification_input();
}

pub(crate) fn cockpit_clarification_input_case() {
    let tty = TestTty::install();
    let before = termios_of(0);
    let surface = crate::rich_input::RichSurface::new(None).expect("rich surface");
    let mut cockpit = Presenter::open(surface).expect("cockpit");

    // 1: a typed ordinal answer + Enter must reach the clarification path.
    // A unique batch marker per round, so `type_when_painted`'s whole-buffer
    // scan (the painted transcript only ever grows across these three
    // rounds) cannot fire early on a marker an EARLIER round already drew.
    let (reply, received) = std::sync::mpsc::sync_channel(1);
    let typer = tty.type_when_painted("CLAR_ROUND_ONE", b"1: keep the index\r");
    cockpit
        .handle_request(SurfaceRequest::PresentClarification {
            batch: "CLAR_ROUND_ONE\n1: keep the index\n2: rebuild it".into(),
            options: Vec::new(),
            prompt: String::new(),
            color: false,
            verbose: false,
            reply,
        })
        .unwrap();
    assert!(
        typer.join().expect("round-one prompt watcher"),
        "the modal must reach the real terminal before input is sent"
    );
    assert!(
        matches!(received.try_recv(), Ok(Ok(ReadOutcome::Line(line))) if line == "1: keep the index"),
        "a typed ordinal + Enter must reach the clarification path, not \
         literal bytes: {:?}",
        received.try_recv()
    );

    // 2: a bracketed paste of `/discuss …` + Enter must reach the path too —
    // decoded as ONE `Event::Paste`, not the escape markers themselves typed
    // character by character.
    let (reply2, received2) = std::sync::mpsc::sync_channel(1);
    let typer2 = tty.type_when_painted(
        "CLAR_ROUND_TWO",
        b"\x1b[200~/discuss why the plan changed\x1b[201~\r",
    );
    cockpit
        .handle_request(SurfaceRequest::PresentClarification {
            batch: "CLAR_ROUND_TWO\n1: keep the index".into(),
            options: Vec::new(),
            prompt: String::new(),
            color: false,
            verbose: false,
            reply: reply2,
        })
        .unwrap();
    assert!(
        typer2.join().expect("round-two prompt watcher"),
        "the modal must reach the real terminal before input is sent"
    );
    assert!(
        matches!(received2.try_recv(), Ok(Ok(ReadOutcome::Line(line))) if line == "/discuss why the plan changed"),
        "a bracketed paste + Enter must reach the clarification path, not \
         raw escape bytes: {:?}",
        received2.try_recv()
    );

    // 3: Esc must dismiss — the caller gets an ordinary answer back, not a
    // modal the operator cannot leave.
    let (reply3, received3) = std::sync::mpsc::sync_channel(1);
    let typer3 = tty.type_when_painted("CLAR_ROUND_THREE", b"\x1b");
    cockpit
        .handle_request(SurfaceRequest::PresentClarification {
            batch: "CLAR_ROUND_THREE\n1: keep the index".into(),
            options: Vec::new(),
            prompt: String::new(),
            color: false,
            verbose: false,
            reply: reply3,
        })
        .unwrap();
    assert!(
        typer3.join().expect("round-three prompt watcher"),
        "the modal must reach the real terminal before input is sent"
    );
    assert!(
        matches!(received3.try_recv(), Ok(Ok(ReadOutcome::Line(line))) if line.is_empty()),
        "Esc must dismiss to an ordinary (empty) answer, not trap the \
         operator: {:?}",
        received3.try_recv()
    );

    // 4: the terminal narrows while the modal is open (a pane split beside
    // it). The modal used to keep drawing at the old width into the rows it
    // was lent, so the terminal clipped it and nothing repainted. It must
    // draw itself again at the new size and keep what was chosen: the dialog
    // is a list now, and the answer is the option under the cursor.
    let (reply4, received4) = std::sync::mpsc::sync_channel(1);
    let (opened, redrawn) = std::thread::scope(|scope| {
        let operator = scope.spawn(|| {
            let patience = std::time::Duration::from_secs(2);
            let opened = tty.wait_for_painted_after(0, "CLAR_ROUND_FOUR", patience);
            // Down: the second option. A real arrow key, as the terminal
            // sends it.
            tty.type_bytes(b"\x1b[B");
            let before = tty.painted().len();
            let size = libc::winsize {
                ws_row: 24,
                ws_col: 40,
                ws_xpixel: 0,
                ws_ypixel: 0,
            };
            // SAFETY: TestTty installed this test's owned slave on fd 0; no
            // live developer terminal is touched.
            assert_eq!(unsafe { libc::ioctl(0, libc::TIOCSWINSZ, &size) }, 0);
            // This child has no controlling terminal, so the size change
            // alone signals nobody.
            tests_pty::signal_winch(std::process::id());
            let redrawn = tty.wait_for_painted_after(before, "CLAR_ROUND_FOUR", patience);
            tty.type_bytes(b"\r");
            (opened, redrawn)
        });
        cockpit
            .handle_request(SurfaceRequest::PresentClarification {
                batch: "CLAR_ROUND_FOUR\n1: keep the index the last run built, do not rebuild it"
                    .into(),
                options: vec!["keep it".into(), "rebuild it".into()],
                prompt: String::new(),
                color: false,
                verbose: false,
                reply: reply4,
            })
            .unwrap();
        operator.join().expect("round-four operator")
    });
    assert!(opened, "the modal must reach the real terminal first");
    assert!(
        redrawn,
        "a resize under the open modal must repaint it at the new size"
    );
    assert!(
        matches!(received4.try_recv(), Ok(Ok(ReadOutcome::Line(line))) if line == "1: rebuild it"),
        "the option chosen before the resize is still the answer after it"
    );
    assert_eq!((cockpit.screen.cols, cockpit.screen.rows), (40, 24));

    drop(cockpit);
    // 5: the terminal must come back byte-for-byte itself after every
    // round — `stty -g` identical to before the first modal opened.
    assert!(
        modes_equal(&before, &termios_of(0)),
        "exact termios restore after the clarification modal"
    );
    println!("CLARIFICATION_INPUT_RESTORED");
}

/// Grounds surface forwarding in a real foreground terminal: the external
/// command reads operator input, receives its own interrupt/EOF, and gives
/// the keyboard and exact terminal mode back to the mounted editor.
///
/// Real-PTY tier: `#[ignore]`d in the unit run (it opens a real PTY or a real
/// subprocess and races libtest under load). Grounds the presenter's mocked row-model and mode-guard tests, which cannot observe a real terminal's modes, foreground group or size.
#[test]
#[ignore = "real-PTY acceptance tier; weekly, release, and scoped PTY CI only"]
fn bang_commands_lend_the_terminal_and_restore_the_editor() {
    crate::interaction_view_pty_test::drive_cockpit_bang();
}

pub(crate) fn cockpit_bang_case() {
    // Only this disposable child owns the PTY. Job-control signals must be
    // generated by the terminal, not simulated by killing the subprocess.
    assert!(unsafe { libc::setsid() } >= 0);
    assert_eq!(unsafe { libc::ioctl(0, libc::TIOCSCTTY as _, 0) }, 0);
    let before = termios_of(0);
    let surface = crate::rich_input::RichSurface::new(None).expect("rich surface");
    let cockpit = Presenter::open(surface).expect("cockpit");
    let (to_ui, requests) = std::sync::mpsc::sync_channel(8);
    let worker = std::thread::spawn(move || {
        let mut remote = crate::session_worker::RemoteSurface::new(to_ui);
        for step in 0..8 {
            let command = format!(
                "printf 'BANG_READY_{step}>'; IFS= read -r answer; result=$?; \
                 printf '\\nBANG_READ_{step}:%s:%s\\n' \"$result\" \"$answer\"; exit $result"
            );
            if step < 4 {
                remote.run_bang_escape(&command, false, false).unwrap();
            } else {
                // The configured-login path must lend the same real tty and
                // report failure/interrupt so the manager reconnects only on
                // success. Fixed fixture argv; no server-controlled shell.
                let success = remote
                    .run_login_argv(&["/bin/sh".into(), "-c".into(), command], false, false)
                    .unwrap();
                assert_eq!(success, matches!(step, 4 | 7));
            }
            assert_eq!(unsafe { libc::tcgetpgrp(0) }, unsafe { libc::getpgrp() });
            println!("BANG_RETURN_{step}");
            match remote.read_line("after bang").unwrap() {
                ReadOutcome::Line(line) => assert_eq!(line, format!("next-{step}")),
                other => panic!("bang left the editor unusable: {other:?}"),
            }
        }
    });
    cockpit.run(&requests).unwrap();
    worker.join().unwrap();
    assert!(
        modes_equal(&before, &termios_of(0)),
        "exact termios restore"
    );
    println!("BANG_RESTORED");
    // A controlling session's exit hangs up its tty on macOS. Let the parent
    // sample the restored device before that independent kernel transition.
    std::io::stdin().read_line(&mut String::new()).unwrap();
}

/// Grounds the mocked modal reservation geometry: a real panel may consume
/// resize events while the presenter is parked, so release must read the tty
/// dimensions before restoring the preserved draft.
///
/// Real-PTY tier: `#[ignore]`d in the unit run (it opens a real PTY or a real
/// subprocess and races libtest under load). Grounds the presenter's mocked row-model and mode-guard tests, which cannot observe a real terminal's modes, foreground group or size.
#[serial_test::serial(tty_arbiter, prompt_stdin)]
#[test]
#[ignore = "real-PTY acceptance tier; weekly, release, and scoped PTY CI only"]
fn panel_release_resynchronizes_terminal_size_before_restoring_draft() {
    crate::interaction_view_pty_test::drive_cockpit_resize();
}

// Crossterm retains a process-global event source. Run the extra owned tty
// in the existing child harness so it cannot bind the next cockpit test's
// keyboard to a tty that this case has already closed.
pub(crate) fn panel_resize_case() {
    let _tty = TestTty::install();
    let surface = crate::rich_input::RichSurface::new(None).expect("rich surface");
    let mut cockpit = Presenter::open(surface).expect("cockpit");
    cockpit
        .editor
        .on_event(
            Event::Paste("draft survives resize".into()),
            &mut cockpit.screen,
        )
        .unwrap();
    let draft = cockpit.editor.draft();
    let (reply, received) =
        std::sync::mpsc::sync_channel::<Option<crate::session_worker::PanelWindow>>(1);
    let panel = std::thread::spawn(move || {
        let window = received.recv().unwrap().expect("reserved panel");
        let size = libc::winsize {
            ws_row: 12,
            ws_col: 46,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: TestTty installed this test's owned slave on fd 0; no live
        // developer terminal is touched. The parent waits before dropping it.
        assert_eq!(unsafe { libc::ioctl(0, libc::TIOCSWINSZ, &size) }, 0);
        drop(window);
    });
    cockpit
        .handle_request(SurfaceRequest::Panel {
            mode: PanelMode::Inline(8),
            reply,
        })
        .unwrap();
    panel.join().unwrap();
    assert_eq!((cockpit.screen.cols, cockpit.screen.rows), (46, 12));
    assert_eq!(cockpit.editor.draft(), draft);
    assert!(!cockpit.chat_inactive);
    assert!(cockpit.screen.viewport_rect().bottom() <= 12);
}

/// #2571: a panel follows the terminal while it is OPEN, not only on release.
/// Shrink then grow a real tty under a live operator's panel; each re-measure must
/// hand back the panel's rows anchored at the new bottom, at the new width.
///
/// Real-PTY tier: `#[ignore]`d in the unit run (it opens a real PTY or a real
/// subprocess and races libtest under load). Grounds `PanelWindow`'s mocked
/// remeasure tests and `panel::classify`, which cannot observe a real
/// terminal's size.
#[serial_test::serial(tty_arbiter, prompt_stdin)]
#[test]
#[ignore = "real-PTY acceptance tier; weekly, release, and scoped PTY CI only"]
fn an_open_panel_follows_the_terminal_through_shrink_and_grow() {
    crate::interaction_view_pty_test::drive_cockpit_live_resize();
}

pub(crate) fn panel_live_resize_case() {
    let _tty = TestTty::install();
    let surface = crate::rich_input::RichSurface::new(None).expect("rich surface");
    let mut cockpit = Presenter::open(surface).expect("cockpit");
    cockpit
        .editor
        .on_event(
            Event::Paste("draft survives a live resize".into()),
            &mut cockpit.screen,
        )
        .unwrap();
    let draft = cockpit.editor.draft();
    operator_typed(&mut cockpit, "/panel");
    let (reply, received) =
        std::sync::mpsc::sync_channel::<Option<crate::session_worker::PanelWindow>>(1);
    let panel = std::thread::spawn(move || {
        let window = received.recv().unwrap().expect("reserved panel");
        let resize = |rows: u16, cols: u16| {
            let size = libc::winsize {
                ws_row: rows,
                ws_col: cols,
                ws_xpixel: 0,
                ws_ypixel: 0,
            };
            // SAFETY: TestTty installed this test's owned slave on fd 0; no
            // live developer terminal is touched.
            assert_eq!(unsafe { libc::ioctl(0, libc::TIOCSWINSZ, &size) }, 0);
        };
        resize(12, 46);
        window.remeasure(None);
        assert_eq!(
            window.area(),
            ratatui::layout::Rect::new(0, 4, 46, 8),
            "shrink"
        );
        resize(30, 100);
        window.remeasure(None);
        assert_eq!(
            window.area(),
            ratatui::layout::Rect::new(0, 22, 100, 8),
            "grow"
        );
        window.remeasure(None);
        assert_eq!(
            window.area(),
            ratatui::layout::Rect::new(0, 22, 100, 8),
            "no change"
        );
        drop(window);
    });
    cockpit
        .handle_request(SurfaceRequest::Panel {
            mode: PanelMode::Inline(8),
            reply,
        })
        .unwrap();
    panel.join().unwrap();
    assert_eq!((cockpit.screen.cols, cockpit.screen.rows), (100, 30));
    assert_eq!(cockpit.editor.draft(), draft);
    assert!(!cockpit.chat_inactive);
    assert!(cockpit.screen.viewport_rect().bottom() <= 30);

    // #2574 review: an alternate-screen loan owns the whole screen. Its
    // resize contract is the presenter's own resize — re-measuring hands back
    // the whole NEW screen, and no inline rows are reserved for it.
    let (reply, received) =
        std::sync::mpsc::sync_channel::<Option<crate::session_worker::PanelWindow>>(1);
    let alternate = std::thread::spawn(move || {
        let window = received.recv().unwrap().expect("alternate-screen loan");
        let size = libc::winsize {
            ws_row: 20,
            ws_col: 70,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: as above — this test's own slave on fd 0.
        assert_eq!(unsafe { libc::ioctl(0, libc::TIOCSWINSZ, &size) }, 0);
        window.remeasure(None);
        assert_eq!(window.area(), ratatui::layout::Rect::new(0, 0, 70, 20));
        window.remeasure(Some(5));
        assert_eq!(
            window.area(),
            ratatui::layout::Rect::new(0, 0, 70, 20),
            "a height request does not shrink a full-screen loan"
        );
        drop(window);
    });
    cockpit
        .handle_request(SurfaceRequest::Panel {
            mode: PanelMode::AlternateScreen,
            reply,
        })
        .unwrap();
    alternate.join().unwrap();
    assert_eq!((cockpit.screen.cols, cockpit.screen.rows), (70, 20));
    assert_eq!(cockpit.editor.draft(), draft);
}

/// #2632 review finding 1: a same-size resize notification, and a
/// height-only shrink that still leaves the block room, must not move the
/// block away from the content it sits under — that is exactly how the
/// #2441 blank canyon reappeared with no terminal movement at all. Grounds
/// `resize_new_top`'s mocked arithmetic against a real `Presenter` and a
/// real terminal (`cockpit.screen.top`), which a pure-function test cannot
/// observe end to end.
///
/// Real-PTY tier: `#[ignore]`d in the unit run (it opens a real PTY).
#[serial_test::serial(tty_arbiter, prompt_stdin)]
#[test]
#[ignore = "real-PTY acceptance tier; weekly, release, and scoped PTY CI only"]
fn a_same_size_resize_does_not_move_the_block_away_from_its_content_2632() {
    let _tty = TestTty::install();
    let surface = crate::rich_input::RichSurface::new(None).expect("rich surface");
    let mut cockpit = Presenter::open(surface).expect("cockpit");

    let content_top = cockpit.screen.top;
    let block_h = cockpit.screen.block_h;
    let (cols, rows) = (cockpit.screen.cols, cockpit.screen.rows);

    // A same-size resize notification: nothing moved on the real terminal,
    // so the block must stay exactly where the content ends.
    cockpit.on_event(Event::Resize(cols, rows)).unwrap();
    assert_eq!(
        cockpit.screen.top, content_top,
        "a same-size resize must not recreate the #2441 gap"
    );

    // A height-only shrink that still leaves room for the block at its old,
    // non-bottom position must not re-anchor it to the new bottom.
    let shrunk = rows - 2;
    assert!(
        content_top + block_h <= shrunk,
        "test precondition: the block still fits after the shrink"
    );
    cockpit.on_event(Event::Resize(cols, shrunk)).unwrap();
    assert_eq!(
        cockpit.screen.top, content_top,
        "a partial shrink that still fits must not re-anchor to the bottom"
    );
}

/// #2573 review: the whole panel path on a real terminal — the cockpit lends
/// rows, `panel::drive` runs a real panel through its own event loop, and the
/// parent resizes and types. Grounds `panel::classify` and `PanelWindow`'s
/// remeasure tests, neither of which can observe a real terminal's resize,
/// rendered cells or restored modes.
///
/// Real-PTY tier: `#[ignore]`d in the unit run (it opens a real PTY or a real
/// subprocess and races libtest under load).
#[test]
#[ignore = "real-PTY acceptance tier; weekly, release, and scoped PTY CI only"]
fn a_driven_panel_survives_resizes_keeps_its_selection_and_hands_back_the_draft() {
    crate::interaction_view_pty_test::drive_cockpit_panel_loop();
}

/// #2573 hardening: closing a panel leaves the transcript above it and none
/// of the panel (replayed with erases, no zoom, no resize).
///
/// Real-PTY tier: `#[ignore]`d in the unit run (it opens a real PTY or a real
/// subprocess and races libtest under load).
#[test]
#[ignore = "real-PTY acceptance tier; weekly, release, and scoped PTY CI only"]
fn closing_a_panel_leaves_the_transcript_above_it_and_none_of_the_panel() {
    crate::interaction_view_pty_test::drive_cockpit_panel_close();
}

/// #3014: the terminal tells the cockpit where the block is after a resize, and the cockpit
/// believes it, whichever way the terminal moves things.
///
/// The harness plays two terminals by answering the cursor query from a model: one adds rows
/// below on a grow (the cursor row does not change), one pulls scrollback down (the cursor
/// row moves with the content). Neither is decided by a wall clock: the model is told what
/// shift to apply before the resize is delivered.
///
/// Real-PTY tier: `#[ignore]`d in the unit run (it opens a real PTY or a real
/// subprocess and races libtest under load).
#[test]
#[ignore = "real-PTY acceptance tier; weekly, release, and scoped PTY CI only"]
fn a_resize_re_anchors_the_block_where_the_terminal_put_it_3014() {
    crate::interaction_view_pty_test::drive_cockpit_resize_anchor();
}

pub(crate) fn cockpit_resize_anchor_case(dirty: bool) {
    assert!(unsafe { libc::setsid() } >= 0);
    assert_eq!(unsafe { libc::ioctl(0, libc::TIOCSCTTY as _, 0) }, 0);
    let surface = crate::rich_input::RichSurface::new(None).expect("rich surface");
    let mut cockpit = Presenter::open(surface).expect("cockpit");
    // Enough history that the block sits on the bottom rows.
    let history: Vec<Vec<u8>> = (0..40)
        .map(|n| format!("HISTORY-{n:02}").into_bytes())
        .collect();
    cockpit.screen.insert_rows(history).unwrap();
    cockpit.draw().unwrap();
    let rows = cockpit.screen.rows;
    println!("ANCHOR_READY rows={} top={}", rows, cockpit.screen.top);
    cockpit.drain_pty().unwrap();
    cockpit.draw().unwrap();
    if dirty {
        // Output after the last draw: on a full screen it scrolls the transcript, leaves the
        // block's geometry unchanged and parks the cursor on the clearing walk, not the caret.
        cockpit
            .screen
            .insert_rows(vec![b"OUTPUT_BEFORE_RESIZE".to_vec()])
            .unwrap();
    }
    // Deliver the resize through the real event loop; bounded by count, not by time.
    for _ in 0..1500 {
        cockpit.poll_keys().unwrap();
        if cockpit.screen.rows != rows {
            break;
        }
    }
    println!(
        "ANCHOR_RESULT rows={} top={} block_h={}",
        cockpit.screen.rows, cockpit.screen.top, cockpit.screen.block_h
    );
    cockpit.drain_pty().unwrap();
    std::io::stdin().read_line(&mut String::new()).unwrap();
}

/// #3012: closing an inline panel over a full transcript leaves no blank rows: the line
/// printed after the close sits directly under the last history row.
///
/// Real-PTY tier: `#[ignore]`d in the unit run (it opens a real PTY or a real
/// subprocess and races libtest under load).
#[test]
#[ignore = "real-PTY acceptance tier; weekly, release, and scoped PTY CI only"]
fn closing_a_panel_over_a_full_transcript_leaves_no_blank_rows_3012() {
    crate::interaction_view_pty_test::drive_cockpit_panel_gap();
}

/// #3056: over a full screen, the operator's command opens and closes a decision (what
/// `/settings workspaces` opens), then a 12-row panel and, after an operation like `/mcp`'s
/// Test, a 6-row one. Each window must take the alternate screen, the screen after each close
/// must be the screen before the first open, and the last panel must not open below a blank
/// band.
///
/// Real-PTY tier: `#[ignore]`d in the unit run (it opens a real PTY or a real
/// subprocess and races libtest under load).
#[test]
#[ignore = "real-PTY acceptance tier; weekly, release, and scoped PTY CI only"]
fn closing_a_panel_gives_back_the_screen_it_opened_over_3056() {
    crate::interaction_view_pty_test::drive_cockpit_panel_reopen();
}

pub(crate) fn cockpit_panel_loop_case() {
    panel_loop(0, true, None, &[8], false);
}

pub(crate) fn cockpit_review_case() {
    let review = crate::permissions::git_read_loop_form(
        r#"for d in */; do d=${d%/}; if [ -e "$d/.git" ]; then printf '\n=== %s ===\n' "$d"; git -C "$d" worktree list --porcelain; fi; done"#,
        "/project",
    );
    panel_loop(8, false, Some(review), &[], false);
}

/// #3012: the same cockpit, with enough history that the block sits at the bottom of the
/// screen, so an inline panel (one the operator did not open) has to scroll transcript rows
/// up to make room.
pub(crate) fn cockpit_panel_gap_case() {
    panel_loop(40, false, None, &[8], false);
}

/// Grounds the inline reservation and cleanup row-model tests in a real PTY:
/// an operator-opened conversation panel keeps history visible and restores the draft.
#[test]
#[ignore = "real-PTY acceptance tier; weekly, release, and scoped PTY CI only"]
fn an_mcp_panel_keeps_the_conversation_visible() {
    crate::interaction_view_pty_test::drive_cockpit_panel_transcript();
}

/// Grounds the hover guard's mocked reassertion in an actual panel handoff:
/// the panel's drag guard must not leave the session's SGR selection disabled.
#[cfg(feature = "live-spill")]
#[test]
#[ignore = "real-PTY acceptance tier; weekly, release, and scoped PTY CI only"]
fn closing_a_panel_restores_mouse_selection() {
    crate::interaction_view_pty_test::drive_cockpit_panel_mouse();
}

pub(crate) fn cockpit_panel_transcript_case() {
    panel_loop(40, true, None, &[8], true);
}

/// #3056: a full screen, then a decision, a 12-row panel and a 6-row one.
pub(crate) fn cockpit_panel_reopen_case() {
    let decision = crate::interaction_view_pty_test::fixture_interaction();
    panel_loop(40, true, Some(decision), &[12, 6], false);
}

/// Hand the session a line the operator typed, the way a submit at the prompt does, so
/// the windows it opens next are the operator's (#3056). The draft in the editor is left
/// alone.
fn operator_typed(cockpit: &mut Presenter, line: &str) {
    let (reply, _session) = std::sync::mpsc::sync_channel(1);
    cockpit
        .handle_request(SurfaceRequest::ReadLine {
            prompt: String::new(),
            reply,
        })
        .unwrap();
    cockpit
        .on_outcome(EditorOutcome::Line(line.into()))
        .unwrap();
}

/// Present the optional decision first, then one
/// panel per entry of `heights` (the first lists `panel-row-NN`, the next `again-row-NN`,
/// after an operation starts and ends), each closed by the operator, then print
/// `PANEL_CLOSED`. With `operator`, a command the
/// operator typed opens them.
fn panel_loop(
    fill_rows: usize,
    operator: bool,
    decision: Option<newt_core::interaction_surface::SurfaceInteraction>,
    heights: &'static [u16],
    transcript: bool,
) {
    // This disposable child owns the tty queried by Crossterm's geometry API.
    assert!(unsafe { libc::setsid() } >= 0);
    assert_eq!(unsafe { libc::ioctl(0, libc::TIOCSCTTY as _, 0) }, 0);
    let before = termios_of(0);
    let surface = crate::rich_input::RichSurface::new(None).expect("rich surface");
    let mut cockpit = Presenter::open(surface).expect("cockpit");
    #[cfg(feature = "live-spill")]
    cockpit.capture_mouse(true).unwrap();
    // A full transcript puts the block at the bottom: an inline panel then scrolls transcript
    // rows into scrollback, which releasing it must reclaim (#3012).
    let mut history: Vec<Vec<u8>> = (0..fill_rows)
        .map(|n| format!("FILL-{n:02}").into_bytes())
        .collect();
    // A long tool call can fill the screen with just one logical row.
    if decision
        .as_ref()
        .is_some_and(|d| d.command_review.is_some())
    {
        history.insert(0, vec![b'x'; 8192]);
    }
    history.push(b"HISTORY_ABOVE_PANEL".to_vec());
    cockpit.screen.insert_rows(history).unwrap();
    cockpit
        .editor
        .on_event(
            Event::Paste("draft-survives-the-panel".into()),
            &mut cockpit.screen,
        )
        .unwrap();
    cockpit.draw().unwrap();
    if operator {
        operator_typed(&mut cockpit, "/panel");
    }
    let (to_ui, requests) = std::sync::mpsc::sync_channel(8);
    let worker = std::thread::spawn(move || {
        let mut remote = crate::session_worker::RemoteSurface::new(to_ui);
        if let Some(decision) = decision {
            let outcome = crate::chat::InputSurface::present_interaction(&mut remote, &decision);
            if decision.command_review.is_some() {
                assert_eq!(
                    outcome,
                    newt_policy::HumanQuestionOutcome::Answer("deny".into())
                );
            }
        }
        for (&height, name) in heights.iter().zip(["panel", "again"]) {
            if name == "again" {
                // An operation between the two openings, the way `/mcp` runs
                // Test or Reconnect and then reopens its panel.
                let cancel = Arc::new(AtomicBool::new(false));
                crate::chat::InputSurface::turn_started(&mut remote, cancel);
                crate::chat::InputSurface::turn_ended(&mut remote);
            }
            let window = crate::chat::InputSurface::open_panel(
                &mut remote,
                if transcript {
                    PanelMode::Transcript(height)
                } else {
                    PanelMode::Inline(height)
                },
            );
            let rows = (0..30).map(|n| format!("{name}-row-{n:02}")).collect();
            let mut panel = crate::lines_panel::LinesPanel::new("loop", rows);
            crate::panel::drive(&mut panel, height, window.as_ref()).unwrap();
            drop(window);
        }
        println!("PANEL_CLOSED");
        match remote.read_line("after panel").unwrap() {
            ReadOutcome::Line(line) => assert_eq!(line, "draft-survives-the-panel"),
            other => panic!("the panel lost the draft: {other:?}"),
        }
    });
    cockpit.run(&requests).unwrap();
    worker.join().unwrap();
    assert!(
        modes_equal(&before, &termios_of(0)),
        "exact termios restore"
    );
    println!("PANEL_LOOP_RESTORED");
    // Let the parent sample modes before session-leader exit hangs up the tty.
    std::io::stdin().read_line(&mut String::new()).unwrap();
}

/// The three properties #1744 turns on, proven on one real terminal with
/// one cockpit: Ctrl-C's two tiers, a modal occluding the composer, and the
/// terminal handed back exactly as it was found.
/// Grounds the modal reservation and interaction-renderer buffer tests in
/// real terminal output, including the frame visible before an answer.
/// Also grounds transcript style carry through the real captured stdout PTY.
///
/// #1959: also serialized on `prompt_stdin` — this test constructs a real
/// `PromptWindow` via `Terminal::suspend_for_prompt`, which bumps the same
/// process-global counter
/// `permission_prompt_tests::headless_and_piped_sessions_never_construct_a_prompt_window`
/// asserts is untouched.
///
/// Real-PTY tier: `#[ignore]`d in the unit run (it opens a real PTY or a real
/// subprocess and races libtest under load). Grounds the presenter's mocked row-model and mode-guard tests, which cannot observe a real terminal's modes, foreground group or size.
/// Also grounds `a_boxed_question_says_each_thing_once` (#3119): what the boxed
/// question shows on a real terminal, and the order of what it leaves behind.
#[serial_test::serial(tty_arbiter, prompt_stdin)]
#[test]
#[ignore = "real-PTY acceptance tier; weekly, release, and scoped PTY CI only"]
fn the_cockpit_owns_the_terminal_correctly_and_gives_it_back() {
    crate::interaction_view_pty_test::drive_cockpit_acceptance();
}

// The capture temporarily redirects process-wide stdout. Isolate its lifetime
// from libtest's parallel result writer: a blocked write to the undrained
// capture can otherwise keep dup2 from restoring fd 1 during teardown.
pub(crate) fn cockpit_acceptance_case() {
    let tty = TestTty::install();
    // This disposable child owns the tty queried by Crossterm's geometry API.
    //
    // `Presenter::open` asks `crossterm::terminal::size()` FIRST, and crossterm
    // 0.28 resolves that to `open("/dev/tty")` directly (not stdin) in
    // `window_size()`. `/dev/tty` is the process's *controlling* terminal; the
    // parent hands this child fd 0/1 as a pty slave but does NOT make it the
    // controlling terminal (that needs `setsid` + `TIOCSCTTY`). Without one the
    // open returns ENXIO, `size()?` errors, `Presenter::open` fails, and the
    // child panics with "cockpit failed to open" — which is exactly the macOS
    // real-PTY failure (the self-hosted Linux ARC runner happens to have a
    // controlling terminal, so it passed; the macos-latest runner does not).
    //
    // The `setsid`/`TIOCSCTTY` MUST follow `TestTty::install()`, which puts the
    // fresh pty on fd 0: setting the controlling terminal on the inherited
    // slave instead would make crossterm report the inherited slave's 50x200
    // size rather than the 24x80 the app actually paints into. Every other PTY
    // child sets this up before opening the terminal; this one had to, and was
    // missing it. `setsid()` returns the new session id (its own pid) on
    // success, not 0, so `>= 0` is the same guard the other PTY cases use.
    assert!(
        unsafe { libc::setsid() } >= 0,
        "setsid for the controlling tty"
    );
    assert_eq!(unsafe { libc::ioctl(0, libc::TIOCSCTTY as _, 0) }, 0);
    // The child now owns the controlling terminal, so on exit the tty driver
    // sends SIGHUP to the session (the "session-leader exit hangs up its tty"
    // hazard the other cases dodge by blocking on a `read_line` tail so the
    // parent samples first). This case is driven by `drive_cockpit_case`, which
    // asserts the child exited *successfully* and only then drains the screen,
    // so the child must NOT die from that SIGHUP: ignore it so the child exits
    // with status 0 and the parent samples restoration from the already-written
    // pty buffer after the child is gone.
    unsafe { libc::signal(libc::SIGHUP, libc::SIG_IGN) };
    newt_core::tty::set_interrupt_pending(false);

    // A shell's terminal: canonical, echoing.
    set_canonical_echo(0);
    let before = termios_of(0);
    assert!(
        is_canonical(0) && echoes(0),
        "precondition: the terminal starts as a shell hands it over"
    );

    let dir = std::env::temp_dir().join(format!("newt-cockpit-acceptance-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let surface =
        crate::rich_input::RichSurface::new(Some(dir.join("history"))).expect("rich surface");

    {
        let mut cockpit = match Presenter::open(surface) {
            Ok(p) => p,
            Err(e) => panic!(
                "cockpit failed to open: {e}; master saw {:?}",
                tty.painted()
            ),
        };

        // ---- the terminal is genuinely taken ----
        assert!(!is_canonical(0), "the cockpit runs the terminal raw");
        assert!(!echoes(0), "and the kernel is not echoing over the editor");

        use crossterm::style::{Attribute, Color};
        use newt_core::tty::theme::{self, Role, Theme};
        let mut custom = Theme::builtin().overlaid(
            "test",
            &[
                (
                    Role::Thinking,
                    Color::Rgb {
                        r: 12,
                        g: 34,
                        b: 56,
                    },
                ),
                (
                    Role::AgentText,
                    Color::Rgb {
                        r: 78,
                        g: 90,
                        b: 123,
                    },
                ),
            ],
        );
        let mut thinking = custom.style(Role::Thinking);
        thinking.attributes.set(Attribute::Italic);
        custom.set_style(Role::Thinking, thinking);
        let first_style = custom.ansi(Role::Thinking);
        let answer_style = custom.ansi(Role::AgentText);
        theme::set_active(custom);
        let before_transcript = tty.painted().len();
        newt_core::tty::Notice::new(
            newt_core::tty::Level::Thinking,
            "",
            "THOUGHT_FIRST\n\nTHOUGHT_SECOND\nThought for 5s",
        )
        .emit(
            newt_core::tty::LineCaps::Own,
            newt_core::tty::Sink::Stdout,
            true,
        );
        writeln!(
            io::stdout(),
            "{}",
            newt_core::agentic::render_markdown(
                "FINAL_RESPONSE",
                newt_core::agentic::RenderOpts {
                    color: true,
                    cols: 80
                },
            )
        )
        .unwrap();
        io::stdout().flush().unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            cockpit.drain_pty().expect("drain styled transcript");
            if tty.wait_for_painted_after(
                before_transcript,
                "FINAL_RESPONSE\x1b[0m",
                Duration::from_millis(5),
            ) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "styled transcript was not painted"
            );
        }
        let painted = tty.painted();
        let transcript = &painted[before_transcript..];
        assert!(transcript.contains(&format!("{first_style}THOUGHT_FIRST\x1b[0m")));
        for thought in ["THOUGHT_SECOND", "Thought for 5s"] {
            assert!(
                transcript.contains(&format!("\x1b[3;38;2;12;34;56m{thought}\x1b[0m")),
                "thought style lost for {thought}: {transcript:?}"
            );
        }
        assert!(transcript.contains(&format!("{answer_style}FINAL_RESPONSE\x1b[0m")));

        // ---- Ctrl-C: every press trips the cancel and is counted ----
        let cancel = Arc::new(AtomicBool::new(false));
        cockpit
            .handle_request(SurfaceRequest::TurnStarted {
                cancel: Arc::clone(&cancel),
            })
            .expect("a turn starts");

        // #3781: the first model request may be silent for many seconds.
        // Show liveness before any provider bytes, yield the row to actual
        // output, and resume as soon as a complete line reaches history.
        let shown = tty.painted().len();
        cockpit.draw().unwrap();
        assert!(tty.wait_for_painted_after(shown, "working…", Duration::from_secs(2)));
        cockpit.show(b"mid-stream").unwrap();
        cockpit.draw().unwrap();
        assert_eq!(cockpit.screen.status, b"mid-stream");
        cockpit.show(b"\r\n").unwrap();
        cockpit.draw().unwrap();
        assert!(String::from_utf8_lossy(&cockpit.screen.status).contains("working…"));

        tty.type_bytes(CTRL_C);
        cockpit.poll_keys().expect("first Ctrl-C");
        assert!(
            cancel.load(Ordering::SeqCst),
            "first press trips the cancel the session races against"
        );
        // Operator-observable: this is the count the spinner reads to swap
        // its stage label, so the press is acknowledged on screen.
        assert_eq!(
            newt_core::tty::interrupt_presses(),
            1,
            "first press raises the acknowledgment the operator sees"
        );
        cockpit.draw().unwrap();
        assert!(String::from_utf8_lossy(&cockpit.screen.status).contains("interrupting…"));

        tty.type_bytes(CTRL_C);
        cockpit.poll_keys().expect("second Ctrl-C");
        // #2010: the second press is HEARD — it bumps the count the
        // spinner renders, so it is visibly different from the first
        // instead of being absorbed into a flag read after the turn.
        assert_eq!(
            newt_core::tty::interrupt_presses(),
            2,
            "the second press is acknowledged at press time"
        );

        cockpit
            .handle_request(SurfaceRequest::TurnEnded)
            .expect("the turn ends");
        cockpit.draw().unwrap();
        assert!(cockpit.screen.status.is_empty());
        assert!(
            !newt_core::tty::interrupt_pending(),
            "ending the turn clears the acknowledgment, so the next turn \
                 does not open already showing it"
        );

        // ---- a modal is visible before an answer while the cockpit owns
        //      the terminal, then focus and the draft return to chat ----
        // Push the mounted block to the bottom, then queue a chrome change
        // that grows it by one row without drawing in between. `run`
        // drains requests in exactly that order; the interaction must
        // synchronize the pending layout before reserving its own rows.
        cockpit
            .screen
            .insert_rows(vec![b"transcript row".to_vec(); 24])
            .expect("push the cockpit block to the bottom");
        cockpit.draw().expect("seat the bottom-anchored block");
        let stale_top = cockpit.screen.top;
        {
            let (editor, screen) = (&mut cockpit.editor, &mut cockpit.screen);
            editor
                .on_event(Event::Paste("draft survives".into()), screen)
                .expect("prefill the mounted draft");
        }
        let draft = cockpit.editor.draft();
        cockpit
            .handle_request(SurfaceRequest::SetBackgroundJobs(vec![
                crate::chat::BackgroundJob::start("indexing repository"),
            ]))
            .expect("queue a chrome row before the modal");
        assert!(cockpit.dirty, "the queued chrome has not drawn yet");
        let expected_status_rows = cockpit.status_rows();
        let expected_editor_rows = cockpit.editor.wanted_rows(
            cockpit.screen.cols,
            cockpit.screen.rows,
            &cockpit.surface.chrome(),
        );
        let expected_block_h =
            (expected_editor_rows + expected_status_rows).clamp(1, cockpit.screen.rows.max(1));
        let expected_top = if stale_top + expected_block_h > cockpit.screen.rows {
            cockpit.screen.rows - expected_block_h
        } else {
            stale_top
        };
        assert!(
            expected_top < stale_top,
            "the regression needs the pending chrome row to move the block: \
                 stale={stale_top}, expected={expected_top}"
        );
        let definition = crate::permissions::free_text_form("Cockpit modal visible?");
        let interaction = newt_core::interaction_surface::SurfaceInteraction::blocking(definition);
        let requested_rows = crate::interaction_view::requested_rows(
            &interaction,
            (cockpit.screen.cols, cockpit.screen.rows),
        );
        let expected_reservation =
            plan_modal_reservation(expected_top, cockpit.screen.rows, requested_rows);
        assert!(
            !expected_reservation.chat_visible,
            "the modal must occlude the composer: {expected_reservation:?}"
        );
        // Where THIS round's bytes begin. The assertions below ask what
        // the modal wrote, and the buffer also holds what everything
        // before it wrote — including, when the harness orders the two
        // serialized cockpit tests the other way round (which coverage
        // instrumentation does), the previous test's terminal RESTORE.
        // That restore legitimately re-enables line wrap, so a whole-buffer
        // scan for `EnableLineWrap` was reading another test's teardown as
        // this modal's behavior.
        // #3119: what the session printed before it asked is still unread when
        // the request arrives. The arm drains it first, so the tool-call line
        // lands above the question the closing dialog commits.
        writeln!(io::stdout(), "⚙  request_user_input:").unwrap();
        io::stdout().flush().unwrap();
        // A write that has returned is not always readable at the other end
        // of a pty yet. Wait until it is, reading nothing, so the arm's own
        // drain stays the thing under test.
        let mut pending = libc::pollfd {
            fd: cockpit.capture.master_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: poll on one descriptor the cockpit owns; readiness only.
        assert_eq!(
            unsafe { libc::poll(&mut pending, 1, 2000) },
            1,
            "the tool-call line never reached the capture"
        );
        let before_modal_round = tty.painted().len();
        let (reply, answer) = std::sync::mpsc::sync_channel(1);
        let (saw_box, while_modal) = std::thread::scope(|scope| {
            let typer = scope.spawn(|| {
                // The bottom-right corner is the final cell of the box.
                // Capture the entire initial frame BEFORE delivering input,
                // so the restored editor cannot satisfy this evidence.
                let saw_prompt = tty.wait_for_painted_after(
                    before_modal_round,
                    "visible?",
                    std::time::Duration::from_secs(2),
                );
                let prompt_end = tty.painted()[before_modal_round..]
                    .find("visible?")
                    .map_or(before_modal_round, |at| {
                        before_modal_round + at + "visible?".len()
                    });
                let saw_box = saw_prompt
                    && tty.wait_for_painted_after(
                        prompt_end,
                        "╯",
                        std::time::Duration::from_secs(2),
                    );
                let painted = tty.painted();
                tty.type_bytes(b"yes\r");
                (saw_box, painted)
            });
            cockpit
                .handle_request(SurfaceRequest::Interact {
                    interaction: Box::new(interaction),
                    reply,
                })
                .expect("present the interaction");
            typer.join().expect("prompt watcher")
        });
        assert!(
            saw_box,
            "the modal must reach the real terminal before input is sent; painted: {while_modal:?}"
        );
        let modal_delta = &while_modal[before_modal_round..];
        // The pure cleanup test pins this sequence; here the real terminal
        // must receive it before the dialog is painted.
        let erase = modal_cleanup_bytes(expected_reservation.start, cockpit.screen.rows)
            .expect("modal erase bytes");
        let erase = String::from_utf8(erase).expect("erase bytes are UTF-8");
        let erased_at = modal_delta.find(&erase).unwrap_or_else(|| {
            panic!("the modal must erase the covered composer before painting its box: {modal_delta:?}")
        });
        // screen_grid intentionally handles cursor positioning, not erase.
        // Start at the verified erase so a pending pre-modal chat repaint
        // cannot be mistaken for text still visible inside the window.
        let modal_grid = tests_pty::screen_grid(&modal_delta[erased_at..]);
        let modal_visible = modal_grid.join("\n");
        for text in ["╭", "╮", "╰", "╯", "Cockpit modal visible?"] {
            assert!(
                modal_visible.contains(text),
                "the blocking question must be enclosed and readable before input; missing {text:?}: {modal_visible}"
            );
        }
        assert!(
            !modal_visible.contains("draft survives"),
            "the normal composer must not be drawn into the blocking window: {modal_visible}"
        );
        // #3119: the border names the dialog and one legend lists the keys.
        assert!(
            !modal_visible.contains("Prompt")
                && !modal_visible.contains("Esc=back")
                && modal_visible.matches("Esc").count() == 1,
            "the boxed question says each thing once: {modal_visible}"
        );
        assert_eq!(
            answer.recv().expect("interaction answer"),
            newt_policy::HumanQuestionOutcome::Answer("yes".into())
        );
        assert_eq!(cockpit.editor.draft(), draft, "the chat draft survives");
        assert!(!cockpit.chat_inactive, "keyboard focus returns to chat");
        // The reservation was planned from the pending layout's top (`expected_top`); releasing
        // it moves the block back to where the transcript ended (#3012), not to the old top.
        assert_eq!(
            expected_reservation.transcript_end,
            expected_top.min(expected_reservation.start),
            "the pending layout is applied before modal reservation"
        );
        // #3119: the question is committed as one transcript row when its
        // dialog closes, so the block sits one row below the reclaimed top.
        let asked: u16 = 1;
        assert_eq!(
            cockpit.screen.top,
            (reclaimed_top(
                &expected_reservation,
                cockpit.screen.block_h,
                cockpit.screen.rows
            ) + asked)
                .min(cockpit.screen.rows - cockpit.screen.block_h),
            "closing the modal reclaims the rows it scrolled the transcript out of"
        );
        let provisional = tty.painted();
        let prompt_at = provisional
            .find("visible?")
            .expect("modal body reached the terminal");
        let mut show = Vec::new();
        queue!(show, crossterm::cursor::Show).expect("show-cursor bytes");
        let show = String::from_utf8(show).expect("show bytes are UTF-8");
        // #1959 (post-rebase flake): the modal's OPENING is already
        // synchronized (the observer above waits for the completed box
        // before typing), but the repaint that restores the
        // chat cursor when it CLOSES is the last thing this round
        // writes, with no synchronization point before the snapshot
        // below — unlike input, `painted()` has no way to know the
        // responder thread (which drains the pty master on its own
        // thread) has caught up with a write that already returned.
        // Proved directly, not assumed: 15 concurrent runs of this exact
        // test, 6 failed here, each truncated at a DIFFERENT byte
        // offset — the signature of a drain race, not a fixed defect.
        // Waiting for the exact evidence the assertion below checks for
        // changes WHEN it is safe to read, not WHAT is asserted.
        //
        // The dialog shows the cursor in its own frames too, so a Show after
        // the dialog's body proves nothing about the close. The row the close
        // commits (#3119) is written only by the closing repaint: wait for
        // it, then for the Show that follows it.
        let asked_row = "?  Cockpit modal visible?";
        assert!(
            tty.wait_for_painted_after(
                before_modal_round,
                asked_row,
                std::time::Duration::from_secs(2)
            ),
            "the closed dialog left no question row (waited 2s): {:?}",
            tty.painted()
        );
        let asked_at = before_modal_round
            + tty.painted()[before_modal_round..]
                .find(asked_row)
                .expect("the wait above saw the row");
        assert!(
            tty.wait_for_painted_after(asked_at, &show, std::time::Duration::from_secs(2)),
            "the chat cursor was not restored after the modal closed (waited 2s): {:?}",
            tty.painted()
        );
        let painted = tty.painted();
        let round = &painted[before_modal_round..];
        assert!(
            matches!(
                (round.find("request_user_input:"), round.find(asked_row)),
                (Some(call), Some(question)) if call < question
            ) && round.matches(asked_row).count() == 1,
            "the closed dialog leaves the tool-call line, then its question, once: {round:?}"
        );
        let mut expected_move = Vec::new();
        queue!(expected_move, MoveTo(0, expected_reservation.start))
            .expect("cursor-placement bytes");
        let expected_move = String::from_utf8(expected_move).expect("cursor bytes are UTF-8");
        assert!(
                painted[..prompt_at].contains(&expected_move),
                "the modal was not placed over the composer; expected {expected_move:?}, painted: {painted:?}"
            );
        let mut hide = Vec::new();
        queue!(hide, crossterm::cursor::Hide).expect("hide-cursor bytes");
        let hide = String::from_utf8(hide).expect("hide bytes are UTF-8");
        let before_modal = &painted[..prompt_at];
        assert!(
            before_modal.rfind(&hide) > before_modal.rfind(&show),
            "the mounted chat cursor must recede before the modal takes focus: {painted:?}"
        );
        assert!(
            painted[prompt_at..].contains(&show),
            "the chat cursor was not restored after the modal closed: {painted:?}"
        );
        let mut enable_wrap = Vec::new();
        queue!(enable_wrap, EnableLineWrap).expect("enable-wrap bytes");
        let enable_wrap = String::from_utf8(enable_wrap).expect("wrap bytes are UTF-8");
        // Held off from the modal's erase until it is answered: `modal_delta`
        // is the snapshot taken just before the answer is typed.
        assert!(
            !modal_delta[erased_at..].contains(&enable_wrap),
            "a modal must keep terminal autowrap disabled so a long answer cannot spill into chat: {:?}",
            &modal_delta[erased_at..]
        );
        // At rest the terminal must have wrap on again, or its next resize
        // truncates the transcript instead of reflowing it.
        assert!(
            painted[prompt_at..].contains(&enable_wrap),
            "autowrap must be restored once the modal closes: {:?}",
            &painted[prompt_at..]
        );

        // A slash command entered in a modal backs out to chat and leaves
        // corrective guidance in durable transcript space. The old path
        // wrote this notice through PromptWindow on the first chat row;
        // the immediate cockpit repaint then erased it.
        let slash_definition = crate::permissions::free_text_form("Slash commands stay in chat?");
        let slash_top = cockpit.screen.top;
        let slash_block_h = cockpit.screen.block_h;
        let slash_rows = cockpit.screen.rows;
        let slash_cols = cockpit.screen.cols;
        let before_slash = tty.painted().len();
        let slash_typer = tty.type_when_painted("chat?", b"/help\r");
        let (slash_reply, slash_answer) = std::sync::mpsc::sync_channel(1);
        cockpit
            .handle_request(SurfaceRequest::Interact {
                interaction: Box::new(
                    newt_core::interaction_surface::SurfaceInteraction::blocking(slash_definition),
                ),
                reply: slash_reply,
            })
            .expect("present the slash-command interaction");
        assert!(
            slash_typer.join().expect("slash prompt watcher"),
            "the slash-command prompt must be visible before input"
        );
        assert_eq!(
            slash_answer.recv().expect("slash-command outcome"),
            newt_policy::HumanQuestionOutcome::Cancelled,
            "a slash command is chat intent, not a modal answer"
        );

        let notice_row = crate::permissions::SLASH_COMMAND_PROMPT_NOTICE
            .as_bytes()
            .to_vec();
        let notice_rows = wrap_row(&notice_row, usize::from(slash_cols));
        let (committed_notice, _) =
            render_insert(slash_top, slash_block_h, slash_rows, &notice_rows)
                .expect("durable notice insertion plan");
        let committed_notice = String::from_utf8(committed_notice).expect("notice bytes are UTF-8");
        // #1959 (post-rebase flake, same shape as the cursor-restore wait
        // above): the notice-commit repaint is the last thing this round
        // writes, with no synchronization point before a snapshot taken
        // right after `handle_request` returns. Wait for the exact
        // evidence the assertion below checks for.
        assert!(
            tty.wait_for_painted_after(
                before_slash,
                &committed_notice,
                std::time::Duration::from_secs(2)
            ),
            "slash guidance was not committed above the cockpit viewport (waited 2s): {:?}",
            &tty.painted()[before_slash..]
        );
        let painted_after_slash = tty.painted();
        let slash_delta = &painted_after_slash[before_slash..];
        assert!(
            slash_delta.contains(&committed_notice),
            "slash guidance was not committed above the cockpit viewport: {slash_delta:?}"
        );
        assert_eq!(
            cockpit.editor.draft(),
            draft,
            "backing out of a modal keeps the mounted chat draft"
        );

        // #3056: a form opened by a command the operator typed takes the
        // alternate screen, however the session reads the command (it trims
        // the line). After model input, or once a turn has started, the same
        // form is a decision the session asked for and stays inline.
        for (line, turn, alternate) in [
            ("/form", false, true),
            ("  /form", false, true),
            ("what does /form do?", false, false),
            ("/form", true, false),
        ] {
            operator_typed(&mut cockpit, line);
            if turn {
                cockpit
                    .handle_request(SurfaceRequest::TurnStarted {
                        cancel: Arc::new(AtomicBool::new(false)),
                    })
                    .expect("start a turn");
            }
            let before_form = tty.painted().len();
            let typer = tty.type_when_painted("screen?", b"\x1b");
            let (form_reply, _form_answer) = std::sync::mpsc::sync_channel(1);
            cockpit
                .handle_request(SurfaceRequest::Interact {
                    interaction: Box::new(
                        newt_core::interaction_surface::SurfaceInteraction::blocking(
                            crate::permissions::free_text_form("Whose screen?"),
                        ),
                    ),
                    reply: form_reply,
                })
                .expect("present the form");
            typer.join().expect("form watcher");
            assert!(
                tty.wait_for_painted_after(
                    before_form,
                    "screen?",
                    std::time::Duration::from_secs(2)
                ),
                "the form was drawn in this round"
            );
            let form_delta = &tty.painted()[before_form..];
            assert_eq!(
                form_delta.contains("\x1b[?1049h"),
                alternate,
                "after {line:?}, during a turn: {turn}; painted: {form_delta:?}"
            );
            if turn {
                cockpit
                    .handle_request(SurfaceRequest::TurnEnded)
                    .expect("end the turn");
            }
        }

        // The modal's raw reader still composes with the cockpit's own
        // raw-mode guard. This checks termios directly, independently of
        // the visibility assertion above.
        // The integration #1770 could not prove alone: that fix made the
        // modal take raw mode from the real termios instead of crossterm's
        // global, and the cockpit is exactly the second raw-mode owner
        // that broke it. Here the cockpit genuinely holds fd 0/1.
        let window = newt_core::tty::Terminal::suspend_for_prompt(
            newt_core::tty::TerminalTaker::RichSurfaceModal,
        );
        {
            let _reader = newt_core::tty::modal_prompt_controls(&window)
                .expect("the modal takes the terminal from under the cockpit");
            assert!(
                !is_canonical(0),
                "the modal's read must be non-canonical, or a keypress \
                     waits for Enter the operator does not know to press"
            );
            assert!(
                !echoes(0),
                "the kernel must not echo the answer over the prompt"
            );
        }
        drop(window);
        // The modal restored what it found: the cockpit still has a raw
        // terminal to go on painting into.
        assert!(
            !is_canonical(0),
            "the cockpit's raw mode survives the modal"
        );

        // ---- and a PANEL is lent rows on the REAL terminal ----
        //
        // The `/backends` defect, at the level only a real terminal can
        // show it: a panel that draws to fd 1 under a mounted cockpit
        // paints into the pty CAPTURE, not onto the screen, and comes back
        // as flattened transcript rows. Nothing mocked can observe that,
        // because the mock IS the capture. Here the panel draws through the
        // window the presenter lends it, and the bytes must appear on the
        // terminal the operator is looking at.
        //
        // The painter runs on its own thread because `handle_request` PARKS
        // until the window drops — that parking is the mechanism keeping
        // two writers off one terminal, so the test has to exercise it
        // rather than sidestep it.
        let (panel_reply, panel_window) =
            std::sync::mpsc::sync_channel::<Option<crate::session_worker::PanelWindow>>(1);
        let painter = std::thread::spawn(move || {
            let window = panel_window
                .recv()
                .expect("the presenter answers the panel request")
                .expect("a mounted cockpit has rows to lend");
            let mut term = window.terminal().expect("a terminal over the lent rows");
            term.draw(|f| {
                f.render_widget(
                    ratatui::widgets::Paragraph::new("PANEL BODY ON THE REAL TERMINAL"),
                    f.area(),
                );
            })
            .expect("the panel paints");
            drop(term);
            // Dropping the window is the release; the presenter is parked
            // on it.
            drop(window);
        });
        let panel_plan = plan_modal_reservation(cockpit.screen.top, cockpit.screen.rows, 6);
        assert!(
            !panel_plan.chat_visible,
            "a blocking panel must occlude the normal composer: {panel_plan:?}"
        );
        let before_panel = tty.painted().len();
        cockpit
            .handle_request(SurfaceRequest::Panel {
                mode: PanelMode::Inline(6),
                reply: panel_reply,
            })
            .expect("the presenter lends the panel its rows");
        painter.join().expect("panel painter");
        // #1959 (same shape as the cursor-restore and notice-commit waits
        // above): `join` proves the painter's `write` returned, not that
        // the responder thread — the pty master's sole reader — has drained
        // those bytes into `painted`. This is what failed on #2069, a PR
        // that touched a command parser and the slash registry and has no
        // path to cockpit terminal ownership: the delta held the
        // reservation scroll and the chat repaint that precedes the panel,
        // and simply stopped before the panel body.
        //
        // `TERMINAL` is the LAST word the panel paints — ratatui emits
        // cells in row-major order — so once it has landed, every earlier
        // byte of this round is present by stream ordering: the other three
        // words and the presenter's reservation `MoveTo` alike. Waiting on
        // the last evidence changes WHEN the snapshot is safe to read, not
        // WHAT any assertion below demands of it.
        assert!(
            tty.wait_for_painted_after(before_panel, "TERMINAL", std::time::Duration::from_secs(2)),
            "the panel's bytes never reached the real terminal (waited 2s): {:?}",
            &tty.painted()[before_panel..]
        );
        let panel_delta = tty.painted()[before_panel..].to_string();
        // Ratatui emits a cursor move per painted run, so the body arrives
        // as words rather than one string. What matters is that they
        // arrive AT ALL (they would be swallowed by the capture) and that
        // they land in the rows the presenter reserved.
        let mut panel_move = Vec::new();
        queue!(panel_move, MoveTo(0, panel_plan.start)).expect("panel cursor bytes");
        let panel_move = String::from_utf8(panel_move).expect("panel cursor bytes are UTF-8");
        assert!(
            panel_delta.contains(&panel_move),
            "the panel must be placed in its reserved rows over chat; \
                 expected {panel_move:?}, painted: {panel_delta:?}"
        );
        for word in ["PANEL", "BODY", "REAL", "TERMINAL"] {
            assert!(
                panel_delta.contains(word),
                "the panel's bytes must reach the real terminal, not the \
                     cockpit's fd 1 capture; missing {word:?}: {panel_delta:?}"
            );
        }
        assert!(
            !cockpit.chat_inactive,
            "keyboard focus returns to chat when the panel window drops"
        );
        assert_eq!(
            cockpit.editor.draft(),
            draft,
            "the chat draft survives a panel"
        );
        assert!(
            !is_canonical(0),
            "the cockpit's raw mode survives the panel"
        );

        // ---- the rows come back on the paths nobody plans for ----
        //
        // Release-on-drop is the whole synchronization mechanism, so the
        // paths worth proving are the ones with no drawing in them at all:
        // a panel that fails before its first frame, and a session that
        // vanishes between asking for rows and taking them. Either would
        // strand the presenter parked on rows nobody will release, which
        // presents as a frozen cockpit rather than as an error.
        // Last, the same two paths for a panel the operator opened, which
        // takes the alternate screen and must leave it (#3056).
        for (mode, operator) in [
            (PanelMode::Inline(6), false),
            (PanelMode::AlternateScreen, false),
            (PanelMode::Inline(6), true),
        ] {
            if operator {
                operator_typed(&mut cockpit, "/panel");
            }
            let (early_reply, early_window) =
                std::sync::mpsc::sync_channel::<Option<crate::session_worker::PanelWindow>>(1);
            let early = std::thread::spawn(move || {
                // Took the rows, drew nothing, gave them straight back — the
                // shape of a panel whose seed was empty or whose terminal
                // failed to build.
                drop(early_window.recv().expect("the presenter answers"));
            });
            cockpit
                .handle_request(SurfaceRequest::Panel {
                    mode,
                    reply: early_reply,
                })
                .expect("an undrawn panel still returns");
            early.join().expect("early-drop panel");
            assert!(
                !cockpit.chat_inactive,
                "focus returns when a panel drops its window without drawing"
            );

            // And the session that disappears mid-ask: the reply send fails,
            // which must undo the reservation rather than park on it.
            let (orphan_reply, orphan_window) =
                std::sync::mpsc::sync_channel::<Option<crate::session_worker::PanelWindow>>(1);
            drop(orphan_window);
            cockpit
                .handle_request(SurfaceRequest::Panel {
                    mode,
                    reply: orphan_reply,
                })
                .expect("a vanished session is not a presenter error");
            assert!(
                !cockpit.chat_inactive,
                "a panel request nobody received must not leave chat dimmed"
            );
        }
        assert_eq!(
            cockpit.editor.draft(),
            draft,
            "the chat draft survives both panel failure paths"
        );
        // **The block is still LIVE after both failure paths** — it takes
        // input and paints it, rather than being stuck in the geometry the
        // failed panel reserved.
        //
        // Proven by typing something new, not by `dirty = true` + a length
        // comparison. Ratatui diffs its buffer: a redraw of unchanged
        // content emits a handful of trailing bytes and nothing else, so
        // the length check was asserting almost nothing — and what little
        // it did assert raced the responder thread's drain, which is how
        // it failed under coverage instrumentation. New text can only
        // reach the terminal through a live block, and
        // `wait_for_painted_after` reads at a point where the drain has
        // caught up.
        let before_repaint = tty.painted().len();
        {
            let (editor, screen) = (&mut cockpit.editor, &mut cockpit.screen);
            editor
                .on_event(Event::Paste(" and still alive".into()), screen)
                .expect("the mounted editor still takes input");
        }
        cockpit
            .draw()
            .expect("the cockpit still paints after a failed panel");
        assert!(
            tty.wait_for_painted_after(before_repaint, "alive", std::time::Duration::from_secs(2)),
            "the cockpit block is still live after the panel failure paths \
                 (waited 2s): {:?}",
            &tty.painted()[before_repaint..]
        );
    }

    // ---- and the terminal comes back, exactly ----
    assert!(is_canonical(0), "canonical mode restored on teardown");
    assert!(echoes(0), "echo restored on teardown");
    assert!(
        modes_equal(&before, &termios_of(0)),
        "every termios mode field restored exactly, not approximately — \
             this is the assertion an emitted-escape-bytes check cannot make; \
             differs: {}",
        mode_diff(&before, &termios_of(0))
    );
}

/// Acceptance (#1744): the same restoration through an ABNORMAL exit.
///
/// Proven against the modes guard itself rather than a second cockpit: the
/// guard is the mechanism (`Presenter::open` binds it before the fallible
/// capture install precisely so a `?` or a panic cannot strand the
/// terminal), and one cockpit per process is a harness limit, not a reason
/// to leave the unwind path unproven.
///
/// Real-PTY tier: `#[ignore]`d in the unit run (it opens a real PTY or a real
/// subprocess and races libtest under load). Grounds the presenter's mocked row-model and mode-guard tests, which cannot observe a real terminal's modes, foreground group or size.
#[serial_test::serial(tty_arbiter)]
#[test]
#[ignore = "real-PTY acceptance tier; weekly, release, and scoped PTY CI only"]
fn a_panic_restores_the_real_termios_through_the_modes_guard() {
    let _tty = TestTty::install();
    // Clear crossterm's saved-mode static FIRST. It is process-global, so
    // an earlier test in this binary may have populated it.
    //
    // #1925 is what makes this belt and braces rather than load-bearing:
    // the presenter takes raw through `RawModeGuard`, which captures the
    // real termios and never consults that static. The hazard this line
    // guards against — restoring an OLDER baseline than the one this test
    // set — is the very defect the swap removes. Kept because other tests
    // in this binary still populate the static.
    let _ = crossterm::terminal::disable_raw_mode();
    set_canonical_echo(0);
    let before = termios_of(0);

    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let result = std::panic::catch_unwind(|| {
        // Model the PRESENTER'S OWN FIELD PAIR, in its declaration order
        // (#1925). A struct, not two locals, and deliberately: struct
        // fields drop in declaration order while locals drop in REVERSE,
        // so two `let`s here would exercise the opposite order to the one
        // the presenter has and prove nothing about it.
        struct Held {
            _restore: crate::RestoreOnDrop<fn()>,
            _raw: newt_core::tty::raw_mode::RawModeGuard,
        }
        let _held = Held {
            _restore: crate::RestoreOnDrop {
                restore: restore_terminal_modes,
            },
            _raw: newt_core::tty::raw_mode::RawModeGuard::enter().expect("raw"),
        };
        assert!(!is_canonical(0), "precondition: raw mode taken");
        panic!("turn exploded while the terminal was raw");
    });
    std::panic::set_hook(hook);

    assert!(
        result.is_err(),
        "the panic must propagate, not be swallowed"
    );
    assert!(
        is_canonical(0),
        "canonical mode restored through the unwind"
    );
    assert!(echoes(0), "echo restored through the unwind");
    assert!(
        modes_equal(&before, &termios_of(0)),
        "every termios mode field restored exactly after a panic; differs: {}",
        mode_diff(&before, &termios_of(0))
    );
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 16:44 EST | Date: 2026-12-27
