use super::*;
use test_support::{ctrl, emacs_editor, key, nano_editor, special, type_chars, vi_editor};

/// Drive `:`-command `cmd` from NORMAL and return the Enter step.
fn run_ex(ed: &mut Editor, cmd: &str) -> Step {
    ed.input(special(KeyCode::Esc)); // INSERT → NORMAL
    ed.input(key(':'));
    for c in cmd.chars() {
        ed.input(key(c));
    }
    ed.input(special(KeyCode::Enter))
}

#[test]
fn vi_unbound_normal_key_emits_a_hint() {
    // #530: an unbound NORMAL key gives feedback instead of silently
    // swallowing the keypress.
    let mut ed = vi_editor();
    type_chars(&mut ed, "hi");
    ed.input(special(KeyCode::Esc)); // → NORMAL
    ed.input(key('q')); // unbound in NORMAL

    // #3015: the hint is transient footer chrome, not a scrollback note.
    assert!(ed.take_message().is_none(), "no scrollback note");
    let msg = ed
        .hint()
        .expect("an unbound NORMAL key should surface a hint");
    assert!(msg.contains("insert"), "hint nudges toward insert: {msg:?}");
    assert_eq!(ed.lines(), &["hi"], "`q` still types nothing in NORMAL");
}

#[test]
fn vi_w_submits_like_enter() {
    let mut ed = vi_editor();
    type_chars(&mut ed, "hello");
    // `:w` = write = submit, no confirm.
    assert_eq!(run_ex(&mut ed, "w"), Step::Submit);
    assert!(!ed.confirming());
}

#[test]
fn vi_wq_confirms_then_y_submit_quits() {
    let mut ed = vi_editor();
    type_chars(&mut ed, "ship it");
    // `:wq` arms a [y/N] confirm rather than submitting outright.
    assert_eq!(
        run_ex(&mut ed, "wq"),
        Step::Continue,
        ":wq must not submit until confirmed"
    );
    assert!(ed.confirming());
    assert_eq!(
        prompt_line(&ed, false).to_string(),
        "send prompt then quit? [y/N] "
    );
    // `y` commits → submit-then-end-and-quit.
    assert_eq!(ed.input(key('y')), Step::SubmitQuit);
    assert!(!ed.confirming(), "confirm cleared after answer");
}

#[test]
fn vi_wq_confirm_cancels_on_n_or_enter() {
    for answer in [KeyCode::Char('n'), KeyCode::Enter, KeyCode::Esc] {
        let mut ed = vi_editor();
        type_chars(&mut ed, "keep editing");
        assert_eq!(run_ex(&mut ed, "wq"), Step::Continue);
        // Anything but y/Y dumps the user back into editing — no submit.
        assert_eq!(
            ed.input(special(answer)),
            Step::Continue,
            "{answer:?} cancels the confirm"
        );
        assert!(!ed.confirming(), "confirm cleared on cancel");
        // The buffer survived the aborted quit.
        assert_eq!(ed.lines(), &["keep editing".to_string()]);
    }
}

#[test]
fn vi_wq_bang_forces_without_confirm() {
    let mut ed = vi_editor();
    type_chars(&mut ed, "no prompt");
    // The `!` form means "I'm sure" — straight to SubmitQuit.
    assert_eq!(run_ex(&mut ed, "wq!"), Step::SubmitQuit);
    assert!(!ed.confirming());
}

#[test]
fn vi_q_quits_without_sending() {
    let mut ed = vi_editor();
    type_chars(&mut ed, "discard me");
    assert_eq!(run_ex(&mut ed, "q"), Step::Eof);
}

