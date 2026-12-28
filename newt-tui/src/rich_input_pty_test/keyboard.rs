//! #1416 and #1435. The operator can type on either side of the capability
//! reply. Use the ordinary reader and a fresh process for each real PTY.
use super::{wait_for_child, Duration, Pty, RawPasteGuard};
use crate::chat::{InputSurface, ReadOutcome};
use crate::rich_input::RichSurface;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use newt_core::tty::input::{keyboard_tier, next, KeyboardGuard};

const QUERY: &str = "\x1b[?u\x1b[c";
const KITTY: &str = "\x1b[?0u\x1b[?1;2c";
const PUSH: &str = "\x1b[>1u";
const POP: &str = "\x1b[<1u";
const XTERM: &str = "\x1b[?1;2c";
const ENABLE: &str = "\x1b[>4;2m";
const RESET: &str = "\x1b[>4;0m";
const WAIT: Duration = Duration::from_secs(8);

fn read() -> Event {
    next(WAIT).expect("read event").expect("typed key")
}

fn expect_text(text: &str) {
    for c in text.chars() {
        let key = if c == '\x1b' {
            KeyCode::Esc
        } else {
            KeyCode::Char(c)
        };
        assert_eq!(read(), Event::Key(key.into()));
    }
}

pub(super) fn run(mode: &str) {
    if mode == "silent" {
        let _turn = RawPasteGuard::enter().unwrap();
        assert_eq!(read(), Event::Key(KeyCode::Esc.into()));
        assert_eq!(keyboard_tier(), "legacy");
        println!("ESCAPE-RETURNED");
        assert_eq!(
            read(),
            Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT))
        );
        return;
    }
    if matches!(mode, "editor" | "editor-xterm") {
        let mut editor = RichSurface::new(None).unwrap();
        let reply = editor.read_line("").unwrap();
        assert!(matches!(reply, ReadOutcome::Line(body) if body == "one\ntwo"));
        assert_eq!(
            keyboard_tier(),
            if mode == "editor" {
                "kitty"
            } else {
                "modifyOtherKeys"
            }
        );
        println!("MULTILINE-ACCEPTED");
        return;
    }
    let presenter = (mode == "presenter")
        .then(|| crate::cockpit::Presenter::open(RichSurface::new(None).unwrap()).unwrap());
    let _turn = presenter.is_none().then(|| RawPasteGuard::enter().unwrap());
    if mode == "timeout" {
        expect_text("a\x1b[?1;");
        assert_eq!(keyboard_tier(), "legacy");
        println!("PREFIX-RETURNED");
        assert_eq!(
            read(),
            Event::Key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL))
        );
        return;
    }
    if mode == "busy" {
        expect_text("a");
        // Delay the next read to simulate a busy first frame.
        std::thread::sleep(Duration::from_millis(210));
        expect_text("b");
    } else if mode == "malformed" {
        expect_text("a\x1b[?9xλb");
    } else {
        expect_text("ab");
    }
    let shift = Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT));
    assert_eq!(read(), shift);
    assert_eq!(
        keyboard_tier(),
        if mode == "xterm" {
            "modifyOtherKeys"
        } else {
            "kitty"
        }
    );
    if mode == "loan" {
        let inner = KeyboardGuard::enter();
        drop(inner);
        let raw = newt_core::tty::raw_mode::RawModeGuard::enter().unwrap();
        let result = std::panic::catch_unwind(|| {
            let _shell = raw.suspend().unwrap();
            println!("SHELL-OWNS-INPUT");
            assert_eq!(keyboard_tier(), "legacy");
            println!("ORDINARY-KEYS");
            panic!("unwind while the shell has ordinary input");
        });
        assert!(result.is_err());
        assert_eq!(keyboard_tier(), "kitty");
    }
    drop(presenter);
    println!("MODIFIED-KEY-RECEIVED");
    if mode == "panic" {
        panic!("unwind with a live keyboard owner");
    }
}

