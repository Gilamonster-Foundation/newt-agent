//! #3794. One disposable terminal exercises editor acceptance, real key
//! decoding, resize, independent history and plan focus and prompt priority.
use super::*;
use crate::cockpit::test_tty::TestTty;
use crate::completed_spill::CompletedSpillArchive;
use newt_core::agentic::{ActionOutcome, CompletedSpillRenderer, LiveOutputStream};
use newt_core::StepLedger;
use std::sync::mpsc::sync_channel;

/// #3806. Scrolling back must keep the earlier disclosure clickable,
/// even when more recent prompts have the same two preview lines.
/// #3781. Ground the activity-row transitions against a mounted editor.
/// Ground the two-screen prompt fit test in a real PTY resize while waiting.
#[test]
#[ignore = "real-PTY acceptance tier; weekly, release, and scoped PTY CI only"]
fn rich_prompts_plan_and_draft_keep_separate_focus() {
    crate::interaction_view_pty_test::drive_cockpit_case("rich_prompts");
}

fn set_size(cols: u16, rows: u16) {
    let size = libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: this child's test slave owns fd 0 until TestTty is dropped.
    assert_eq!(unsafe { libc::ioctl(0, libc::TIOCSWINSZ, &size) }, 0);
}

pub(super) fn resize(p: &mut Presenter, cols: u16, rows: u16) {
    set_size(cols, rows);
    tests_pty::signal_winch(std::process::id());
    let end = Instant::now() + Duration::from_secs(2);
    while (p.screen.cols, p.screen.rows) != (cols, rows) && Instant::now() < end {
        p.poll_keys().unwrap();
    }
    p.draw().unwrap();
    assert_eq!((p.screen.cols, p.screen.rows), (cols, rows));
    assert_eq!(p.screen.viewport_rect().bottom(), rows);
}

fn dialog_frame_end(paint: &str, from: usize, expected: &[&str]) -> Option<usize> {
    let update = paint.get(from..)?;
    let mut end = 0;
    for text in expected {
        end = end.max(update.find(text)? + text.len());
    }
    // Ratatui writes the cells, then hides or shows the cursor. A single
    // PTY read can end inside this draw or already include part of the next.
    let tail = &update[end..];
    ["\x1b[?25l", "\x1b[?25h"]
        .into_iter()
        .filter_map(|cursor| tail.find(cursor).map(|pos| from + end + pos + cursor.len()))
        .min()
}

/// #3806. A resize could use the rest of the inspector's preceding
/// repaint as its own or take a snapshot halfway through a later draw.
#[test]
fn dialog_replay_waits_for_one_complete_paint() {
    let back = "decision required";
    let ready = format!("{back} Long request? ╯\x1b[?25l");
    let open = &["request?", "╯"];
    assert_eq!(dialog_frame_end(back, 0, &["decision"]), None);
    let partial = format!("{ready} Long request?");
    assert_eq!(
        dialog_frame_end(&partial, 0, &["decision"]),
        Some(ready.len())
    );
    assert_eq!(dialog_frame_end(&partial, ready.len(), open), None);
    let entire = format!("{partial} ╯\x1b[?25h");
    assert_eq!(
        dialog_frame_end(&entire, ready.len(), open),
        Some(entire.len())
    );
}

/// A decision took the bottom rows of the screen: the plan and the prompt
/// went under it, and a long request covered the header too. Grounds the
/// mocked window test (`a_hosted_dialog_borrows_the_foot_of_the_transcript_window`):
/// on a real terminal the header and the draft stay painted while the
/// window is open, folded and resized, and nothing of it is left behind.
#[test]
#[ignore = "real-PTY acceptance tier; weekly, release, and scoped PTY CI only"]
fn a_decision_opens_inside_the_frame_and_the_prompt_stays_on_screen() {
    crate::interaction_view_pty_test::drive_cockpit_case("rich_dialog");
}