#[test]
fn nano_is_modeless_and_labeled() {
    let mut ed = nano_editor();
    assert_eq!(ed.label(), "nano");
    // Modeless like emacs: typing inserts text, no NORMAL mode.
    type_chars(&mut ed, "plain text");
    assert_eq!(ed.label(), "nano", "no mode flip");
    assert_eq!(ed.lines(), &["plain text".to_string()]);
    // Enter still submits; Ctrl-O still newlines (shared handling).
    assert_eq!(ed.input(ctrl('o')), Step::Continue);
    assert_eq!(ed.input(special(KeyCode::Enter)), Step::Submit);
    assert_eq!(ed.mode(), None);
    assert_eq!(emacs_editor().mode(), None);
    assert!(vi_editor().mode().is_some());
}

#[test]
fn emacs_enter_submits_and_ctrl_o_inserts_newline() {
    let mut ed = emacs_editor();
    type_chars(&mut ed, "hello");
    // Ctrl-O adds a line without submitting.
    assert_eq!(ed.input(ctrl('o')), Step::Continue);
    type_chars(&mut ed, "world");
    assert_eq!(ed.lines().len(), 2, "two lines after Ctrl-O");
    // Plain Enter submits.
    assert_eq!(ed.input(special(KeyCode::Enter)), Step::Submit);
}

#[test]
fn shift_enter_inserts_newline_without_submitting() {
    let nl = || KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT);
    let mut ed = emacs_editor();
    type_chars(&mut ed, "line one");
    assert_eq!(ed.input(nl()), Step::Continue, "Shift-Enter newline");
    type_chars(&mut ed, "line two");
    assert_eq!(ed.lines().len(), 2, "Shift-Enter added a line");

    // Same in vi INSERT mode (shared handling runs before mode dispatch).
    let mut ed = vi_editor();
    type_chars(&mut ed, "vi line");
    assert_eq!(ed.input(nl()), Step::Continue);
    assert_eq!(ed.lines().len(), 2, "Shift-Enter newline in vi too");

    // Ctrl-Enter is NOT bound (macOS intercepts it at the terminal layer);
    // a plain Enter with no continuation still submits, unaffected.
    let mut ed = emacs_editor();
    type_chars(&mut ed, "x");
    assert_eq!(ed.input(special(KeyCode::Enter)), Step::Submit);
}

#[test]
fn ctrl_o_is_newline_in_modeless_but_reserved_in_vi() {
    // Emacs / nano: Ctrl-O inserts a newline (idiomatic open-line).
    for ed_factory in [emacs_editor as fn() -> Editor, nano_editor] {
        let mut ed = ed_factory();
        type_chars(&mut ed, "a");
        assert_eq!(ed.input(ctrl('o')), Step::Continue);
        assert_eq!(ed.lines().len(), 2, "Ctrl-O newline in modeless mode");
    }
    // Vi: Ctrl-O is reserved (jumplist / insert-normal) — it must NOT insert
    // a newline. In INSERT it is currently a no-op (a documented gap), so the
    // buffer stays a single line; vi users open lines with `o`/`O`.
    let mut ed = vi_editor();
    type_chars(&mut ed, "vi");
    assert_eq!(ed.input(ctrl('o')), Step::Continue);
    assert_eq!(ed.lines().len(), 1, "Ctrl-O does NOT newline in vi");
}

#[test]
fn enter_continues_an_open_bang_line() {
    let mut ed = emacs_editor();
    // A `! …\` host-shell line is mid-continuation → Enter adds a line.
    type_chars(&mut ed, "! ls \\");
    assert_eq!(ed.input(special(KeyCode::Enter)), Step::Continue);
    assert_eq!(ed.lines().len(), 2, "Enter continued the bang line");
}

#[test]
fn ctrl_c_abandons_line_and_ctrl_d_empty_is_eof() {
    let mut ed = emacs_editor();
    // Ctrl-C abandons the current line (clears it) and stays in the session.
    type_chars(&mut ed, "throwaway");
    assert_eq!(ed.input(ctrl('c')), Step::Continue, "Ctrl-C does not exit");
    assert!(
        buffer_is_empty(&ed.presentation()),
        "Ctrl-C cleared the buffer"
    );
    // Ctrl-D on the now-empty buffer is EOF (exit).
    assert_eq!(ed.input(ctrl('d')), Step::Eof, "Ctrl-D empty → EOF");
    // Ctrl-D with content submits instead.
    type_chars(&mut ed, "x");
    assert_eq!(ed.input(ctrl('d')), Step::Submit);
}