fn drive(mode: &str, respond: impl FnOnce(&Pty)) -> String {
    let pty = Pty::open_with_cursor_reply(1, 1);
    pty.resize(24, 80);
    let before = pty.termios_snapshot();
    let mut child = super::spawn_prompt_child(&pty, &format!("keyboard:{mode}"), pty.slave_stdio());
    let queried = pty.wait_for_screen(QUERY, WAIT);
    if queried {
        respond(&pty);
    }
    let status = wait_for_child(&mut child, WAIT);
    let after = pty.termios_snapshot();
    let screen = pty.screen_when_finished(status.is_some());
    assert!(
        queried,
        "the rich terminal never queried the keyboard: {screen:?}"
    );
    assert!(status.is_some(), "keyboard test timed out: {screen:?}");
    assert_eq!(status.unwrap().success(), mode != "panic", "{screen:?}");
    assert_eq!(screen.matches(QUERY).count(), 1, "{screen:?}");
    assert_eq!(before, after);
    screen
}

fn exercise(mode: &str, reply: &str, key: &str, enable: &str, disable: &str) {
    let screen = drive(mode, |pty| {
        pty.type_in("a");
        pty.type_in(reply);
        pty.type_in("b");
        if pty.wait_for_screen(enable, WAIT) {
            pty.type_in(key);
        }
    });
    assert!(screen.contains("MODIFIED-KEY-RECEIVED"), "{screen:?}");
    let count = if mode == "loan" { 2 } else { 1 };
    assert_eq!(screen.matches(enable).count(), count, "{screen:?}");
    assert_eq!(screen.matches(disable).count(), count, "{screen:?}");
    assert!(screen.find(enable) < screen.find(disable));
    if mode == "loan" {
        let (before, after) = screen.split_once("SHELL-OWNS-INPUT").unwrap();
        assert!(before.contains(disable) && after.contains(enable));
        assert!(after.contains("ORDINARY-KEYS"), "{screen:?}");
    }
}

/// #1435. Previously no query was sent, so supporting terminals sent ordinary
/// Enter and the operator could submit a draft instead of inserting a newline.
#[test]
#[serial_test::serial(interaction_pty)]
#[ignore = "real-PTY acceptance tier; weekly, release, and scoped PTY CI only"]
fn enhanced_enter_is_negotiated_once_and_restored_on_panic() {
    exercise("panic", KITTY, "\x1b[13;2u", PUSH, POP);
}

/// A terminal answering only primary device attributes gets xterm input.
#[test]
#[serial_test::serial(interaction_pty)]
#[ignore = "real-PTY acceptance tier; weekly, release, and scoped PTY CI only"]
fn xterm_enter_uses_the_fallback_and_releases_the_mode() {
    exercise("xterm", XTERM, "\x1b[27;2;13~", ENABLE, RESET);
}

/// A prompt nested in the editor must not push another terminal mode.
/// A shell loan pops the active mode even when the shell unwinds.
#[test]
#[serial_test::serial(interaction_pty)]
#[ignore = "real-PTY acceptance tier; weekly, release, and scoped PTY CI only"]
fn a_nested_reader_and_a_cooked_loan_restore_the_right_owner() {
    exercise("loan", KITTY, "\x1b[13;2u", PUSH, POP);
}

/// The presenter captures stdout after taking the keyboard. All flag
/// changes still belong on the real terminal.
#[test]
#[serial_test::serial(interaction_pty)]
#[ignore = "real-PTY acceptance tier; weekly, release, and scoped PTY CI only"]
fn the_presenter_negotiates_outside_its_capture() {
    exercise("presenter", KITTY, "\x1b[13;2u", PUSH, POP);
}

/// Escape fragments and Unicode around an answer used to be discarded.
#[test]
#[serial_test::serial(interaction_pty)]
#[ignore = "real-PTY acceptance tier; weekly, release, and scoped PTY CI only"]
fn unrecognized_replies_remain_input() {
    exercise(
        "malformed",
        &format!("\x1b[?9xλ{KITTY}"),
        "\x1b[13;2u",
        PUSH,
        POP,
    );
}

