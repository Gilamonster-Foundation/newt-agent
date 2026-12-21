use super::*;
use crossterm::event::Event;
use test_support::{
    ctrl, emacs_editor, key, line_text, nano_editor, special, type_chars, vi_editor, RecordingSink,
};

// ── #2006: vi state is SESSION state, not per-line state ───────────────

/// Drive one key into a mounted editor, discarding the scrollback it emits.
fn mounted_key(mounted: &mut MountedEditor, sink: &mut RecordingSink, key: KeyEvent) {
    mounted.on_event(Event::Key(key), sink).unwrap();
}

/// Drive a run of plain chars into a mounted editor.
fn mounted_chars(mounted: &mut MountedEditor, sink: &mut RecordingSink, s: &str) {
    for c in s.chars() {
        mounted_key(mounted, sink, key(c));
    }
}

fn sink_text(sink: &RecordingSink) -> String {
    sink.batches
        .iter()
        .flatten()
        .map(line_text)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Deleting the previous glyph left combining accents or part of a
/// joined emoji in the submitted draft. Exercise each real prompt preset.
#[test]
fn embedded_editor_backspace_removes_whole_glyphs_in_every_prompt() {
    for edit in [Edit::Emacs, Edit::Nano, Edit::Vi] {
        let mut mounted = MountedEditor::new(edit, None, vec![], "a👩‍🔬e\u{301}");
        let mut sink = RecordingSink::default();
        mounted_key(&mut mounted, &mut sink, special(KeyCode::Backspace));
        assert_eq!(mounted.editor.lines(), ["a👩‍🔬"]);
        mounted_key(&mut mounted, &mut sink, special(KeyCode::Backspace));
        assert_eq!(mounted.editor.lines(), ["a"]);
    }
}

/// A Vi change in a prompt used to join the new text to the next
/// word. Drive the mounted editor so host key routing is covered too.
#[test]
fn embedded_editor_change_word_preserves_the_next_separator() {
    let mut mounted = MountedEditor::new(Edit::Vi, None, vec![], "Verify the health checks.");
    let mut sink = RecordingSink::default();
    mounted_key(&mut mounted, &mut sink, special(KeyCode::Esc));
    mounted_chars(&mut mounted, &mut sink, "0cwRun");
    assert_eq!(mounted.editor.lines(), ["Run the health checks."]);
    assert_eq!(mounted.editor.cursor(), (0, 3));
    assert!(sink.batches.is_empty());
}

#[test]
fn vi_mode_survives_a_submit() {
    // #2006: Enter sends a line; it does not put the operator back in
    // INSERT behind their back.
    let mut mounted = MountedEditor::new(Edit::Vi, Some(1), Vec::new(), "hi");
    let mut sink = RecordingSink::default();
    mounted_key(&mut mounted, &mut sink, special(KeyCode::Esc)); // → NORMAL
    assert_eq!(mounted.editor.label(), "vi N");
    mounted_key(&mut mounted, &mut sink, special(KeyCode::Enter)); // submit
    assert_eq!(
        mounted.editor.label(),
        "vi N",
        "the mode the operator chose outlives the line they sent"
    );
}

#[test]
fn vi_jumplist_survives_a_submit() {
    // #2006: `Editor::new` threw the jumplist away with the mode.
    let mut mounted = MountedEditor::new(Edit::Vi, Some(1), Vec::new(), "a\nb\nc");
    let mut sink = RecordingSink::default();
    mounted_key(&mut mounted, &mut sink, special(KeyCode::Esc)); // → NORMAL
    mounted_chars(&mut mounted, &mut sink, "gg"); // records a jump origin
    mounted_key(&mut mounted, &mut sink, special(KeyCode::Enter)); // submit
    sink.batches.clear();
    mounted_chars(&mut mounted, &mut sink, ":jumps");
    mounted_key(&mut mounted, &mut sink, special(KeyCode::Enter));
    let text = sink_text(&sink);
    assert!(text.contains("jumps  back:"), ":jumps reported: {text:?}");
    assert!(
        !text.contains("back: —"),
        "the jump recorded before the submit is still there: {text:?}"
    );
}

#[test]
fn vi_last_find_survives_a_submit() {
    // #2006: `;` repeats the last `f`/`t` — across a submit too.
    let mut mounted = MountedEditor::new(Edit::Vi, Some(1), Vec::new(), "hello world");
    let mut sink = RecordingSink::default();
    mounted_key(&mut mounted, &mut sink, special(KeyCode::Esc)); // → NORMAL
    mounted_chars(&mut mounted, &mut sink, "0fw"); // find 'w'
    assert_eq!(mounted.editor.cursor().1, 6, "`fw` landed on the 'w'");
    mounted_key(&mut mounted, &mut sink, special(KeyCode::Enter)); // submit
    mounted_key(&mut mounted, &mut sink, special(KeyCode::Esc)); // NORMAL either way
    mounted_chars(&mut mounted, &mut sink, "i"); // → INSERT
    mounted_chars(&mut mounted, &mut sink, "hello world");
    mounted_key(&mut mounted, &mut sink, special(KeyCode::Esc)); // → NORMAL
    mounted_chars(&mut mounted, &mut sink, "0;"); // repeat the find
    assert_eq!(
        mounted.editor.cursor().1,
        6,
        "`;` still knows what `f` was looking for"
    );
}

#[test]
fn vi_pending_sequence_does_not_survive_a_submit() {
    // The other half of #2006's decision: mode/jumplist/last_find are
    // session state, but a half-typed `f`/`d`/count belongs to the line
    // that was just sent. An `f` left armed would eat the next `i`.
    let mut mounted = MountedEditor::new(Edit::Vi, Some(1), Vec::new(), "hi");
    let mut sink = RecordingSink::default();
    mounted_key(&mut mounted, &mut sink, special(KeyCode::Esc)); // → NORMAL
    mounted_chars(&mut mounted, &mut sink, "f"); // awaiting a search target
    mounted_key(&mut mounted, &mut sink, special(KeyCode::Enter)); // submit
    mounted_chars(&mut mounted, &mut sink, "iabc");
    assert_eq!(
        mounted.editor.lines(),
        ["abc"],
        "`i` opened INSERT; it was not swallowed as a stale search target"
    );
}

#[test]
fn vi_ctrl_c_at_an_idle_prompt_keeps_the_mode() {
    // #2006: `self.vi = Vi::new()` flipped a NORMAL operator into INSERT.
    // Real vim's `i_CTRL-C` is insert→normal; it is never normal→insert.
    let mut ed = vi_editor();
    type_chars(&mut ed, "hi");
    ed.input(special(KeyCode::Esc)); // → NORMAL
    ed.input(ctrl('c'));
    assert_eq!(ed.lines(), [""], "Ctrl-C still clears the draft");
    assert_eq!(ed.label(), "vi N", "…and leaves the mode alone");
}

#[test]
fn vi_ctrl_c_still_cancels_a_pending_sequence() {
    // Guards the replacement for the deleted `Vi::new()`: the draft is
    // gone, so an operator/search pending against it must go too.
    let mut ed = vi_editor();
    type_chars(&mut ed, "hi");
    ed.input(special(KeyCode::Esc)); // → NORMAL
    ed.input(key('f')); // awaiting a search target
    ed.input(ctrl('c'));
    type_chars(&mut ed, "iabc");
    assert_eq!(
        ed.lines(),
        ["abc"],
        "`i` opened INSERT; the pending `f` did not eat it"
    );
}

#[test]
fn vi_a_fresh_mount_still_starts_in_insert() {
    // The twin of the tests above: "persists" must not become "always
    // NORMAL". A session that has never pressed Esc opens in INSERT.
    let mounted = MountedEditor::new(Edit::Vi, Some(1), Vec::new(), "");
    assert_eq!(mounted.editor.label(), "vi I");
}

#[test]
fn vi_state_hands_off_across_a_remount() {
    // The seam the classic per-read driver and `SurfaceRequest::Reload`
    // use: a rebuilt mount adopts the outgoing one's vi state.
    let mut old = MountedEditor::new(Edit::Vi, Some(1), Vec::new(), "hello world");
    let mut sink = RecordingSink::default();
    mounted_key(&mut old, &mut sink, special(KeyCode::Esc)); // → NORMAL
    mounted_chars(&mut old, &mut sink, "0fw"); // find 'w'

    let mut new = MountedEditor::new(Edit::Vi, Some(1), Vec::new(), "hello world");
    new.adopt_vi(old.take_vi());
    assert_eq!(new.editor.label(), "vi N", "the mode came across");
    mounted_chars(&mut new, &mut sink, "0;");
    assert_eq!(
        new.editor.cursor().1,
        6,
        "…and so did the `;` repeat target"
    );
    assert_eq!(old.editor.label(), "vi I", "the outgoing mount is spent");
}

#[test]
fn mode_hint_promises_an_interrupt_only_while_a_turn_runs() {
    // Contract doc §3 item 4: at an idle prompt Ctrl-C clears the draft,
    // it does not interrupt anything. The affordance and the behavior
    // share one condition.
    for editor in [vi_editor(), emacs_editor(), nano_editor()] {
        let running = editor.mode_hint(true, false);
        let idle = editor.mode_hint(false, false);
        assert!(
            running.contains("^C interrupt"),
            "a running turn advertises the interrupt: {running:?}"
        );
        assert!(
            idle.contains("^C clear") && !idle.contains("interrupt"),
            "an idle prompt advertises what Ctrl-C actually does: {idle:?}"
        );
    }
    let mut normal = vi_editor();
    normal.input(special(KeyCode::Esc));
    assert!(normal.mode_hint(false, false).contains("^C clear"));
}

/// #2010: the `^D` half is idle-only, by the same rule as `^C`. During a
/// turn the session is not reading, so Ctrl-D exits nothing — a hint
/// that promised `^D exit` there was the invisible behaviour the
/// operator reported.
#[test]
fn mode_hint_promises_an_exit_only_while_idle() {
    for editor in [vi_editor(), emacs_editor(), nano_editor()] {
        let idle = editor.mode_hint(false, false);
        let running = editor.mode_hint(true, false);
        assert!(
            idle.contains("^D exit"),
            "an idle prompt advertises the exit: {idle:?}"
        );
        assert!(
            !running.contains("^D"),
            "a running turn must not promise an exit it cannot take: {running:?}"
        );
    }
}

/// #2010: Ctrl-D while a turn runs is acknowledged AT PRESS TIME — a
/// scrollback note saying where exit lives — and is NOT an `Eof` for the
/// presenter to drop on the floor. Idle, the same key is the EOF it
/// always was. (Whether a mid-turn Ctrl-D should escalate to an
/// interrupt is the operator's call; this pins only that it is heard.)
#[test]
fn ctrl_d_during_a_turn_is_acknowledged_not_dropped() {
    let mut mounted = MountedEditor::new(Edit::Nano, Some(1), Vec::new(), "");
    let mut sink = RecordingSink::default();
    // The field, not `set_turn_running`: that setter is unix-only (its
    // one caller is the cockpit), and this rule holds on every platform.
    mounted.turn_running = true;
    let outcome = mounted.on_event(Event::Key(ctrl('d')), &mut sink).unwrap();
    assert_eq!(outcome, None, "mid-turn Ctrl-D is not an EOF");
    let notes: Vec<String> = sink.batches.iter().flatten().map(line_text).collect();
    assert!(
        notes.iter().any(|l| l.contains("Ctrl-C interrupts")),
        "the press is answered with where exit and interrupt live: {notes:?}"
    );

    mounted.turn_running = false;
    let outcome = mounted.on_event(Event::Key(ctrl('d')), &mut sink).unwrap();
    assert_eq!(
        outcome,
        Some(EditorOutcome::Eof),
        "idle Ctrl-D is still EOF"
    );
}

#[test]
fn vi_unbound_normal_keys_do_not_stack_hints_in_scrollback() {
    // #3015: every unbound NORMAL key committed "vi NORMAL — press i to
    // insert" to durable scrollback, so identical lines stacked up. The
    // nudge is transient chrome: it shows in the footer, never the transcript.
    let mut mounted = MountedEditor::new(Edit::Vi, Some(1), Vec::new(), "hi");
    let mut sink = RecordingSink::default();
    mounted_key(&mut mounted, &mut sink, special(KeyCode::Esc)); // → NORMAL
    sink.batches.clear();
    mounted_chars(&mut mounted, &mut sink, "qqq");
    let text = sink_text(&sink);
    assert!(
        !text.contains("press i to insert"),
        "unbound keys must not write the hint to scrollback: {text:?}"
    );
    let footer: String = footer_line(&mounted.editor, "m", "e", None, "", true)
        .spans
        .iter()
        .map(|s| s.content.as_ref())
        .collect();
    assert!(
        footer.contains("press i to insert"),
        "the hint is still shown, transiently, in the footer: {footer:?}"
    );
    mounted_key(&mut mounted, &mut sink, key('l')); // a bound key clears it
    assert!(
        mounted.editor.hint().is_none(),
        "the next key clears the hint"
    );
}

/// #3334: the hint is where an operator learns the list is reachable. While
/// sub-agents exist it leads with the key, for every editor and both vi
/// modes, and keeps the turn-conditional half it always had.
#[test]
fn mode_hint_names_the_key_to_the_agent_list_only_while_agents_exist() {
    let mut normal = vi_editor();
    normal.input(special(KeyCode::Esc));
    for editor in [vi_editor(), normal, emacs_editor(), nano_editor()] {
        let with = editor.mode_hint(true, true);
        assert!(with.contains("↓ agents"), "{with:?}");
        assert!(with.contains("^C interrupt"), "{with:?}");
        let without = editor.mode_hint(true, false);
        assert!(!without.contains("agents"), "{without:?}");
    }
}

/// #3334: the list sits directly under the prompt, so ↓ past the prompt's
/// last row reaches it and ↑ from `main` returns. The control is the same
/// key with no sub-agents and while recalling history: it must stay what it
/// was, or the new path would have stolen a key.
///
/// Unix-only with `claim_set`, which is how this reads who has the keys and
/// which exists only where the cockpit that lists sub-agents does.
#[cfg(unix)]
#[test]
fn down_from_the_prompt_reaches_the_agent_list_and_up_from_main_returns() {
    let listed = |mounted: &MountedEditor| mounted.claim_set().is_live("agent-list");
    let mut mounted = MountedEditor::new(Edit::Vi, Some(1), vec!["earlier".to_string()], "");
    let mut sink = RecordingSink::default();
    let (up, down) = (special(KeyCode::Up), special(KeyCode::Down));

    mounted_key(&mut mounted, &mut sink, down);
    assert!(
        !listed(&mounted),
        "nothing to go down to without sub-agents"
    );

    let roster = newt_core::agentic::roster::Roster::monotonic();
    let _coder = roster.start("coder", None, "step");
    mounted.set_agents(crate::agent_list::AgentList {
        members: roster.rows(),
        now: roster.now(),
        headline: None,
    });

    // Recalling history: ↑ shows the earlier line, ↓ returns to the draft.
    mounted_key(&mut mounted, &mut sink, up);
    assert_eq!(mounted.editor.lines(), ["earlier"]);
    mounted_key(&mut mounted, &mut sink, down);
    assert!(
        !listed(&mounted),
        "the first ↓ only leaves the recalled line"
    );
    assert!(mounted.is_blank());

    // From the live draft ↓ moves to the list, on the first sub-agent: Enter
    // there asks for that sub-agent's log.
    mounted_key(&mut mounted, &mut sink, down);
    assert!(listed(&mounted));
    let coder = roster.rows()[0].id;
    let outcome = mounted
        .on_event(Event::Key(special(KeyCode::Enter)), &mut sink)
        .unwrap();
    assert!(matches!(
        outcome,
        Some(EditorOutcome::Agent(crate::agent_list::ListAction::View(id))) if id == coder
    ));

    // ↑ to `main`, ↑ again back to the prompt. The draft is untouched and ↑
    // is history recall again.
    mounted_key(&mut mounted, &mut sink, up);
    assert!(listed(&mounted));
    mounted_key(&mut mounted, &mut sink, up);
    assert!(!listed(&mounted));
    assert!(mounted.is_blank());
    mounted_key(&mut mounted, &mut sink, up);
    assert_eq!(mounted.editor.lines(), ["earlier"]);
}

// ── Palette argument completions reach the session as an ordinary line ──

/// `/mode `, Down, Enter runs the highlighted mode: the line is echoed and
/// handed to the session exactly as a typed-and-entered one would be, and
/// the editor is fresh afterwards. Tab only completes; nothing is sent.
#[test]
fn enter_on_a_palette_value_row_submits_the_completed_line() {
    use newt_core::operating_mode::OperatingMode;
    let mut mounted = MountedEditor::new(Edit::Emacs, Some(1), Vec::new(), "");
    mounted.set_completions(crate::palette::mode_completions(OperatingMode::Chat));
    let mut sink = RecordingSink::default();

    mounted_chars(&mut mounted, &mut sink, "/mode ");
    mounted_key(&mut mounted, &mut sink, special(KeyCode::Tab));
    assert_eq!(mounted.editor.lines(), ["/mode chat"]);
    assert!(sink.batches.is_empty(), "Tab completes; it sends nothing");

    // A submit keeps the tables: the next `/mode ` lists the values again.
    mounted_key(&mut mounted, &mut sink, special(KeyCode::Enter));
    sink.batches.clear();
    mounted_chars(&mut mounted, &mut sink, "/mode ");
    mounted_key(&mut mounted, &mut sink, special(KeyCode::Down));
    let outcome = mounted
        .on_event(Event::Key(special(KeyCode::Enter)), &mut sink)
        .unwrap();
    assert!(
        matches!(&outcome, Some(EditorOutcome::Line(line)) if line == "/mode dev"),
        "Enter on a value row runs it"
    );
    assert!(sink_text(&sink).contains("/mode dev"), "the line is echoed");
    assert!(mounted.is_blank(), "the editor starts fresh");
}

/// A counted Vi tab motion used to activate the next tab past its target.
/// The keyboard and the numbered /tab command must agree at the host boundary.
#[test]
fn embedded_editor_counted_gt_matches_the_numbered_command() {
    let mut mounted = MountedEditor::new(Edit::Vi, None, vec![], "");
    let mut sink = RecordingSink::default();
    mounted_key(&mut mounted, &mut sink, special(KeyCode::Esc));
    mounted_chars(&mut mounted, &mut sink, "2g");
    let outcome = mounted.on_event(Event::Key(key('t')), &mut sink).unwrap();
    let expected = crate::tabs::parse_tab_command("2").unwrap();
    assert_eq!(outcome, Some(EditorOutcome::Tab(expected)));
}