pub(crate) fn rich_dialog_case() {
    use newt_core::interaction_surface::SurfaceInteraction;
    let tty = TestTty::for_session();
    // The kernel signals a new size to the terminal's foreground group,
    // which is this process: once. A signal sent by hand as well could be a
    // second repaint, and a screen read in the middle of it.
    // SAFETY: fd 0 is this child's own test slave.
    assert_eq!(unsafe { libc::tcgetpgrp(0) }, unsafe { libc::getpgrp() });
    let mut p = Presenter::open(RichSurface::new(None).unwrap()).unwrap();
    p.begin_session(false).unwrap();
    let configure = |p: &mut Presenter, sticky| {
        p.session.as_mut().unwrap().signal(Signal::Configure {
            sticky,
            header: Default::default(),
            percent: 40,
            preview: 3,
            color: newt_core::ColorMode::Mono,
        });
    };
    let turn = |p: &mut Presenter| {
        p.handle_request(SurfaceRequest::TurnStarted {
            cancel: Arc::new(AtomicBool::new(false)),
        })
        .unwrap();
    };
    configure(&mut p, true);
    p.handle_request(SurfaceRequest::Startup(Signal::Finish(Phase::Ready)))
        .unwrap();
    p.capture_mouse(true).unwrap();
    // Type at the prompt until it shows: a poll can come before the keys do.
    let until = |p: &mut Presenter, keys: &[u8], reached: &dyn Fn(&Presenter) -> bool| {
        tty.type_bytes(keys);
        let end = Instant::now() + Duration::from_secs(2);
        while !reached(p) && Instant::now() < end {
            p.poll_keys().unwrap();
        }
        assert!(reached(p), "{:?}", String::from_utf8_lossy(keys));
    };
    until(&mut p, b"kept draft", &|p| p.editor.draft() == "kept draft");
    turn(&mut p);
    // The screen `rows` high, from what was painted after byte `from`.
    let grid = |from: usize, rows: u16| {
        let all = tty.painted();
        let from = (from..=all.len())
            .find(|at| all.is_char_boundary(*at))
            .unwrap();
        crate::interaction_view_pty_test::erasing_grid(&all[from..], rows.into())
    };
    let seen = |from, text: &str| tty.wait_for_painted_after(from, text, Duration::from_secs(3));
    let paint = |p: &mut Presenter| {
        p.screen.term.clear().unwrap();
        p.draw().unwrap();
        crate::interaction_view_pty_test::erasing_grid(&tty.settled(), 24).join("\n")
    };
    let row = |grid: &[String], text: &str| {
        let found = grid.iter().position(|line| line.contains(text));
        found.unwrap_or_else(|| panic!("no {text:?} in {grid:#?}"))
    };
    // What the session has written, on screen or scrolled out of it.
    let transcript = |p: &Presenter| -> Vec<Vec<u8>> {
        let older = p.screen.scrollback.older.iter();
        older.chain(&p.screen.tail).cloned().collect()
    };
    paint(&mut p);
    p.show(b"earlier reply\r\n").unwrap();
    let before = paint(&mut p);
    assert!(p.session.as_ref().unwrap().pinned());
    for text in ["earlier reply", "kept draft", "working…"] {
        assert!(before.contains(text), "no {text:?} in {before}");
    }
    let written = transcript(&p);

    // The dialog owns this thread while it is open, so another one drives
    // it: type the keys or give the terminal a new height, wait for the
    // next complete draw, then keep that screen. Esc cancels the request.
    type Step<'a> = (&'a [u8], u16, &'a [&'a str]);
    let answer_with = |p: &mut Presenter, request, steps: &[Step], answer: &[u8]| {
        let mut height = p.screen.rows;
        let mut at = tty.settled().len();
        let (reached, shots) = std::thread::scope(|scope| {
            let watcher = scope.spawn(|| {
                let mut reached = true;
                let mut shots = Vec::new();
                for &(keys, rows, texts) in steps {
                    tty.type_bytes(keys);
                    if rows != height {
                        set_size(80, rows);
                    }
                    let budget = if shots.is_empty() {
                        crate::interaction_view_pty_test::REACH_TIMEOUT
                    } else {
                        Duration::from_secs(3)
                    };
                    // #3806. Test the markers and read the grid from the
                    // same frame. A later redraw may already be clearing it.
                    let start = Instant::now();
                    let (paint, end) = loop {
                        let paint = tty.painted();
                        if let Some(end) = dialog_frame_end(&paint, at, texts) {
                            break (paint, end);
                        }
                        if start.elapsed() >= budget {
                            reached = false;
                            let end = paint.len();
                            break (paint, end);
                        }
                        std::thread::sleep(Duration::from_millis(5));
                    };
                    let from = if rows < height { at } else { 0 };
                    shots.push(crate::interaction_view_pty_test::erasing_grid(
                        &paint[from..end],
                        rows.into(),
                    ));
                    if !reached {
                        break;
                    }
                    (at, height) = (end, rows);
                }
                tty.type_bytes(if reached { answer } else { b"\x1b" });
                (reached, shots)
            });
            p.handle_request(request).unwrap();
            watcher.join().unwrap()
        });
        assert!(
            reached,
            "waiting for {:?} in {shots:#?}",
            steps[shots.len() - 1].2
        );
        assert_eq!((p.hosted_rows(), p.chat_inactive), (0, false));
        assert_eq!(p.editor.draft(), "kept draft");
        assert_eq!(p.screen.viewport_rect().bottom(), p.screen.rows);
        shots
    };
    let ask = |p: &mut Presenter, request, steps: &[Step]| answer_with(p, request, steps, b"\x1b");
    // Header, dialog and draft in that order, all on screen, and no working
    // row: the turn waits on the operator.
    let framed = |grid: &[String], title| {
        let places = ["Newt", title, "╯", "kept draft"].map(|text| row(grid, text));
        assert!(places.is_sorted(), "{places:?} in {grid:#?}");
        assert!(!grid.join("\n").contains("working…"), "{grid:#?}");
    };
    // A decision or a question, and where its answer arrives.
    let interact = |form| {
        let (reply, answer) = sync_channel(1);
        let interaction = Box::new(form);
        (SurfaceRequest::Interact { interaction, reply }, answer)
    };
    // Folded, a request keeps one row and the transcript has the others.
    let folded = |grid: &[String], title, last| {
        let places = ["Newt", last, "F6 expand", "kept draft"].map(|text| row(grid, text));
        assert!(places.is_sorted(), "{places:?} in {grid:#?}");
        assert_eq!(places[1] + 1, places[2], "{grid:#?}");
        assert!(!grid.join("\n").contains(title), "{grid:#?}");
    };
    let cancelled = newt_policy::HumanQuestionOutcome::Cancelled;
    let (open, f6): (&[&str], &[u8]) = (&["request?", "╯"], b"\x1b[17~");

    let choice = || {
        interact(crate::permissions::choice_form(
            "Hosted request?",
            &newt_policy::permissions::PUBLICATION_CHOICES,
        ))
    };

    // A short transcript: the frame moves to the reader's screen and back.
    // Ctrl-Z gives the request the whole body under a one-row header. The
    // row a fold leaves is no size to zoom from. A terminal too short for
    // the frame gives the request its bottom rows, as before, and the frame
    // hosts it again once there is room.
    let steps: &[Step] = &[
        (b"", 24, open),
        (f6, 24, &["F6 expand"]),
        (b"\x1a\x1b[17~", 24, open),
        (b"\x1a", 24, open),
        (b"\x1a", 24, open),
        (b"", 10, open),
        (b"", 24, open),
    ];
    let (request, answer) = choice();
    let shots = ask(&mut p, request, steps);
    assert_eq!(answer.recv().unwrap(), cancelled);
    let span = |shot: usize| ["Pending request", "╯"].map(|text| row(&shots[shot], text));
    for shot in [0, 2, 4, 6] {
        framed(&shots[shot], "Pending request");
        assert_eq!(span(shot), span(0), "shot {shot}: {shots:#?}");
    }
    let (whole, usual) = (span(3), span(0));
    assert!(whole[0] == 1 && whole[1] >= usual[1], "{:#?}", shots[3]);
    folded(&shots[1], "request?", "earlier reply");
    let reply = [0, 1, 2, 6].map(|shot| row(&shots[shot], "earlier reply"));
    assert!(reply[0] < reply[1], "{reply:?} in {shots:#?}");
    assert_eq!([reply[2], reply[3]], [reply[0]; 2], "{shots:#?}");
    assert!(p.screen.inspection.is_none());
    // While the terminal was short the request sat on the primary screen.
    // History is painted there again before the frame leaves it for the
    // reader's. Read the stream: this grid does not follow the line shifts
    // that park the primary screen.
    let all = tty.settled();
    let hosted = &all[..all.rfind("\x1b[?1049h").unwrap()];
    let last = |text| hosted.rfind(text).expect(text);
    assert!(last("earlier reply") > last("request?"));
    let after = paint(&mut p);
    for text in ["Newt", "kept draft", "working…"] {
        assert!(after.contains(text), "no {text:?} in {after}");
    }
    assert!(!after.contains('╯'), "{after}");
    assert_eq!(transcript(&p), written, "the dialog is not transcript");

    // A request shared with a browser is read by the session's own thread.
    // It folds and follows the terminal like any other.
    let form = crate::permissions::choice_form(
        "Shared request?",
        &newt_policy::permissions::PUBLICATION_CHOICES,
    );
    let mode = PanelMode::Transcript(crate::interaction_view::requested_rows(&form, (80, 24)));
    let (reply, lent) = sync_channel::<Option<crate::session_worker::PanelWindow>>(1);
    let steps: &[Step] = &[
        (b"", 24, open),
        (f6, 24, &["F6 expand"]),
        (f6, 24, open),
        (b"", 22, open),
    ];
    let shots = std::thread::scope(|scope| {
        scope.spawn(move || {
            use newt_core::tty::ControlReader as _;
            let window = lent.recv().unwrap().unwrap();
            let mut layouts = crate::interaction_view::Layouts::new(&form);
            let windows = layouts.open();
            let reader = crate::interaction_view::reader_for_shared_decision;
            let mut reader = reader(Some(&window), &form, &windows).unwrap();
            while reader.poll(Duration::from_millis(250)).unwrap().is_none() {}
        });
        ask(&mut p, SurfaceRequest::Panel { mode, reply }, steps)
    });
    for shot in [0, 2, 3] {
        framed(&shots[shot], "Pending request");
    }
    folded(&shots[1], "request?", "earlier reply");
    resize(&mut p, 80, 24);

    // The operator reads the plan or the history when a request arrives.
    // The frame hosts it all the same, beside the newest output, also after
    // a spell on a terminal too short for that. What they were reading has
    // the keys again when it closes.
    let ledger = Arc::new(newt_core::SessionStepLedger::default());
    p.handle_request(SurfaceRequest::Startup(Signal::Plan(
        crate::cockpit::session::plan::reader(ledger.clone()),
    )))
    .unwrap();
    ledger.set_plan(&["read".into(), "write".into()]);
    p.draw().unwrap();
    let inspecting = |p: &Presenter| p.session.as_ref().unwrap().inspecting();
    for key in [b"\x1b[18~", b"\x1b[17~"] {
        until(&mut p, key, &inspecting);
        p.draw().unwrap();
        let (request, answer) = choice();
        let shots = ask(
            &mut p,
            request,
            &[(b"", 24, open), (b"", 10, open), (b"", 24, open)],
        );
        assert_eq!(answer.recv().unwrap(), cancelled);
        for shot in [&shots[0], &shots[2]] {
            framed(shot, "Pending request");
            assert!(row(shot, "earlier reply") < row(shot, "Pending request"));
            assert!(row(shot, "Plan 0/2") > row(shot, "╯"));
        }
        assert!(inspecting(&p));
        until(&mut p, b"\x1b", &|p| !inspecting(p));
        p.draw().unwrap();
    }
    ledger.clear();
    p.draw().unwrap();

    // A request taller than the terminal is cut short there. It is measured
    // again when the terminal grows, unless its corner was dragged: that is a
    // choice of size, and the rows around the window stay as they are. The
    // corner of its inspector is not.
    let reasons = (1..=22)
        .map(|n| format!("\nreason {n}"))
        .collect::<String>();
    let long = |p: &mut Presenter, steps: &[Step]| {
        let (request, answer) = interact(crate::permissions::choice_form(
            &format!("Long request?{reasons}"),
            &newt_policy::permissions::PUBLICATION_CHOICES,
        ));
        let shots = ask(p, request, steps);
        assert_eq!(answer.recv().unwrap(), cancelled);
        framed(shots.last().unwrap(), "Pending request");
        resize(p, 80, 24);
        shots
    };
    let whole = |grid: &[String]| grid.join("\n").contains("reason 22");
    let lent = |grid: &[String]| row(grid, "kept draft") - row(grid, "Pending request");
    let drag = |grid: &[String]| {
        let y = row(grid, "◢╯");
        let x = grid[y].chars().position(|c| c == '◢').unwrap();
        let (from, to) = (format!("{};{}", x + 1, y + 1), format!("{x};{y}"));
        format!("\x1b[<0;{from}M\x1b[<32;{to}M\x1b[<0;{to}m")
    };
    // Only changed cells are painted, so the text to wait for must replace
    // another in full. The inspector's is on its last row: its title has
    // the word that `back` waits for.
    let inspect: Step = (b"\x1bOS", 24, &["Esc back"]);
    let (back, grow): (Step, Step) = ((b"\x1b", 24, &["decision"]), (b"", 40, open));
    let shots = long(&mut p, &[(b"", 24, open), inspect, back, grow]);
    assert!(!whole(&shots[0]) && whole(&shots[3]), "{shots:#?}");
    let (corner, inspectors) = (drag(&shots[0]), drag(&shots[1]));
    let rows = lent(&shots[0]);
    let dragged = (corner.as_bytes(), 24, &["╯"][..]);
    let shots = long(&mut p, &[(b"", 24, open), dragged, grow]);
    assert!(!whole(&shots[2]) && lent(&shots[2]) == rows, "{shots:#?}");
    let dragged = (inspectors.as_bytes(), 24, &["╯"][..]);
    let shots = long(&mut p, &[(b"", 24, open), inspect, dragged, back, grow]);
    assert!(whole(&shots[4]), "{shots:#?}");

    // The reader shows no unfolded excerpt, so one is folded for a window.
    let archive = Arc::new(CompletedSpillArchive::default());
    let body = (1..=100).map(|n| format!("{n}\n")).collect::<String>();
    let kept = archive.retain(&body).unwrap();
    p.handle_request(SurfaceRequest::SetSpillArchive(archive))
        .unwrap();
    let marker = format!("▲ 98 lines hidden  [/spill open [{}]]", kept.tail());
    p.show(format!("▒ 1\r\n{marker}\r\n▓ 100\r\n").as_bytes())
        .unwrap();
    p.draw().unwrap();
    until(&mut p, b"\x1bOS", &|p| !p.screen.open.is_empty());
    let rows = p.take_modal_rows(12, true).unwrap();
    assert!(p.hosting() && p.screen.open.is_empty());
    p.finish_modal(Some(rows)).unwrap();

    // The working row goes while a window is hosted. The row it leaves is
    // enough for a taller header at 21 rows, and for the whole sub-agent list
    // at 16: a window measured before that covered part of the frame.
    let roster = newt_core::agentic::roster::Roster::monotonic();
    p.handle_request(SurfaceRequest::SetAgents(
        crate::session_view::SessionMembers::new(roster.clone()),
    ))
    .unwrap();
    let mut agents = Vec::new();
    for (height, asked, team) in [(21, 12, 0), (16, 6, 4)] {
        agents.extend((0..team).map(|n| roster.start(&format!("agent{n}"), None, "reads")));
        resize(&mut p, 80, height);
        let from = tty.settled().len();
        let rows = p.take_modal_rows(asked, true).unwrap();
        let area = p.lent_area(&rows);
        let header = p.session.as_ref().unwrap().top_rows();
        assert!(p.hosting(), "{height} rows");
        assert!(
            header <= area.y && area.bottom() <= p.screen.top,
            "{height} rows: {area:?} under {header} and above {}",
            p.screen.top
        );
        // A terminal that reads the mode as it narrows (`WrapFence`) crops
        // what it cannot wrap.
        let all = tty.settled();
        assert!(all.rfind("\x1b[?7h") > all.rfind("\x1b[?7l"));
        let shown = grid(from, height);
        let lent = &shown[usize::from(area.y)..usize::from(area.bottom())];
        assert!(lent.iter().all(|line| line.trim().is_empty()), "{shown:#?}");
        assert!(row(&shown, "Newt") < area.y.into(), "{shown:#?}");
        assert!(
            row(&shown, "kept draft") >= area.bottom().into(),
            "{shown:#?}"
        );
        p.finish_modal(Some(rows)).unwrap();
    }
    drop(agents);
    resize(&mut p, 80, 24);

    // A terminal sends the alternate screen a wheel nobody asked it to
    // report as arrow keys, and those move a permission selection. Without
    // the mouse a request keeps to the primary screen.
    p.hand_back_mouse().unwrap();
    let rows = p.take_modal_rows(12, true).unwrap();
    assert!(rows.reservation.is_some() && !p.hosting());
    p.finish_modal(Some(rows)).unwrap();

    // A panel the operator opened at the idle prompt had the alternate
    // screen to itself, blank above its rows. It is hosted, with or without
    // the mouse, and fills the rows it has there, on a wider terminal too.
    // It follows the terminal out of the frame and back at the height it
    // last asked for.
    p.handle_request(SurfaceRequest::TurnEnded).unwrap();
    p.serving_command = true;
    p.draw().unwrap();
    let (reply, lent) = sync_channel::<Option<crate::session_worker::PanelWindow>>(1);
    let (areas, shown) = std::thread::scope(|scope| {
        let (grid, seen, tty) = (&grid, &seen, &tty);
        let panel = scope.spawn(move || {
            let window = lent.recv().unwrap().unwrap();
            let mut areas = vec![window.area()];
            let mut at = tty.painted().len();
            // It clears its rows when it closes: look before that.
            let operator = scope.spawn(move || {
                let shown = [80, 100].map(|cols| {
                    set_size(cols, 24);
                    let drawn = seen(at, "╯");
                    at = tty.painted().len();
                    (cols, drawn, grid(0, 24))
                });
                tty.type_bytes(b"\x1b");
                shown
            });
            let mut lines = crate::lines_panel::LinesPanel::new("panel", vec!["a row".into()]);
            crate::panel::drive(&mut lines, 10, Some(&window)).unwrap();
            let shown = operator.join().unwrap();
            areas.push(window.area());
            for (height, asked) in [(10, None), (10, Some(5)), (24, None)] {
                set_size(80, height);
                window.remeasure(asked);
                areas.push(window.area());
            }
            (areas, shown)
        });
        let mode = PanelMode::Inline(10);
        p.handle_request(SurfaceRequest::Panel { mode, reply })
            .unwrap();
        panel.join().unwrap()
    });
    let foot = p.screen.top;
    let places = [
        (80, foot - 10, 10),
        (100, foot - 10, 10),
        (80, 0, 10),
        (80, 5, 5),
        (80, foot - 5, 5),
    ];
    let places = places.map(|(cols, y, height)| Rect::new(0, y, cols, height));
    assert_eq!(areas, places);
    let edges = [foot - 10, foot - 1].map(usize::from);
    for (cols, drawn, shown) in shown {
        assert!(drawn, "{shown:#?}");
        assert_eq!(["╭", "╯"].map(|text| row(&shown, text)), edges);
        // Its right edge, which is three columns short of the terminal's.
        let edge = shown[edges[0]].trim_end().chars().count();
        assert_eq!(edge + 3, usize::from(cols), "{shown:#?}");
        assert!(row(&shown, "Newt") < edges[0], "{shown:#?}");
        assert!(row(&shown, "kept draft") > edges[1], "{shown:#?}");
    }
    assert!(!p.hosting());

    // Without a pinned header there is no frame to host in: the panel
    // keeps its screen, and a request in a turn the rows under the transcript.
    configure(&mut p, false);
    paint(&mut p);
    let rows = p.take_modal_rows(10, true).unwrap();
    assert!(rows.alternate.is_some());
    p.finish_modal(Some(rows)).unwrap();
    // On that screen a dialog painted over what a fold or a resize had
    // left of it.
    let steps: &[Step] = &[
        (b"", 24, open),
        (f6, 24, &["F6 expand"]),
        (f6, 24, open),
        (b"", 20, open),
        (b"", 24, open),
    ];
    let (request, answer) = choice();
    let shots = ask(&mut p, request, steps);
    assert_eq!(answer.recv().unwrap(), cancelled);
    for (shot, titles, borders) in [(1, 0, 0), (2, 1, 1), (3, 1, 1), (4, 1, 1)] {
        let count = |text: &str| shots[shot].iter().filter(|l| l.contains(text)).count();
        let found = (count("Hosted request?"), count("╯"));
        assert_eq!(found, (titles, borders), "{:#?}", shots[shot]);
    }
    p.serving_command = false;
    let rows = p.take_modal_rows(10, true).unwrap();
    assert!(rows.reservation.is_some() && !p.hosting());
    p.finish_modal(Some(rows)).unwrap();
    configure(&mut p, true);
    p.capture_mouse(true).unwrap();

    // A transcript longer than the window is already in the reader. A
    // question has no size of its own to ask for: on a shorter terminal it
    // re-seated itself on the bottom rows, over the prompt. The frame
    // measures it again, as it does a decision.
    let history = (1..=40)
        .map(|n| format!("history {n:02}\r\n"))
        .collect::<String>();
    p.show(history.as_bytes()).unwrap();
    paint(&mut p);
    assert!(p.screen.inspection.is_some());
    // The scrollbar's thumb, above its lower arrow, held while a window
    // opens: the window takes the release, so a later move is no drag. The
    // wheel after it moves up from the live end, not from where it led.
    let mouse = |button: u8, row: u16| format!("\x1b[<{button};80;{row}M");
    let reading = |p: &Presenter| p.screen.scrollback.reading();
    let (thumb, header) = (p.screen.top - 1, p.session.as_ref().unwrap().top_rows());
    let drag = mouse(32, header + 2);
    until(&mut p, (mouse(0, thumb) + &drag).as_bytes(), &reading);
    until(&mut p, mouse(32, thumb).as_bytes(), &|p| !reading(p));
    let rows = p.take_modal_rows(12, true).unwrap();
    p.finish_modal(Some(rows)).unwrap();
    p.draw().unwrap();
    until(&mut p, (drag + &mouse(64, header + 2)).as_bytes(), &reading);
    p.draw().unwrap();
    let (_, foot, ..) = p.screen.scrollback.page.last().unwrap();
    assert_eq!(String::from_utf8_lossy(foot), "history 39");
    until(&mut p, b"\x1b", &|p| !reading(p));
    turn(&mut p);

    // An approval owns the proposed steps. Its fixed choices must
    // survive both a scroll through the steps and one through the prose.
    let mut steps: Vec<_> = (1..20).map(|n| format!("review step {n:02}")).collect();
    steps.push("FINAL VALIDATION".into());
    ledger.set_plan(&steps);
    resize(&mut p, 80, 42);
    let mount = ledger.display_plan().0;
    p.handle_request(SurfaceRequest::Startup(Signal::ProposedPlan(mount)))
        .unwrap();
    let proposal = || {
        interact(crate::permissions::choice_form(
            "Approve the proposed work?",
            newt_core::agentic::PLAN_APPROVAL_CHOICES,
        ))
    };
    // Cursor movement can split a phrase in the PTY byte stream. Wait
    // for a word and the frame edge, then check the full text on the grid.
    let (request, answer) = proposal();
    let shots = ask(
        &mut p,
        request,
        &[
            (b"", 42, &["work?", "╯"]),
            (b"\x1b[<64;14;10M", 42, &["history 39"]),
            (b"\x1b[6;2~", 42, &["history 40"]),
            (b"\x1b[6~\x1b[6~\x1b[6~\x1b[6~", 42, &["FINAL"]),
        ],
    );
    assert_eq!(answer.recv().unwrap(), cancelled);
    let shot = &shots[0];
    for frame in &shots {
        framed(frame, "Pending request");
        assert!(frame.join("\n").contains("> [y]es"), "{frame:#?}");
    }
    assert!(!shots[1].join("\n").contains("history 40"), "{shots:#?}");
    assert!(row(&shots[1], "history 39") < row(&shots[1], "Pending request"));
    assert!(row(&shots[3], "FINAL VALIDATION") < row(&shots[3], "╯"));
    assert!(row(shot, "Approve the proposed work?") < row(shot, "review step 01"));
    assert!(row(shot, "review step 01") < row(shot, "╯"), "{shot:#?}");
    assert!(shot.join("\n").contains("Shift+PgUp/PgDn"), "{shot:#?}");
    assert!(!shot.join("\n").contains("Plan 0/20"), "{shot:#?}");
    paint(&mut p);
    assert!(
        !grid(0, 42).join("\n").contains("review step"),
        "a cancellation released the plan"
    );
    let (request, answer) = proposal();
    let reopened = answer_with(
        &mut p,
        request,
        &[
            (b"", 42, &["review", "╯"]),
            (f6, 42, &["F6 expand"]),
            (f6, 42, &["review", "╯"]),
        ],
        b"\r",
    );
    for frame in [&reopened[0], &reopened[2]] {
        assert!(row(frame, "review step 01") < row(frame, "╯"));
    }
    assert_eq!(
        answer.recv().unwrap(),
        newt_policy::HumanQuestionOutcome::Answer("yes".into())
    );
    assert!(!transcript(&p)
        .iter()
        .any(|row| String::from_utf8_lossy(row).contains("review step")));
    p.handle_request(SurfaceRequest::Startup(Signal::ApprovedPlan(mount)))
        .unwrap();
    p.draw().unwrap();
    tty.settled();
    assert!(grid(0, 42).join("\n").contains("Plan 0/20"));
    resize(&mut p, 80, 24);
    ledger.clear();
    p.draw().unwrap();

    paint(&mut p);
    let question: &[&str] = &["Typed request?", "╯"];
    let form = SurfaceInteraction::blocking(crate::permissions::free_text_form("Typed request?"));
    let (request, answer) = interact(form);
    let shots = ask(&mut p, request, &[(b"", 24, question), (b"", 20, question)]);
    assert_eq!(answer.recv().unwrap(), cancelled);
    framed(&shots[0], " question ");
    framed(&shots[1], " question ");
    assert_eq!((p.screen.cols, p.screen.rows), (80, 20));
    assert!(p.screen.inspection.is_some());

    // So did a clarification, which reads its own keys: the same rows, the
    // same fold, and the same measure when the terminal grows back.
    let (reply, answer) = sync_channel(1);
    let request = SurfaceRequest::PresentClarification {
        batch: "Clarified request?".into(),
        options: vec!["keep it".into(), "rebuild it".into()],
        prompt: String::new(),
        color: false,
        verbose: false,
        reply,
    };
    let steps: &[Step] = &[
        (b"", 20, open),
        (b"", 24, open),
        (f6, 24, &["F6 expand"]),
        (f6, 24, open),
    ];
    let shots = ask(&mut p, request, steps);
    assert!(matches!(answer.recv().unwrap(), Ok(ReadOutcome::Line(line)) if line.is_empty()));
    for shot in [0, 1, 3] {
        framed(&shots[shot], "Pending request");
    }
    folded(&shots[2], "Clarified request?", "Typed request?");
    assert_eq!((p.screen.cols, p.screen.rows), (80, 24));
    let after = paint(&mut p);
    for text in ["Newt", "history 40", "kept draft", "working…"] {
        assert!(after.contains(text), "no {text:?} in {after}");
    }
    assert!(!after.contains('╯'), "{after}");

    // On the primary screen the terminal shrinks under a request. Closing
    // it used to leave a hole of its height in the transcript, on top of
    // the blank rows a shrinking header leaves by itself.
    p.hand_back_mouse().unwrap();
    resize(&mut p, 80, 20);
    let shrink_alone = p.screen.padding;
    resize(&mut p, 80, 24);
    p.show(history.as_bytes()).unwrap();
    p.draw().unwrap();
    assert_eq!(p.screen.padding, 0);
    let (request, answer) = choice();
    ask(&mut p, request, &[(b"", 24, open), (b"", 20, open)]);
    assert_eq!(answer.recv().unwrap(), cancelled);
    p.draw().unwrap();
    assert!(p.screen.padding <= shrink_alone, "{}", p.screen.padding);
    p.finish().unwrap();
}

