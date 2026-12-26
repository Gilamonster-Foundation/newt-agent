//! #3792. Ground the keyboard route and single scrollback handoff in a
//! disposable real terminal. The action feed is local and deterministic.
use super::*;
use crate::cockpit::test_tty::TestTty;
use crate::completed_spill::CompletedSpillArchive;
use newt_core::agentic::{ActionOutcome, CompletedSpillRenderer, ToolOutputStream};

#[test]
#[ignore = "real-PTY acceptance tier; weekly, release, and scoped PTY CI only"]
fn rich_actions_hold_the_draft_and_commit_once() {
    crate::interaction_view_pty_test::drive_cockpit_case("rich_actions");
}

pub(crate) fn rich_actions_case() {
    let tty = TestTty::for_session();
    let mut presenter = Presenter::open(RichSurface::new(None).unwrap()).unwrap();
    presenter.begin_session(false).unwrap();
    assert_eq!((presenter.screen.cols, presenter.screen.rows), (80, 24));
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
    retry.write(2, ToolOutputStream::Stdout, b"retry in progress\n");
    // Ratatui can skip blanks with cursor motion. Inspect the completed
    // terminal grid rather than searching the encoded updates for prose.
    let paint = |p: &mut Presenter| {
        let from = tty.painted().len();
        p.draw().unwrap();
        assert!(tty.wait_for_painted_after(from, "\x1b[?2026l", Duration::from_secs(2)));
        crate::interaction_view_pty_test::erasing_grid(&tty.painted(), 24).join("\n")
    };
    let live = paint(&mut presenter);
    assert!(live.contains("retry in progress"), "{live}");
    tty.type_bytes(b"\x1b[17~\x1b[Z\x1b[C");
    presenter.poll_keys().unwrap();
    let old = paint(&mut presenter);
    assert!(old.contains("an earlier failure"), "{old}");
    tty.type_bytes(b"\x1b[6~\r \x1b[200~do not submit\x1b[201~");
    presenter.poll_keys().unwrap();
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
    assert_eq!(rows.back().unwrap(), b"+ OK render_report");
    presenter.show(b"next reply\r\n").unwrap();
    presenter.draw().unwrap();
    assert_eq!(
        presenter
            .screen
            .tail
            .iter()
            .filter(|r| *r == b"+ OK render_report")
            .count(),
        1
    );
    assert_eq!(presenter.editor.draft(), "keep this draft");
    presenter.finish().unwrap();
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 07:54 EST | Date: 2026-12-26
