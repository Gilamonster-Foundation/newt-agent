//! #3794. Submission, retention and publication use the live history and
//! the same archive limits as actions.
use super::*;
use crate::session_history::Submission;

#[test]
fn a_prompt_precedes_work_it_wakes_and_never_becomes_a_spill_choice() {
    let (mut s, archive) = setup(8);
    let log = archive.enable_history();
    let old = archive.retain("previous tool").unwrap();
    assert_eq!(log.prompt("rejected", || false), Submission::Rejected);
    assert!(log.entries().is_empty());
    assert_eq!(archive.snapshot().len(), 1);
    assert_eq!(
        log.prompt("  hello   \n\n  rest\n", || {
            archive.record_thought(std::time::Duration::from_secs(3))
        }),
        Submission::Recorded
    );
    archive.reply("acknowledged");
    let rows = log.entries();
    assert_eq!(rows.len(), 3);
    assert_eq!(&*rows[0].lines, ["  hello   ", "", "  rest", ""]);
    assert!(rows[1].summary.contains("Thought for 3s"));
    assert_eq!(&*rows[2].lines, ["acknowledged"]);
    assert_eq!(archive.latest().unwrap().id(), old);
    assert_eq!(archive.completions().choices.len(), 1);
    let transcript = s.finished_lines().join("\n");
    assert_eq!(transcript.matches("hello").count(), 1);
    assert!(!transcript.contains("acknowledged"));
    assert!(transcript.find("hello") < transcript.find("Thought"));
    assert!(s.finished_lines().is_empty());
    press(&mut s, KeyCode::F(6));
    let visible = frame(&mut s, 64, 20);
    assert!(
        visible.contains("acknowledged") && visible.contains("hello"),
        "{visible}"
    );
}

#[test]
fn three_wrapped_rows_expand_reflow_reopen_and_expire() {
    let (mut s, archive) = setup(2);
    let log = archive.enable_history();
    let body = (1..=200)
        .map(|i| format!("  line {i:03}"))
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(log.prompt(&body, || true), Submission::Recorded);
    let folded = frame(&mut s, 60, 20);
    assert!(
        folded.contains(">    line 001") && folded.contains("197 more"),
        "{folded}"
    );
    assert!(!folded.contains("line 004"));
    press(&mut s, KeyCode::F(6));
    press(&mut s, KeyCode::Right);
    let open = frame(&mut s, 60, 20);
    assert!(
        open.contains("line 001") && open.contains("line 007"),
        "{open}"
    );
    for _ in 0..30 {
        press(&mut s, KeyCode::PageDown);
    }
    let end = frame(&mut s, 60, 20);
    assert!(end.contains("line 200"), "{end}");
    let top = end
        .lines()
        .find(|row| row.contains("line "))
        .unwrap()
        .trim();
    let narrow = frame(&mut s, 34, 12);
    assert!(narrow.contains(top), "{top}: {narrow}");
    press(&mut s, KeyCode::PageDown);
    assert!(frame(&mut s, 34, 12).contains("line 200"));
    press(&mut s, KeyCode::Left);
    assert!(frame(&mut s, 60, 20).contains("197 more"));
    press(&mut s, KeyCode::Enter);
    assert!(frame(&mut s, 60, 20).contains("line 200"));
    let transcript = s.finished_lines().join("\n");
    assert_eq!(transcript.matches("line 001").count(), 1);
    assert!(
        transcript.contains("197 more") && !transcript.contains("line 004"),
        "{transcript}"
    );
    archive.retain("other one");
    archive.retain("other two");
    let gone = frame(&mut s, 60, 20);
    assert!(
        gone.contains("You [expired]") && !gone.contains("line 200"),
        "{gone}"
    );
    assert_eq!(log.entries().len(), 1);
}

#[test]
fn zero_preview_shows_all_rows_and_a_click_only_operates_the_handle() {
    let (mut s, archive) = setup(8);
    let log = archive.enable_history();
    let body = "one\ntwo\nthree\nfour\nfive";
    assert_eq!(log.prompt(body, || true), Submission::Recorded);
    let preview = frame(&mut s, 48, 17);
    let y = preview.lines().position(|l| l.contains("2 more")).unwrap() as u16;
    let view = ratatui::layout::Rect::new(0, 6, 48, s.height);
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        assert!(s.pointer(
            MouseEvent {
                kind,
                column: 8,
                row: view.y + y,
                modifiers: KeyModifiers::NONE
            },
            view
        ));
    }
    let open = frame(&mut s, 48, 17);
    assert!(open.contains("five"), "{open}");
    press(&mut s, KeyCode::Left);
    s.signal(Signal::Configure {
        sticky: true,
        percent: 40,
        preview: 0,
        color: ColorMode::Light,
    });
    let all = frame(&mut s, 48, 17);
    assert!(all.contains("five") && !all.contains("more"), "{all}");
    assert!(s.finished_lines().join("\n").contains("five"));
    assert!(s.finished_lines().is_empty());
}
