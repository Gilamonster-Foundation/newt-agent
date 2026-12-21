//! #3794. The cockpit must hand over an exact draft before clearing it.
use super::*;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

struct Pending;
impl ScrollbackSink for Pending {
    fn defers_submission(&self) -> bool {
        true
    }
    fn insert(&mut self, _: Vec<ratatui::text::Line<'static>>) -> std::io::Result<()> {
        panic!("the editor cannot publish an unaccepted prompt")
    }
}

#[test]
fn deferred_acceptance_holds_the_buffer_and_caret_for_a_rejected_send() {
    let mut editor = MountedEditor::new(Edit::Emacs, None, vec![], "  one  \nsecond ");
    let key = |k| Event::Key(KeyEvent::new(k, KeyModifiers::NONE));
    editor.on_event(key(KeyCode::Left), &mut Pending).unwrap();
    let caret = editor.textarea.cursor();
    let received = editor.on_event(key(KeyCode::Enter), &mut Pending).unwrap();
    assert!(matches!(received,Some(EditorOutcome::Line(s)) if s=="  one  \nsecond "));
    assert_eq!(editor.textarea.lines().join("\n"), "  one  \nsecond ");
    assert_eq!(editor.textarea.cursor(), caret);
    editor.reset_after_submit();
    assert_eq!(editor.textarea.lines().join("\n"), "");
}

/// A resize or inspector can change the rendered projection, never the
/// underlying selection. Use both the overhang and wide-gutter editors.
#[test]
fn inspection_and_reflow_preserve_multiline_selection_and_caret() {
    use ratatui::{backend::TestBackend, Terminal};
    use tui_textarea::CursorMove;
    let chrome = Chrome {
        mouse_handed_back: false,
        headline: "",
        modal: None,
        model: "local",
        endpoint: "",
        gauge: None,
        session: "",
        background_jobs: &[],
        tabs: &[],
        tools: "",
    };
    let draft = "  keep    these words\nnext line 界\na third line";
    for gutter in [Some(1), Some(20)] {
        let mut editor = MountedEditor::new(Edit::Emacs, gutter, vec![], draft);
        editor.textarea.move_cursor(CursorMove::Jump(0, 4));
        editor.textarea.start_selection();
        editor.textarea.move_cursor(CursorMove::Jump(1, 6));
        let caret = editor.textarea.cursor();
        let selection = editor.textarea.selection_range().unwrap();
        for (w, h, inspect) in [
            (80, 12, false),
            (35, 5, true),
            (35, 4, false),
            (80, 12, true),
        ] {
            let height = editor.wanted_rows(w, h, &chrome).min(h);
            let mut terminal = Terminal::new(TestBackend::new(w, height)).unwrap();
            terminal
                .draw(|f| editor.draw_in(f, f.area(), chrome, inspect))
                .unwrap();
            assert_eq!(editor.textarea.cursor(), caret);
            assert_eq!(editor.textarea.selection_range(), Some(selection));
            assert_eq!(editor.textarea.lines().join("\n"), draft);
        }
    }
}
