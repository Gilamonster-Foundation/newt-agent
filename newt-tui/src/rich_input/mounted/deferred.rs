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
    let caret = editor.editor.cursor();
    let received = editor.on_event(key(KeyCode::Enter), &mut Pending).unwrap();
    assert!(matches!(received,Some(EditorOutcome::Line(s)) if s=="  one  \nsecond "));
    assert_eq!(editor.draft(), "  one  \nsecond ");
    assert_eq!(editor.editor.cursor(), caret);
    editor.reset_after_submit();
    assert_eq!(editor.draft(), "");
}

fn chrome() -> Chrome<'static> {
    Chrome {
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
    }
}

/// A click must undo exactly the projection on screen. The last row
/// of a long draft is scrolled into view, a wide glyph occupies two
/// cells, and a shell draft has a marker in place of its hidden prefix.
#[cfg(feature = "live-spill")]
#[test]
fn embedded_editor_maps_clicks_through_the_last_visible_rows() {
    use ratatui::{backend::TestBackend, layout::Rect, Terminal};

    for (width, gutter, draft, marker, extra) in [
        (
            12,
            1,
            "zero\none\ntwo\nthree\nfour\n1234567890 e\u{301}界xy",
            "界",
            1,
        ),
        (11, 0, "a long overhang reaches the next @row", "@", 0),
        (30, 20, "1\n2\n3\n4\n5\n6\nabcdefghijklmn@xyz", "@", 0),
        (31, 20, "  !echo @alpha", "@", 0),
        (15, 2, "   !echo test", "!", 0),
    ] {
        for mode in [Edit::Vi, Edit::Nano, Edit::Emacs] {
            let area = Rect::new(3, 2, width, 5);
            let mut terminal = Terminal::new(TestBackend::new(40, 9)).unwrap();
            let mut mounted = MountedEditor::new(mode, Some(gutter), vec![], draft);
            terminal
                .draw(|f| mounted.draw_in(f, area, chrome(), true))
                .unwrap();
            let buf = terminal.backend().buffer();
            let (col, row) = (area.top()..area.bottom())
                .flat_map(|y| (area.left()..area.right()).map(move |x| (x, y)))
                .find(|&pos| buf[pos].symbol() == marker)
                .unwrap_or_else(|| panic!("{draft:?} {buf:?}"));
            // Neither an outside click nor a declined focus request moves the caret.
            assert!(!mounted.click(col, 0, || panic!("outside the prompt")));
            assert!(!mounted.click(col, row, || false));
            assert_eq!(mounted.editor.cursor_byte(), draft.len());
            assert!(mounted.click(col + extra, row, || true));
            let offset = draft.find(marker).unwrap();
            assert_eq!(mounted.editor.cursor_byte(), offset, "{draft:?}");
            mounted
                .on_event(Event::Paste("+".into()), &mut Pending)
                .unwrap();
            assert_eq!(
                mounted.draft(),
                format!("{}+{}", &draft[..offset], &draft[offset..])
            );
            assert!(!mounted.click(col, row, || panic!("the old view is stale")));
        }
    }
}

/// A resize or inspector can change the rendered projection, never the
/// underlying selection. Use both the overhang and wide-gutter editors.
#[test]
fn inspection_and_reflow_preserve_multiline_selection_and_caret() {
    use ratatui::{backend::TestBackend, Terminal};
    let chrome = chrome();
    let draft = "  keep    these words\nnext line 界\na third line";
    for gutter in [Some(1), Some(20)] {
        let mut editor = MountedEditor::new(Edit::Emacs, gutter, vec![], draft);
        let end = draft.find("next line").unwrap() + 6;
        assert!(editor.editor.select_bytes(4, end));
        let caret = editor.editor.cursor();
        let selection = editor.editor.selection().unwrap();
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
            assert_eq!(editor.editor.cursor(), caret);
            assert_eq!(editor.editor.selection(), Some(selection));
            assert_eq!(editor.draft(), draft);
        }
    }
}

/// The inline overhang used to hide selections, so a replacement could
/// delete unseen text. Check the actual styled cells across a soft wrap.
#[test]
fn embedded_editor_marks_the_selection_without_highlighting_the_prompt_or_indent() {
    use super::super::draw_overhang;
    use ratatui::{backend::TestBackend, style::Modifier, Terminal};
    let mut editor = Editor::new(Edit::Vi);
    editor.set_text("ab猫defgh\nmore");
    assert!(editor.select_bytes(1, "ab猫defgh\nmo".len()));
    let mut terminal = Terminal::new(TestBackend::new(7, 5)).unwrap();
    terminal
        .draw(|frame| {
            draw_overhang(
                frame,
                frame.area(),
                &"> ".into(),
                &editor.presentation(),
                1,
                None,
                true,
            );
        })
        .unwrap();
    let cells = terminal.backend().buffer().content.iter();
    let marked: String = cells
        .filter(|cell| cell.modifier.contains(Modifier::REVERSED))
        .map(|cell| cell.symbol())
        .collect();
    assert_eq!(marked, "b猫defghmo");
}
