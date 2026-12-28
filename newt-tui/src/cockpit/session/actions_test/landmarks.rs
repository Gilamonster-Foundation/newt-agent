//! #3794. Submission, retention and publication use the live history and
//! the same archive limits as actions.
use super::*;
use crate::session_history::Submission;

/// A historical decision can reopen only its own read-only request.
/// The live buttons, response, notes and evidence must never be archived.
#[test]
fn past_decisions_reopen_their_own_detail_without_replaying_a_response() {
    use newt_core::interaction_form::{confirm, secret_field, text_field};
    use newt_policy::HumanQuestionOutcome::{Answer, Cancelled};
    let (mut session, archive) = setup(8);
    let history = archive.enable_history();
    history.decision(
        &secret_field("secret label"),
        &Answer("secret input".into()),
    );
    history.decision(
        &text_field("ordinary answer", ""),
        &Answer("text input".into()),
    );
    for (label, outcome) in [
        ("first request", Answer("y".into())),
        ("second request", Cancelled),
    ] {
        let question = confirm(label, "sensitive hint", "private choice", "never copy this");
        history.decision(&question, &outcome);
    }
    assert!(archive.latest().is_none());
    assert_eq!(history.entries().len(), 2);
    assert!(history
        .entries()
        .iter()
        .all(|row| !row.active && row.command.is_none()));
    let lines = session.finished_lines();
    assert_eq!(lines.len(), 3);
    assert!(
        lines[1].contains("Decision") && lines[1].contains("submitted"),
        "{lines:?}"
    );
    assert!(lines[2].contains("dismissed"), "{lines:?}");
    frame(&mut session, 100, 32);
    let handles = session.take_disclosures();
    let mut checked = 0;
    for (i, entry) in handles {
        if i == 0 {
            continue;
        }
        session.expand_entry(&entry);
        let view = frame(&mut session, 100, 32);
        assert!(
            view.contains(if i == 1 {
                "first request"
            } else {
                "second request"
            }),
            "{view}"
        );
        assert!(
            !view.contains("sensitive")
                && !view.contains("private choice")
                && !view.contains("secret")
                && !view.contains("Enter confirm")
                && !view.contains('×'),
            "{view}"
        );
        press(&mut session, KeyCode::Left);
        press(&mut session, KeyCode::Esc);
        assert!(!session.inspecting());
        checked += 1;
    }
    assert_eq!(checked, 2);
    assert!(session.finished_lines().is_empty());
}

/// After a mouse close the empty prompt still advertised Ctrl-D, but the
/// invisible history focus swallowed it until an extra Esc.
#[test]
fn folding_a_past_decision_with_the_mouse_returns_the_keys_to_chat() {
    let (mut s, archive) = setup(4);
    archive.enable_history().decision(
        &newt_core::interaction_form::confirm("Keep going?", "", "yes", "no"),
        &newt_policy::HumanQuestionOutcome::Cancelled,
    );
    s.finished_lines();
    frame(&mut s, 88, 30);
    let (_, decision) = s
        .take_disclosures()
        .into_iter()
        .find(|(_, entry)| matches!(entry, Disclosure::Activity(_)))
        .unwrap();
    s.expand_entry(&decision);
    let text = frame(&mut s, 88, 30);
    assert!(s.inspecting() && text.contains("Keep going?"), "{text}");
    let view = ratatui::layout::Rect::new(0, 6, 88, s.height);
    let row = text
        .lines()
        .position(|r| r.contains("Decision · dismissed"))
        .unwrap() as u16;
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        let mouse = MouseEvent {
            kind,
            column: 0,
            row: row + view.y,
            modifiers: KeyModifiers::NONE,
        };
        assert!(s.pointer(mouse, view));
    }
    assert!(!s.inspecting());
    assert!(!s.intercept(&Event::Key(KeyEvent::new(
        KeyCode::Char('d'),
        KeyModifiers::CONTROL
    ))));
}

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
    assert!(!archive.reply("acknowledged", false));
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

/// A disclosure used to cover the end of the third line. Its own row
/// must replace that whole line, in the live view and the transcript.
#[test]
fn a_long_prompt_has_one_chevron_and_a_separate_more_row() {
    let (mut s, archive) = setup(4);
    assert_eq!(
        archive
            .enable_history()
            .prompt("one\ntwo\nthree\nfour", || true),
        Submission::Recorded
    );
    let folded = frame(&mut s, 50, 20);
    let expected = "❯ one\n  two\n▸ more...";
    assert!(
        folded
            .lines()
            .map(str::trim_end)
            .collect::<Vec<_>>()
            .join("\n")
            .contains(expected),
        "{folded}"
    );
    assert!(!folded.contains("three"));
    assert!(s.finished_lines().join("\n").ends_with(expected));
}