/// An incomplete reply is bounded even when the terminal stays silent.
/// Ctrl+O remains the portable newline binding.
#[test]
#[serial_test::serial(interaction_pty)]
#[ignore = "real-PTY acceptance tier; weekly, release, and scoped PTY CI only"]
fn a_silent_terminal_replays_the_partial_reply_and_keeps_legacy_keys() {
    let screen = drive("timeout", |pty| {
        pty.type_in("a\x1b[?1;");
        if pty.wait_for_screen("PREFIX-RETURNED", WAIT) {
            pty.type_in("\x0f");
        }
    });
    for mode in [PUSH, POP, ENABLE, RESET] {
        assert!(!screen.contains(mode), "{screen:?}");
    }
}

/// This exercises submission in the actual editor, including cursor polling.
#[test]
#[serial_test::serial(interaction_pty)]
#[ignore = "real-PTY acceptance tier; weekly, release, and scoped PTY CI only"]
fn shift_enter_keeps_both_lines_in_the_draft() {
    let screen = drive("editor", |pty| {
        pty.type_in(KITTY);
        if pty.wait_for_screen(PUSH, WAIT) {
            pty.type_in("one\x1b[13;2utwo\r");
        }
    });
    assert!(screen.contains("MULTILINE-ACCEPTED"), "{screen:?}");
    assert_eq!(screen.matches(POP).count(), 1);
}

/// #1416. A decoded xterm Enter must reach the mounted editor as a
/// newline and leave both lines in a single submission.
#[test]
#[serial_test::serial(interaction_pty)]
#[ignore = "real-PTY acceptance tier; weekly, release, and scoped PTY CI only"]
fn xterm_shift_enter_keeps_both_lines_in_the_draft() {
    let screen = drive("editor-xterm", |pty| {
        pty.type_in(XTERM);
        if pty.wait_for_screen(ENABLE, WAIT) {
            pty.type_in("one\x1b[27;2;13~two\r");
        }
    });
    assert!(screen.contains("MULTILINE-ACCEPTED"), "{screen:?}");
    assert_eq!(screen.matches(ENABLE).count(), 1);
    assert_eq!(screen.matches(RESET).count(), 1);
}

/// A busy first render can run past the deadline. Both responses are
/// already queued and must be consumed before falling back.
#[test]
#[serial_test::serial(interaction_pty)]
#[ignore = "real-PTY acceptance tier; weekly, release, and scoped PTY CI only"]
fn an_answer_queued_behind_typing_survives_a_busy_first_frame() {
    let screen = drive("busy", |pty| {
        pty.type_in(&format!("a{KITTY}b\x1b[13;2u"));
    });
    assert!(screen.contains("MODIFIED-KEY-RECEIVED"), "{screen:?}");
    assert_eq!(screen.matches(PUSH).count(), 1);
    assert_eq!(screen.matches(POP).count(), 1);
}

/// A silent terminal still delivers a lone Esc. An Apple Terminal mapping
/// can also send the explicit Shift+Enter sequence without negotiation.
#[test]
#[serial_test::serial(interaction_pty)]
#[ignore = "real-PTY acceptance tier; weekly, release, and scoped PTY CI only"]
fn a_silent_peer_keeps_escape_and_mapped_shift_enter() {
    let screen = drive("silent", |pty| {
        pty.type_in("\x1b");
        if pty.wait_for_screen("ESCAPE-RETURNED", WAIT) {
            pty.type_in("\x1b[13;2u");
        }
    });
    assert!(screen.contains("ESCAPE-RETURNED"), "{screen:?}");
    assert!(!screen.contains(PUSH) && !screen.contains(ENABLE));
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 08:11 EST | Date: 2026-12-26
