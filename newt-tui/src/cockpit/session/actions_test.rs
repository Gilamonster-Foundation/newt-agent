//! #3792. The archive, runtime and paint path see the same ordered
//! occurrences as the presenter. No test runs a command.
use super::*;
use crate::completed_spill::CompletedSpillArchive;
use crossterm::event::{KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use newt_core::agentic::{ActionOutcome, CompletedSpillRenderer, LiveOutputStream};
use ratatui::{backend::TestBackend, Terminal};
use std::sync::Arc;

fn setup(cap: usize) -> (Session, Arc<CompletedSpillArchive>) {
    let mut s = Session::new(false);
    let archive = Arc::new(CompletedSpillArchive::with_limits(cap, 32768, 8192));
    s.set_history(archive.enable_history());
    s.capture(&[b"opening workspace".to_vec()]);
    s.measure(80, 24, 2);
    s.transition(Phase::Ready);
    s.measure(80, 24, 2);
    (s, archive)
}

fn outcome(ok: bool) -> ActionOutcome {
    ActionOutcome::Returned {
        ok,
        execution: None,
        exit_code: Some(if ok { 0 } else { 101 }),
    }
}

fn press(s: &mut Session, code: KeyCode) {
    assert!(s.intercept(&Event::Key(KeyEvent::new(code, KeyModifiers::NONE))));
}

fn frame(s: &mut Session, w: u16, h: u16) -> String {
    let size = s.measure(w, h, 2);
    let mut t = Terminal::new(TestBackend::new(w, size)).unwrap();
    t.draw(|f| {
        let editor = s.paint(f, "fixture", true).unwrap();
        assert_eq!(editor.bottom(), size);
    })
    .unwrap();
    t.backend()
        .buffer()
        .content()
        .chunks(w as usize)
        .map(|row| row.iter().map(|c| c.symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn approval_lends_only_its_own_live_output_and_returns_it_on_close() {
    let (mut s, a) = setup(4);
    let jobs = ["own output", "other worker"].map(|line| {
        let call = a.begin_action(None, "run_command", "same command").unwrap();
        call.start(1);
        call.write(1, LiveOutputStream::Stderr, format!("{line}\n").as_bytes());
        call.finish(1);
        call
    });
    let mut request = newt_core::interaction_surface::SurfaceInteraction::blocking(
        newt_core::interaction_form::confirm("Allow?", "", "yes", "no"),
    );
    request.attach_shell_review(Some(newt_policy::permissions::ShellReview {
        command: "same command",
        cwd: "workspace",
        activity: jobs[0].activity_id(),
        script: None,
    }));
    let pending = request.pending_command.as_mut().unwrap();
    s.review_command(pending);
    s.window_opened();
    let view = frame(&mut s, 80, 34);
    assert!(
        view.contains("other worker") && !view.contains("own output"),
        "{view}"
    );
    assert_eq!(view.matches("Running same command").count(), 1);
    assert_eq!(pending.output.join("\n").trim(), "own output");
    s.window_closed();
    assert!(frame(&mut s, 80, 34).contains("own output"));
    jobs[0].complete(outcome(true), "completed", None);
    pending.output = Default::default();
    s.review_command(pending);
    assert!(
        pending.output.is_empty(),
        "a stale id must never attach other output"
    );
}

#[test]
fn a_fold_has_one_control_and_preserves_the_command_source() {
    let (mut s, a) = setup(8);
    s.signal(Signal::Configure {
        sticky: true,
        header: Default::default(),
        percent: 40,
        preview: 3,
        color: ColorMode::Dark,
    });
    frame(&mut s, 102, 56);
    let banner = s.region_height("banner");
    assert!(banner > 1);
    let command = "cd projects\nfor d in a b; do echo \"$d\" | sort; done";
    a.enable_history()
        .thought(std::time::Duration::from_secs(3));
    let job = a.begin_action(None, "run_command", command).unwrap();
    job.complete(outcome(true), "+real addition\n  | literal pipe", None);
    let committed = s.finished_lines();
    assert_eq!(committed[1], "Thought for 3s");
    assert!(
        committed[2].starts_with("▶ OK Ran cd projects for d"),
        "{committed:?}"
    );
    assert_eq!(s.take_disclosures().len(), 2);
    frame(&mut s, 102, 56);
    press(&mut s, KeyCode::F(6));
    press(&mut s, KeyCode::Right);
    let page = frame(&mut s, 102, 56);
    assert_eq!(s.region_height("banner"), banner);
    assert!(!page.contains("- Thought"));
    assert!(page.contains("▼ OK Ran cd projects for d"), "{page}");
    for expected in command
        .lines()
        .chain(["+real addition", "  | literal pipe"])
    {
        assert!(
            page.lines()
                .any(|r| r.trim_end() == format!("  {expected}")),
            "{page}"
        );
    }
    press(&mut s, KeyCode::Home);
    press(&mut s, KeyCode::Right);
    let page = frame(&mut s, 102, 56);
    assert!(
        page.lines().any(|r| r.trim_end() == "  opening workspace"),
        "{page}"
    );
}

fn output() -> String {
    (1..=60)
        .map(|n| format!("failure {n:02} expected one result but got another\n"))
        .collect()
}

/// #3860. Deliver the terminal bytes in pieces, including a read ending
/// inside a border glyph. A previous live command must still show progress,
/// and a later command that finishes first must stay after the whole table.
#[test]
fn report_and_completion_stay_together_across_reads_in_both_presentations() {
    use crate::cockpit::ansi::{plain_cells, TranscriptStream};

    let row = format!("| 正常 | {} |\n", "a long report cell ".repeat(12));
    let markdown = format!(
        "First\n\n| State | Subject |\n|---|---|\n{}\nLast",
        row.repeat(21)
    );
    for sticky in [true, false] {
        let (mut session, archive) = setup(8);
        session.signal(Signal::Configure {
            sticky,
            header: Default::default(),
            percent: 40,
            preview: 3,
            color: ColorMode::Mono,
        });
        session.finished_lines();
        let live = archive.begin_action(None, "run_command", "first").unwrap();
        live.start(1);
        let report = archive
            .begin_action(None, "render_report", "Status")
            .unwrap();
        let after = archive.begin_action(None, "run_command", "last").unwrap();
        after.complete(outcome(true), "done", None);
        assert!(report.report(&markdown, true));
        report.complete(outcome(true), "done", None);
        live.write(1, LiveOutputStream::Stdout, b"working\n");
        assert!(frame(&mut session, 80, 24).contains("working"));
        assert!(!session.transcript_ready());
        assert!(session.finished_lines().is_empty());
        live.complete(outcome(true), "done", None);
        assert!(session.transcript_ready());

        let output = session.finished_lines().join("\n") + "\n";
        assert!(!session.transcript_ready());
        assert!(session.finished_lines().is_empty());
        let split = output.find("│").unwrap() + 1;
        let mut terminal = TranscriptStream::new();
        let (first, rest) = output.as_bytes().split_at(split);
        let mut rows = terminal.feed(first).lines;
        for piece in rest.chunks(8192) {
            rows.extend(terminal.feed(piece).lines);
        }
        let lines: Vec<String> = rows
            .iter()
            .map(|row| plain_cells(row).into_iter().map(|(c, _)| c).collect())
            .collect();
        let text = lines.join("\n");
        assert!(text.starts_with("> OK Ran first\nFirst\n\n┌"), "{text}");
        assert_eq!(text.matches("正常").count(), 21);
        assert!(!text.contains('�'));
        assert!(text.ends_with("┘\n\nLast\n> OK render_report\n> OK Ran last"));
        assert_eq!(text.matches("> OK").count(), 3);
    }
}

#[test]
fn report_and_completion_publish_once_in_their_invocation_order() {
    let (mut session, archive) = setup(8);
    session.finished_lines();
    let first = archive.begin_action(None, "render_report", "").unwrap();
    let second = archive.begin_action(None, "render_report", "").unwrap();
    assert!(first.report("First\n\n| A | B |\n|---|---|\n| 1 | 2 |\n\nLast", true));
    assert!(second.report("Another", true));
    second.complete(outcome(true), "done", None);
    assert!(session.finished_lines().is_empty());
    first.complete(outcome(true), "done", None);
    let text = session.finished_lines().join("\n");
    let parts: Vec<_> = text.split("▶ OK render_report").collect();
    assert_eq!(parts.len(), 3, "{text}");
    assert!(parts[0].contains("First") && parts[0].contains("Last") && parts[0].contains('┘'));
    assert!(parts[1].contains("Another"));
    assert!(session.finished_lines().is_empty());
}

#[test]
fn inspect_a_failure_while_a_retry_finishes_and_a_new_action_starts() {
    let (mut s, a) = setup(8);
    let first = a.begin_action(None, "run_command", "cargo test").unwrap();
    frame(&mut s, 80, 24);
    first.complete(outcome(false), &output(), None);
    let retry = a.begin_action(None, "run_command", "cargo test").unwrap();
    retry.start(7);
    retry.write(7, LiveOutputStream::Stdout, b"running 42 tests\n");
    let initial = frame(&mut s, 80, 24);
    assert!(
        initial.contains("exit 101") && initial.contains("running 42 tests"),
        "{initial}"
    );
    let entries = a.enable_history().entries();
    let old = &entries[0].id;
    let live = &entries[1].id;
    press(&mut s, KeyCode::F(6));
    press(&mut s, KeyCode::BackTab);
    press(&mut s, KeyCode::Right);
    let opened = frame(&mut s, 80, 24);
    assert!(opened.contains("failure 01"), "{opened}");
    press(&mut s, KeyCode::PageDown);
    let before = frame(&mut s, 80, 24);
    let held = s.ui.list(HISTORY).unwrap().window(old).unwrap().start;
    assert!(held > 0);
    retry.complete(outcome(true), "42 passed", None);
    let next = a.begin_action(None, "read_file", "state.rs").unwrap();
    frame(&mut s, 29, 17);
    let after = frame(&mut s, 80, 24);
    let list = s.ui.list(HISTORY).unwrap();
    assert_eq!(list.selected_id(), Some(old.as_str()));
    assert!(list.reading(old).unwrap().expanded);
    assert!(!list.reading(live).unwrap().expanded);
    assert_eq!(list.window(old).unwrap().start, held);
    let mark = format!("failure {held:02}");
    assert!(
        before.contains(&mark) && after.contains(&mark),
        "{before}\n---\n{after}"
    );
    assert!(s.intercept(&Event::Paste("no edit".into())));
    press(&mut s, KeyCode::Esc);
    assert!(!s.inspecting());
    assert!(!s.intercept(&Event::Key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE))));
    next.complete(outcome(true), "read", None);
}

#[test]
fn older_history_includes_expired_rows_and_end_restores_following() {
    let (mut s, a) = setup(3);
    for i in 0..26 {
        a.begin_action(None, "read_file", &format!("file-{i}.rs"))
            .unwrap()
            .complete(outcome(true), &format!("contents {i}"), None);
    }
    let transcript = s.finished_lines();
    assert_eq!(transcript.len(), 27);
    assert!(s.finished_lines().is_empty());
    assert!(!frame(&mut s, 42, 12).contains("file-"));
    press(&mut s, KeyCode::F(6));
    frame(&mut s, 42, 12);
    press(&mut s, KeyCode::Home);
    press(&mut s, KeyCode::Tab);
    press(&mut s, KeyCode::Enter);
    let older = frame(&mut s, 42, 12);
    assert!(
        older.contains("expired") && older.contains("file-0.rs"),
        "{older}"
    );
    press(&mut s, KeyCode::End);
    assert!(s.ui.list(HISTORY).unwrap().following());
    press(&mut s, KeyCode::Char(' '));
    let newest = frame(&mut s, 42, 12);
    assert!(newest.contains("contents 25"), "{newest}");
    press(&mut s, KeyCode::Left);
    assert!(!frame(&mut s, 42, 12).contains("contents 25"));
}

#[test]
fn wheel_over_open_detail_advances_one_row_without_changing_occurrence_at_the_edges() {
    let (mut s, a) = setup(8);
    for name in ["first", "next"] {
        a.begin_action(None, "run_command", name)
            .unwrap()
            .complete(outcome(true), &output(), None);
    }
    s.finished_lines();
    frame(&mut s, 92, 40);
    press(&mut s, KeyCode::F(6));
    press(&mut s, KeyCode::BackTab);
    press(&mut s, KeyCode::Right);
    let text = frame(&mut s, 92, 40);
    let y = text.lines().position(|r| r.contains("failure 01")).unwrap() as u16;
    let id = a.enable_history().entries()[0].id.clone();
    let view = ratatui::layout::Rect::new(0, 0, 92, s.height);
    let tick = |s: &mut Session, kind| {
        assert!(s.pointer(
            MouseEvent {
                kind,
                column: 4,
                row: y,
                modifiers: KeyModifiers::NONE
            },
            view
        ));
        frame(s, 92, 40);
        let list = s.ui.list(HISTORY).unwrap();
        assert_eq!(list.selected_id(), Some(id.as_str()));
        list.entry_window(&id).unwrap()
    };
    assert_eq!(tick(&mut s, MouseEventKind::ScrollUp).rows.start, 0);
    assert_eq!(tick(&mut s, MouseEventKind::ScrollDown).rows.start, 1);
    assert_eq!(tick(&mut s, MouseEventKind::ScrollUp).rows.start, 0);
    for _ in 0..65 {
        tick(&mut s, MouseEventKind::ScrollDown);
    }
    assert_eq!(tick(&mut s, MouseEventKind::ScrollDown).hidden_after(), 0);
    assert_eq!(tick(&mut s, MouseEventKind::ScrollUp).hidden_after(), 1);
}

#[test]
fn only_a_click_on_the_same_visible_header_toggles_its_action() {
    let (mut s, a) = setup(3);
    let call = a.begin_action(None, "run_command", "slow").unwrap();
    call.start(1);
    call.write(1, LiveOutputStream::Stderr, b"working\n");
    s.finished_lines();
    let visible = frame(&mut s, 70, 19);
    let row = visible
        .lines()
        .position(|s| s.contains("Running slow"))
        .unwrap() as u16;
    let view = ratatui::layout::Rect::new(0, 5, 70, s.height);
    let mouse = |kind, y| MouseEvent {
        kind,
        column: 3,
        row: y + view.y,
        modifiers: KeyModifiers::NONE,
    };
    let down = MouseEventKind::Down(MouseButton::Left);
    let up = MouseEventKind::Up(MouseButton::Left);
    assert!(!s.pointer(mouse(down, row + 1), view));
    assert!(s.pointer(mouse(down, row), view));
    assert!(s.pointer(mouse(up, row + 1), view));
    assert!(frame(&mut s, 70, 19).contains("working"));
    assert!(s.pointer(mouse(down, row), view));
    assert!(s.pointer(mouse(up, row), view));
    call.write(1, LiveOutputStream::Stdout, b"later\n");
    assert!(!frame(&mut s, 70, 19).contains("later"));
    assert!(s.inspecting());
    press(&mut s, KeyCode::Right);
    frame(&mut s, 70, 19);
    call.complete(outcome(true), "final", None);
    assert!(frame(&mut s, 70, 19).contains("final"));
}

mod combined;
mod landmarks;

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:42 EST | Date: 2026-12-26