/// Once the startup row and two identical previews had been committed
/// there used to be no way to address their original details by click.
#[test]
fn committed_disclosures_reopen_the_right_occurrence_and_keep_startup_compact() {
    let (mut s, archive) = setup(4);
    s.signal(Signal::Configure {
        sticky: false,
        header: Default::default(),
        percent: 60,
        preview: 3,
        color: ColorMode::Mono,
    });
    for word in ["first", "second"] {
        archive
            .enable_history()
            .prompt(&format!("one\ntwo\n{word}\nfour"), || true);
    }
    frame(&mut s, 100, 32);
    let rows = s.finished_lines();
    let handles = s.take_disclosures();
    assert_eq!(rows[0], "> Initialization - Session ready");
    assert_eq!(handles.len(), 3);
    for (i, entry) in handles {
        s.expand_entry(&entry);
        let view = frame(&mut s, 100, 32);
        match entry {
            Disclosure::Initialization => {
                assert!(
                    view.contains("New Tech Agent") && view.contains("opening workspace"),
                    "{view}"
                );
            }
            Disclosure::Prompt(tail) => {
                assert_eq!(rows[i], "> more...");
                let rest = tail.remaining(80).unwrap();
                assert_eq!(rest[0].text, if i == 3 { "first" } else { "second" });
                assert!(view.contains(&rest[0].text), "{view}");
            }
            Disclosure::Activity(_) => panic!("the fixture contains only prompts"),
        }
        press(&mut s, KeyCode::Left);
        press(&mut s, KeyCode::Esc);
        assert!(!s.inspecting());
    }
    assert!(s.finished_lines().is_empty());
}

/// Esc from an earlier entry left the history list detached. Its
/// committed rows then appeared a second time above the live editor.
#[test]
fn leaving_initialization_never_repeats_the_committed_transcript() {
    let (mut s, archive) = setup(8);
    let history = archive.enable_history();
    assert_eq!(
        history.prompt("first prompt", || true),
        Submission::Recorded
    );
    assert!(s.finished_lines().join("\n").contains("first prompt"));
    frame(&mut s, 96, 30);
    s.expand_entry(&Disclosure::Initialization);
    assert!(frame(&mut s, 96, 30).contains("opening workspace"));
    press(&mut s, KeyCode::Esc);
    assert_eq!(
        history.prompt("second prompt", || true),
        Submission::Recorded
    );
    let inline = frame(&mut s, 96, 30);
    assert!(
        !inline.contains("first prompt") && !inline.contains("Initialization"),
        "{inline}"
    );
    assert!(inline.contains("second prompt"), "{inline}");
    s.finished_lines();
    assert!(!frame(&mut s, 96, 30).contains("second prompt"));
}

#[test]
fn two_preview_lines_expand_reflow_reopen_and_expire() {
    let (mut s, archive) = setup(2);
    let log = archive.enable_history();
    let body = (1..=200)
        .map(|i| format!("  line {i:03}"))
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(log.prompt(&body, || true), Submission::Recorded);
    let folded = frame(&mut s, 60, 20);
    assert!(
        folded.contains("❯   line 001") && folded.contains("▸ more..."),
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
    // Keeping the three-row banner leaves seven body rows. The old
    // fifteen-row page now spans three pages, anchored at its first line.
    press(&mut s, KeyCode::PageDown);
    let middle = frame(&mut s, 34, 12);
    assert!(middle.contains("line 193"), "{middle}");
    press(&mut s, KeyCode::PageDown);
    assert!(frame(&mut s, 34, 12).contains("line 200"));
    press(&mut s, KeyCode::Left);
    assert!(frame(&mut s, 60, 20).contains("▸ more..."));
    press(&mut s, KeyCode::Enter);
    assert!(frame(&mut s, 60, 20).contains("line 200"));
    let transcript = s.finished_lines().join("\n");
    assert_eq!(transcript.matches("line 001").count(), 1);
    assert!(
        transcript.contains("▸ more...") && !transcript.contains("line 004"),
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
    let y = preview
        .lines()
        .position(|l| l.contains("▸ more..."))
        .unwrap() as u16;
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
        header: Default::default(),
        percent: 40,
        preview: 0,
        color: ColorMode::Light,
    });
    let all = frame(&mut s, 48, 17);
    assert!(all.contains("five") && !all.contains("more"), "{all}");
    assert!(s.finished_lines().join("\n").contains("five"));
    assert!(s.finished_lines().is_empty());
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 10:47 EST | Date: 2026-12-25