pub(crate) fn rich_prompts_case() {
    let tty = TestTty::for_session();
    let mut p = Presenter::open(RichSurface::new(None).unwrap()).unwrap();
    p.begin_session(false).unwrap();
    // The first part exercises the opt-in pinned reader. Later the same
    // terminal returns to Docked with its draft still in place.
    p.handle_request(SurfaceRequest::Startup(Signal::Configure {
        sticky: true,
        header: Default::default(),
        percent: 40,
        preview: 3,
        color: newt_core::ColorMode::Never,
    }))
    .unwrap();
    let a = Arc::new(CompletedSpillArchive::default());
    p.handle_request(SurfaceRequest::SetSpillArchive(a.clone()))
        .unwrap();
    let ledger = Arc::new(newt_core::SessionStepLedger::default());
    p.handle_request(SurfaceRequest::Startup(Signal::Plan(
        crate::cockpit::session::plan::reader(ledger.clone()),
    )))
    .unwrap();
    p.handle_request(SurfaceRequest::Startup(Signal::Finish(Phase::Ready)))
        .unwrap();
    // A resize at the ready prompt used to archive the full logo and
    // every unused row before Initialization. Keep this transient view
    // separate until the first real transcript write.
    p.capture_mouse(true).unwrap();
    p.draw().unwrap();
    assert!(
        p.screen.inspection.is_some(),
        "the ready screen can leak on shrink"
    );
    resize(&mut p, 80, 16);
    resize(&mut p, 80, 24);
    p.capture_mouse(false).unwrap();
    p.draw().unwrap();
    assert!(p.screen.inspection.is_none());
    let keys = |p: &mut Presenter, bytes: &[u8]| {
        tty.type_bytes(bytes);
        p.poll_keys().unwrap();
    };
    let paint = |p: &mut Presenter| {
        let from = tty.painted().len();
        p.draw().unwrap();
        assert!(tty.wait_for_painted_after(from, "\x1b[?2026l", Duration::from_secs(2)));
        crate::interaction_view_pty_test::erasing_grid(&tty.painted(), 24).join("\n")
    };
    let log = a.enable_history();
    let (tx, rx) = sync_channel(1);
    drop(rx);
    p.pending_read = Some(tx);
    keys(&mut p, b"  check both runners  \r");
    assert_eq!(p.editor.draft(), "  check both runners  ");
    assert!(log.entries().is_empty());

    let (tx, rx) = sync_channel(1);
    p.pending_read = Some(tx);
    keys(&mut p, b"\r");
    assert!(matches!(rx.try_recv(), Ok(Ok(ReadOutcome::Line(s))) if s=="  check both runners  "));
    assert!(p.editor.draft().is_empty());
    assert_eq!(log.entries().len(), 1);

    // #3781. A complete first-turn warning used to erase the only cue
    // while the session prepared context. A provider update or partial
    // answer takes priority. The fallback belongs to no transcript row.
    p.handle_request(SurfaceRequest::TurnStarted {
        cancel: Arc::new(AtomicBool::new(false)),
    })
    .unwrap();
    assert!(paint(&mut p).contains("working…"));
    p.show(b"warning: using a summarizer override\r\n\x1b[0m")
        .unwrap();
    // The host reclaims its scrollbar column after the first submission.
    // A short conversation must stay on the primary screen across ticks.
    assert_eq!(p.screen.scrollback.documents[0].original_width, 79);
    resize(&mut p, 79, 24);
    let preparing = paint(&mut p);
    assert!(p.screen.inspection.is_none(), "reopened the reader");
    assert!(preparing.contains("working…"), "{preparing}");
    resize(&mut p, 80, 24);
    for (bytes, visible) in [
        ("\r\x1b[2Kwaiting for fixture", "waiting for fixture"),
        ("\r\x1b[Kfirst token", "first token"),
    ] {
        p.show(bytes.as_bytes()).unwrap();
        p.draw().unwrap();
        assert_eq!(p.screen.status, visible.as_bytes());
    }
    p.show(b"\r\n").unwrap();
    p.handle_request(SurfaceRequest::TurnEnded).unwrap();
    p.draw().unwrap();
    assert!(p.screen.status.is_empty());
    assert!(!p
        .screen
        .tail
        .iter()
        .any(|r| String::from_utf8_lossy(r).contains("working")));

    let large = (1..=200)
        .map(|i| format!("paste {i:03}"))
        .collect::<Vec<_>>()
        .join("\n");
    // A 200-line paste fills the macOS PTY before a synchronous write
    // returns. The decoder can also wait for the closing bracket. Run
    // the terminal and the presenter concurrently as in a live session.
    std::thread::scope(|scope| {
        scope.spawn(|| {
            tty.type_bytes(b"\x1b[200~");
            for chunk in large.as_bytes().chunks(256) {
                tty.type_bytes(chunk);
            }
            tty.type_bytes(b"\x1b[201~");
        });
        let end = Instant::now() + Duration::from_secs(2);
        while p.editor.draft().is_empty() && Instant::now() < end {
            p.poll_keys().unwrap();
        }
        // The first visible change must be one complete paste (#3794).
        assert_eq!(p.editor.draft(), large);
    });
    p.draw().unwrap();
    assert_eq!(p.editor.draft(), large);
    assert_eq!(p.screen.viewport_rect().bottom(), 24);
    keys(&mut p, b"\r");
    // A narrow resize while the send is still in the queue must keep
    // an editor and leave room for the pending-count indicator.
    resize(&mut p, 9, 6);
    resize(&mut p, 80, 24);
    assert_eq!(p.queued.pop(), Some(large));
    p.sync_queued();
    assert!(p.editor.draft().is_empty());
    let preview = paint(&mut p);
    assert!(
        preview.contains("▸ more...") && !preview.contains("paste 004"),
        "{preview}"
    );
    keys(&mut p, b"\x1b[17~\x1b[C");
    let first = paint(&mut p);
    assert!(
        first.contains("paste 001") && first.contains("paste 006"),
        "{first}"
    );
    // The full pinned header leaves 13 rows per page on this terminal.
    for _ in 0..15 {
        keys(&mut p, b"\x1b[6~");
    }
    let last = paint(&mut p);
    assert!(last.contains("paste 200"), "{last}");
    resize(&mut p, 36, 13);
    resize(&mut p, 80, 24);
    keys(&mut p, b"\x1b[D");
    let folded = paint(&mut p);
    assert!(folded.contains("▸ more..."), "{folded}");
    keys(&mut p, b"\r");
    let reopened = paint(&mut p);
    assert!(reopened.contains("paste 200"), "{reopened}");
    keys(&mut p, b"\x1b[D\x1b[F\x1b");
    assert_eq!(log.entries().len(), 2);
    assert_eq!(p.queued.len(), 0);
    assert!(!p.session.as_ref().unwrap().inspecting());

    let result = |ok| ActionOutcome::Returned {
        ok,
        execution: None,
        exit_code: Some(if ok { 0 } else { 101 }),
    };
    let failed = a.begin_action(None, "run_command", "cargo test").unwrap();
    failed.complete(result(false), &"first failure\n".repeat(50), None);
    let older = a.begin_action(None, "run_command", "retry").unwrap();
    let newer = a.begin_action(None, "read_file", "build.yml").unwrap();
    older.start(2);
    older.write(2, LiveOutputStream::Stdout, b"retry running\n");
    ledger.set_plan(&(1..=17).map(|i| format!("task {i}")).collect::<Vec<_>>());
    p.draw().unwrap();
    keys(&mut p, b"next draft\x1b[D\x1b[D\x1b[D\x1b[D\x1b[D");
    keys(&mut p, b"\x1b[17~\x1b[Z\x1b[Z\x1b[C");
    p.draw().unwrap();
    keys(&mut p, b"\x1b[6~\x1b[18~\x1b[C\x1b[5~");
    let before = paint(&mut p);
    assert!(
        before.contains("Plan 0/17") && before.contains("first failure"),
        "{before}"
    );
    // A permission prompt takes the actual stdin lease over an inspector.
    // The presenter must leave its answer untouched and keep both offsets.
    {
        let window = newt_core::tty::Terminal::suspend_for_prompt_to(
            p.screen.tty.try_clone().unwrap(),
            newt_core::tty::TerminalTaker::PermissionAuthorization,
        );
        window.ask("Allow fixture? [y/N] ").unwrap();
        assert!(newt_core::tty::prompt_stdin_active());
        keys(&mut p, b"n\n");
        // The approval window owns canonical input until it drops.
        assert_eq!(window.read_line().unwrap().trim_end(), "n");
    }
    newer.complete(result(true), "contents", None);
    ledger.advance();
    older.complete(result(true), "42 passed", None);
    let after = paint(&mut p);
    assert!(
        after.contains("Plan 1/17") && after.contains("first failure"),
        "{after}"
    );
    assert_eq!(p.editor.draft(), "next draft");
    keys(&mut p, b"\x1b");
    assert!(p.session.as_ref().unwrap().inspecting());
    keys(&mut p, b"\x1b[F\x1b");
    keys(&mut p, b"my ");
    assert_eq!(p.editor.draft(), "next my draft");
    keys(&mut p, b"\x1b[18~");
    ledger.clear();
    p.draw().unwrap();
    assert!(!p.session.as_ref().unwrap().inspecting());
    assert_eq!(p.queued.len(), 0);
    // A prompt click used to be offered only to transcript folds. From
    // history, click between two words and type without sending a turn.
    p.capture_mouse(true).unwrap();
    keys(&mut p, b"\x1b[17~");
    assert!(p.session.as_ref().unwrap().inspecting());
    let frame = paint(&mut p);
    let (row, before) = frame
        .lines()
        .enumerate()
        .find_map(|(row, line)| {
            line.split_once("next my draft")
                .map(|(before, _)| (row + 1, before))
        })
        .expect("the draft stays visible while inspecting");
    let col = newt_core::tty::str_width(before) + "next ".len() + 1;
    let click = format!("\x1b[<0;{col};{row}M\x1b[<0;{col};{row}mown ");
    keys(&mut p, click.as_bytes());
    assert!(!p.session.as_ref().unwrap().inspecting());
    assert_eq!(p.editor.draft(), "next own my draft");
    assert_eq!(p.queued.len(), 0);
    p.show(b"reply once\r\n").unwrap();
    p.show(b"another line\r\n").unwrap();
    // A resize can move a row from the visible primary suffix into
    // the older part of the same bounded transcript. Count both.
    let tail = p
        .screen
        .scrollback
        .older
        .iter()
        .chain(&p.screen.tail)
        .map(|b| String::from_utf8_lossy(b))
        .collect::<Vec<_>>()
        .join("\n");
    for marker in ["check both runners", "paste 001", "▸ more...", "reply once"] {
        assert_eq!(tail.matches(marker).count(), 1, "{marker}: {tail}");
    }
    assert!(!tail.contains("paste 004") && !tail.contains("next own my draft"));

    // Focusing the plan used to hide every committed line on the history
    // viewer's blank screen. Growing it again also covered the latest reply.
    ledger.set_plan(&["Read".into(), "Check".into(), "Finish".into()]);
    let opened = paint(&mut p);
    let row = opened
        .lines()
        .position(|l| l.contains("▼ Plan 0/3"))
        .unwrap()
        + 1;
    let click = format!("\x1b[<0;1;{row}M\x1b[<0;1;{row}m");
    keys(&mut p, click.as_bytes());
    let folded = paint(&mut p);
    assert!(folded.contains("▶ Plan 0/3"), "{folded}");
    assert!(p.screen.inspection.is_none(), "a plan must stay inline");
    keys(&mut p, b"\x1b[C");
    let expanded = paint(&mut p);
    assert!(expanded.contains("▼ Plan 0/3"), "{expanded}");
    assert!(p.screen.inspection.is_none());
    assert!(
        p.screen.covered.is_empty(),
        "the reply must stay above the plan"
    );
    assert!(p.screen.tail.back().unwrap().starts_with(b"another line"));
    keys(&mut p, b"\x1b");
    assert_eq!(p.editor.draft(), "next own my draft");

    // The completed turn no longer belongs to the live accordion.
    // Its visible disclosure must still open exactly that prompt in place.
    resize(&mut p, 80, 44);
    assert_eq!(
        log.prompt("one\ntwo\nthree\nfour", || true),
        crate::session_history::Submission::Recorded
    );
    p.show(b"reply underneath\r\n").unwrap();
    // The test grid does not emulate DL/SD. Inspect the same visible
    // transcript rows the pointer code uses after the terminal scrolled.
    let visible = |p: &mut Presenter| {
        paint(p);
        if p.screen.scrollback.active {
            let page = &p.screen.scrollback.page;
            return (
                page.iter()
                    .map(|(_, row, ..)| String::from_utf8_lossy(row))
                    .collect::<Vec<_>>()
                    .join("\n"),
                page.iter().map(|p| p.0).collect::<Vec<_>>(),
            );
        }
        let (first, ys) = p.screen.on_screen();
        let rows = p
            .screen
            .tail
            .range(first..)
            .map(|row| String::from_utf8_lossy(row))
            .collect::<Vec<_>>()
            .join("\n");
        (rows, ys)
    };
    let (preview, ys) = visible(&mut p);
    assert!(p.screen.inspection.is_none());
    assert!(preview.contains("❯ one\n  two\n▸ more..."), "{preview}");
    let click_at = |p: &mut Presenter, text: &str, ys: &[u16], label: &str| {
        let i = text
            .lines()
            .enumerate()
            .filter(|(_, l)| l.contains(label))
            .last()
            .unwrap()
            .0;
        let y = ys[i] + 1;
        keys(p, format!("\x1b[<0;4;{y}M\x1b[<0;4;{y}m").as_bytes());
        visible(p)
    };
    let (expanded, ys) = click_at(&mut p, &preview, &ys, "▸ more...");
    let quote = expanded
        .lines()
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        quote.contains("❯ one\n  two\n  three\n  four\n▾ less..."),
        "{quote}"
    );
    let less = expanded
        .lines()
        .position(|l| l.starts_with("▾ less"))
        .unwrap();
    assert_eq!(p.screen.click_target(ys[less]), [ys[less]]);
    assert!(p.screen.click_target(ys[less - 1]).is_empty());
    let (folded, _) = click_at(&mut p, &expanded, &ys, "▾ less");
    assert_eq!(
        p.screen.viewport_rect().bottom(),
        p.screen.rows,
        "folding left rows below the footer"
    );
    assert!(
        folded.contains("▸ more...") && !folded.contains("  four"),
        "{folded}"
    );
    assert_eq!(folded.matches("reply underneath").count(), 1);
    assert_eq!(p.editor.draft(), "next own my draft");

    // The pinned header used to hand the wheel to the terminal. The
    // first tick did nothing, and the next click could not reach a
    // disclosure without a key first. Run genuine mouse reports through
    // the event decoder, including a thumb drag outside its column.
    resize(&mut p, 80, 24);
    let (preview, ys) = visible(&mut p);
    let (expanded, ys) = click_at(&mut p, &preview, &ys, "▸ more...");
    assert!(
        expanded.contains("  three\n  four\n▾ less..."),
        "{expanded}"
    );
    // Ground the prompt drag test in the real reader, across a disclosure.
    let first = expanded
        .lines()
        .position(|row| row.starts_with("❯ one"))
        .unwrap();
    p.screen.pointer_down(6, ys[first + 3]).unwrap();
    p.screen.pointer_drag(0, ys[first]).unwrap();
    assert_eq!(
        p.screen.pointer_up().unwrap(),
        pointer_on_screen::Release::Copy("one\ntwo\nthree\nfour".into())
    );
    let (folded, _) = click_at(&mut p, &expanded, &ys, "▾ less");
    assert!(
        folded.contains("reply underneath") && !folded.contains("  four"),
        "{folded}"
    );
    assert!(
        !p.screen.scrollback.reading(),
        "folding returns to live output"
    );
    let history = (1..=50)
        .map(|n| format!("history {n:02}\r\n"))
        .collect::<String>();
    p.show(history.as_bytes()).unwrap();
    paint(&mut p);
    assert!(
        p.screen.inspection.is_some(),
        "a live scrollbar leaked onto the primary screen"
    );
    assert!(!p.screen.scrollback.reading());
    // Framed history must work without mouse capture. A real Page Up
    // starts navigation without stealing Up or Home from the editor.
    p.capture_mouse(false).unwrap();
    paint(&mut p);
    keys(&mut p, b"\x1b[5~");
    paint(&mut p);
    assert!(p.screen.scrollback.reading());
    let page = p.screen.scrollback.page[0].3;
    keys(&mut p, b"\x1b[5~");
    paint(&mut p);
    let older = p.screen.scrollback.page[0].3;
    assert!(older < page);
    let before = tty.painted().len();
    p.show(b"history 51\r\n").unwrap();
    paint(&mut p);
    resize(&mut p, 64, 20);
    assert_eq!(p.screen.scrollback.page[0].3, older);
    resize(&mut p, 80, 24);
    assert_eq!(p.screen.scrollback.page[0].3, older);
    assert!(!tty.painted()[before..].contains("\x1b[?1049l"));
    keys(&mut p, b"\x1b[F");
    paint(&mut p);
    assert!(!p.screen.scrollback.reading());
    assert_eq!(p.editor.draft(), "next own my draft");
    p.capture_mouse(true).unwrap();
    paint(&mut p);
    let tail = p.screen.tail.clone();
    let first = tty.painted().len();
    keys(&mut p, b"\x1b[<64;15;11M");
    paint(&mut p);
    assert!(!p.mouse_handed_back && p.screen.inspection.is_some());
    assert!(tty.painted()[first..].contains('▓'));
    keys(&mut p, b"\x1b[H");
    paint(&mut p);
    let first = tty.painted().len();
    let y = p.session.as_ref().unwrap().top_rows() + 2;
    let bottom = p.screen.top;
    keys(
        &mut p,
        format!("\x1b[<0;80;{y}M\x1b[<32;66;{bottom}M\x1b[<0;66;{bottom}m").as_bytes(),
    );
    paint(&mut p);
    assert!(
        !p.screen.scrollback.reading(),
        "drag should return to the live prompt"
    );
    assert!(p.screen.inspection.is_some());
    assert!(!tty.painted()[first..].contains("\x1b[?1049l"));
    assert!(p
        .screen
        .scrollback
        .page
        .last()
        .unwrap()
        .1
        .starts_with(b"history 51"));
    assert_eq!(p.editor.draft(), "next own my draft");
    assert_eq!(p.screen.tail, tail);
    assert_eq!(p.screen.viewport_rect().bottom(), p.screen.rows);

    // A Docked session used to release mouse capture on the first
    // wheel tick. An older prompt then looked clickable but its click
    // never reached Newt. Exercise real reports without a multiplexer.
    p.session.as_mut().unwrap().signal(Signal::Configure {
        sticky: false,
        header: Default::default(),
        percent: 40,
        preview: 3,
        color: newt_core::ColorMode::Mono,
    });
    paint(&mut p);
    assert!(p.screen.inspection.is_none());
    for last in ["earlier", "later"] {
        let message = format!("same\nsame\nthird\n{last}");
        assert_eq!(
            log.prompt(&message, || true),
            crate::session_history::Submission::Recorded
        );
        p.show(b"reply\r\n").unwrap();
    }
    p.show(history.as_bytes()).unwrap();
    paint(&mut p);
    let tail = p.screen.tail.clone();
    let mut seen = false;
    // One wheel report per history row, plus the two replies.
    for _ in 0..history.lines().count() + 2 {
        keys(&mut p, b"\x1b[<64;15;11M");
        let (text, ys) = visible(&mut p);
        assert!(!p.mouse_handed_back, "Docked sent the wheel to the host");
        if text.matches("> same\n  same\n> more...").count() != 2 {
            continue;
        }
        let row = text
            .lines()
            .position(|l| l.starts_with("> more..."))
            .unwrap();
        let y = ys[row] + 1;
        let start = tty.painted().len();
        keys(&mut p, format!("\x1b[<35;4;{y}M").as_bytes());
        paint(&mut p);
        assert!(tty.painted()[start..].contains("48;5;237"));
        keys(&mut p, format!("\x1b[<0;4;{y}M\x1b[<0;4;{y}m").as_bytes());
        let (open, ys) = visible(&mut p);
        assert!(open.contains("  earlier\nv less..."), "{open}");
        assert!(!open.contains("  later"), "{open}");
        let (closed, _) = click_at(&mut p, &open, &ys, "v less...");
        assert!(!closed.contains("  earlier"), "{closed}");
        seen = true;
        break;
    }
    assert!(seen, "the earlier prompt was unreachable");
    keys(&mut p, b"\x1b[F");
    paint(&mut p);
    assert!(p.screen.inspection.is_none());
    // The plan and history inspectors own their navigation. Neither
    // should silently switch the terminal back to native scrollback.
    for focus in [b"\x1b[18~", b"\x1b[17~"] {
        keys(&mut p, focus);
        paint(&mut p);
        assert!(p.session.as_ref().unwrap().inspecting());
        keys(&mut p, b"\x1b[<64;15;11M");
        paint(&mut p);
        assert!(p.mouse.is_some(), "inspector released mouse capture");
        assert!(p.session.as_ref().unwrap().inspecting());
        keys(&mut p, b"\x1b");
        paint(&mut p);
    }
    keys(&mut p, b"\x1b[<64;15;11M");
    paint(&mut p);
    assert!(p.screen.scrollback.reading());
    keys(&mut p, b"\x1b[<72;15;11M");
    assert!(paint(&mut p).contains("Right arrow restores clicks"));
    assert!(p.mouse.is_none() && p.screen.inspection.is_none());
    keys(&mut p, b"\x1b[C");
    paint(&mut p);
    assert!(p.mouse.is_some() && !p.mouse_handed_back);
    assert_eq!(p.screen.tail, tail);
    assert_eq!(p.editor.draft(), "next own my draft");
    assert_eq!(p.screen.viewport_rect().bottom(), p.screen.rows);
    // #3806. Shrink and grow back to the opening size while scrolled
    // up. The host can move the primary cursor even on this round trip.
    // Using the old footer row used to erase the end of the latest reply.
    keys(&mut p, b"\x1b[<64;15;11M");
    paint(&mut p);
    resize(&mut p, 64, 13);
    resize(&mut p, 80, 24);
    assert!(p.screen.inspection.is_some());
    let start = tty.painted().len();
    keys(&mut p, b"\x1b[F");
    paint(&mut p);
    if cfg!(crossterm_position_to) {
        assert!(
            tty.painted()[start..].contains("\x1b[6n"),
            "stale primary row after resize"
        );
    }
    assert!(p.screen.inspection.is_none());
    assert_eq!(p.editor.draft(), "next own my draft");
    assert_eq!(p.screen.viewport_rect().bottom(), p.screen.rows);
    p.finish().unwrap();
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 21:23 EST | Date: 2026-12-27