#[test]
fn vi_ex_wq_submits_and_q_is_eof() {
    let mut ed = vi_editor();
    type_chars(&mut ed, "payload");
    ed.input(special(KeyCode::Esc));
    // `:wq` arms the send-then-end-and-quit confirm (see the dedicated
    // confirm tests); it does NOT submit outright.
    ed.input(key(':'));
    assert_eq!(ed.ex(), Some(""), "ex line is active");
    ed.input(key('w'));
    ed.input(key('q'));
    assert_eq!(ed.input(special(KeyCode::Enter)), Step::Continue);
    assert!(ed.confirming());

    // `:q` → EOF.
    let mut ed = vi_editor();
    ed.input(special(KeyCode::Esc));
    ed.input(key(':'));
    ed.input(key('q'));
    assert_eq!(ed.input(special(KeyCode::Enter)), Step::Eof);
}

#[test]
fn mode_idiomatic_exit_keys() {
    // emacs: C-x C-c quits.
    let mut ed = emacs_editor();
    assert_eq!(ed.input(ctrl('x')), Step::Continue, "C-x arms prefix");
    assert_eq!(ed.input(ctrl('c')), Step::Eof, "C-x C-c → exit");
    // emacs: C-x then a non-C-c key cancels the prefix (no exit); a bare
    // Ctrl-C afterwards abandons the line (not exit), not part of a sequence.
    let mut ed = emacs_editor();
    ed.input(ctrl('x'));
    type_chars(&mut ed, "a"); // cancels the prefix, inserts 'a'
    assert_eq!(ed.lines(), &["a".to_string()]);
    assert_eq!(
        ed.input(ctrl('c')),
        Step::Continue,
        "bare C-c abandons the line, does not exit"
    );
    assert!(
        buffer_is_empty(&ed.presentation()),
        "bare C-c cleared the line"
    );
    // nano: ^X exits directly.
    let mut ed = nano_editor();
    assert_eq!(ed.input(ctrl('x')), Step::Eof, "nano ^X → exit");
    // vi: C-x is not an exit key (uses :q); it does nothing special here.
    let mut ed = vi_editor();
    assert_eq!(ed.input(ctrl('x')), Step::Continue, "vi C-x → no exit");
}

#[test]
fn mode_idiomatic_help_keys_queue_a_cheatsheet() {
    // nano: Ctrl-G.
    let mut ed = nano_editor();
    assert_eq!(ed.input(ctrl('g')), Step::Continue);
    assert!(ed.take_message().unwrap().starts_with("nano"));
    // emacs: Ctrl-h.
    let mut ed = emacs_editor();
    assert_eq!(ed.input(ctrl('h')), Step::Continue);
    assert!(ed.take_message().unwrap().starts_with("emacs"));
    // vi: `:help`.
    let mut ed = vi_editor();
    ed.input(special(KeyCode::Esc));
    ed.input(key(':'));
    for c in "help".chars() {
        ed.input(key(c));
    }
    ed.input(special(KeyCode::Enter));
    assert!(ed.take_message().unwrap().starts_with("vi"));
    // The help key in the wrong mode does nothing special: Ctrl-G in emacs
    // is not help (no message queued).
    let mut ed = emacs_editor();
    ed.input(ctrl('g'));
    assert!(ed.take_message().is_none());
}

#[test]
fn vi_colon_jumps_queues_a_note() {
    let mut ed = vi_editor();
    ed.input(special(KeyCode::Esc));
    ed.input(key(':'));
    for c in "jumps".chars() {
        ed.input(key(c));
    }
    ed.input(special(KeyCode::Enter));
    assert!(
        ed.take_message().is_some(),
        ":jumps queued a scrollback note"
    );
    assert!(ed.take_message().is_none(), "note is one-shot");
}
