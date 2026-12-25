//! #3794. One disposable terminal exercises editor acceptance, real key
//! decoding, resize, independent history and plan focus and prompt priority.
use super::*;
use crate::cockpit::test_tty::TestTty;
use crate::completed_spill::CompletedSpillArchive;
use newt_core::agentic::{ActionOutcome, CompletedSpillRenderer, ToolOutputStream};
use newt_core::StepLedger;
use std::sync::mpsc::sync_channel;

/// #3806. Scrolling back must keep the earlier disclosure clickable,
/// even when more recent prompts have the same two preview lines.
/// #3781. Ground the activity-row transitions against a mounted editor.
#[test]
#[ignore = "real-PTY acceptance tier; weekly, release, and scoped PTY CI only"]
fn rich_prompts_plan_and_draft_keep_separate_focus() {
    crate::interaction_view_pty_test::drive_cockpit_case("rich_prompts");
}

fn resize(p: &mut Presenter, cols: u16, rows: u16) {
    let size = libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: this child's test slave owns fd 0 until TestTty is dropped.
    assert_eq!(unsafe { libc::ioctl(0, libc::TIOCSWINSZ, &size) }, 0);
    tests_pty::signal_winch(std::process::id());
    let end = Instant::now() + Duration::from_secs(2);
    while (p.screen.cols, p.screen.rows) != (cols, rows) && Instant::now() < end {
        p.poll_keys().unwrap();
    }
    p.draw().unwrap();
    assert_eq!((p.screen.cols, p.screen.rows), (cols, rows));
    assert_eq!(p.screen.viewport_rect().bottom(), rows);
}

pub(crate) fn rich_prompts_case() {
    let tty = TestTty::for_session();
    let mut p = Presenter::open(RichSurface::new(None).unwrap()).unwrap();
    p.begin_session(false).unwrap();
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
    let preparing = paint(&mut p);
    assert!(preparing.contains("working…"), "{preparing}");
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
    for _ in 0..14 {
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
    older.write(2, ToolOutputStream::Stdout, b"retry running\n");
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
                    .map(|(_, row, _, _)| String::from_utf8_lossy(row))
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
    assert!(preview.contains("| one\n| two\n▸ more..."), "{preview}");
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
        quote.contains("| one\n| two\n| three\n| four\n▾ less..."),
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
        folded.contains("▸ more...") && !folded.contains("| four"),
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
        expanded.contains("| three\n| four\n▾ less..."),
        "{expanded}"
    );
    let (folded, _) = click_at(&mut p, &expanded, &ys, "▾ less");
    assert!(
        folded.contains("reply underneath") && !folded.contains("| four"),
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
    for _ in 0..26 {
        keys(&mut p, b"\x1b[<64;15;11M");
        let (text, ys) = visible(&mut p);
        assert!(!p.mouse_handed_back, "Docked sent the wheel to the host");
        if text.matches("| same\n| same\n▸ more...").count() != 2 {
            continue;
        }
        let row = text
            .lines()
            .position(|l| l.starts_with("▸ more..."))
            .unwrap();
        let y = ys[row] + 1;
        let start = tty.painted().len();
        keys(&mut p, format!("\x1b[<35;4;{y}M").as_bytes());
        paint(&mut p);
        assert!(tty.painted()[start..].contains("48;5;237"));
        keys(&mut p, format!("\x1b[<0;4;{y}M\x1b[<0;4;{y}m").as_bytes());
        let (open, ys) = visible(&mut p);
        assert!(open.contains("| earlier\n▾ less..."), "{open}");
        assert!(!open.contains("| later"), "{open}");
        let (closed, _) = click_at(&mut p, &open, &ys, "▾ less...");
        assert!(!closed.contains("| earlier"), "{closed}");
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

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 15:11 EST | Date: 2026-12-25
