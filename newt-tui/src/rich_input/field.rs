//! A visible one-line answer mounted in the Rich TUI's Ratatui 0.29 frames.
//! Secrets, decisions and choice aliases stay with the original readers.
use std::cell::Cell;

use crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use newt_core::tty::{str_width, theme::Role};
use newtui::editor::{Edit, Editor, Mode, Step};
use ratatui::{
    layout::Rect,
    style::Modifier,
    text::{Line, Span},
    Frame,
};

use super::{editor::stroke, geometry::cell_offset, AgentEditor};

pub(crate) enum Answer {
    Editing,
    Accept,
    Cancel,
}

/// Only the editor owns the value. The remembered cells belong to the last draw.
pub(crate) struct TextField {
    editor: Editor,
    visible: Cell<(Rect, usize)>,
    message: Option<String>,
}

impl TextField {
    pub(crate) fn new(edit: Edit) -> Self {
        Self {
            editor: Editor::single_line(edit),
            visible: Cell::default(),
            message: None,
        }
    }

    pub(crate) fn text(&self) -> &str {
        &self.editor.lines()[0]
    }

    pub(crate) fn label(&self) -> &str {
        self.message
            .as_deref()
            .unwrap_or_else(|| self.editor.header_mode())
    }

    pub(crate) fn clear(&mut self) {
        self.visible.take();
        self.editor.set_text("");
        self.message = None;
    }

    pub(crate) fn paste(&mut self, value: &str) {
        if !self.editor.confirming() && self.editor.ex().is_none() {
            let plain: String = value.chars().filter(|c| !c.is_control()).collect();
            self.visible.take();
            self.editor.insert(&plain);
            self.message = None;
        }
    }

    /// A plain Escape cancels the parent after any modal editing step.
    /// Keep the empty answer's original one-key way out.
    pub(crate) fn editing(&self) -> bool {
        self.editor.confirming()
            || self.editor.ex().is_some()
            || self.editor.pending()
            || self.editor.mode() == Some(Mode::Visual)
            || self.editor.mode() == Some(Mode::Insert) && !self.text().is_empty()
    }

    pub(crate) fn key(&mut self, key: KeyEvent) -> Answer {
        if key.code == KeyCode::Esc && !self.editing() {
            return Answer::Cancel;
        }
        // A queued click cannot reuse a crop from a previous draft.
        self.visible.take();
        let result = self.editor.handle(stroke(key));
        self.message = self.editor.take_message();
        match result {
            Step::Submit | Step::SubmitQuit => Answer::Accept,
            Step::Eof => Answer::Cancel,
            Step::Tab(_) | Step::Continue | Step::Ignored => Answer::Editing,
        }
    }

    pub(crate) fn mouse(&mut self, mouse: MouseEvent) {
        let (area, first) = self.visible.get();
        if mouse.kind == MouseEventKind::Down(MouseButton::Left)
            && area.contains((mouse.column, mouse.row).into())
            && self.editor.ex().is_none()
            && !self.editor.confirming()
        {
            let col = usize::from(mouse.column - area.x);
            let offset = first + cell_offset(&self.text()[first..], col, false);
            self.editor.set_cursor_byte(offset);
        }
    }

    pub(crate) fn draw(&self, frame: &mut Frame, area: Rect, prefix: &str) {
        self.visible.set((Rect::default(), 0));
        if area.is_empty() {
            return;
        }
        let modal = if self.editor.confirming() {
            Some("Accept answer? [y/N]".to_owned())
        } else {
            self.editor.ex().map(|text| format!(":{text}"))
        };
        let text = modal.as_deref().unwrap_or_else(|| self.text());
        let caret = if modal.is_some() {
            text.len()
        } else {
            self.editor.cursor_byte()
        };
        let width = usize::from(area.width);
        let mark = if str_width(prefix) < width {
            prefix
        } else {
            ""
        };
        let pad = str_width(mark) as u16;
        let content = Rect::new(area.x + pad, area.y, area.width - pad, 1);
        let skip = (str_width(&text[..caret]) + 1).saturating_sub(usize::from(content.width));
        let first = cell_offset(text, skip, true);
        if modal.is_none() {
            self.visible.set((content, first));
        }
        let mut spans = vec![Span::styled(mark, crate::theme::style(Role::Accent))];
        let style = crate::theme::style(Role::Text);
        if let Some(range) = self.editor.selection_bytes().filter(|_| modal.is_none()) {
            let start = range.start.max(first);
            let end = range.end.max(first);
            spans.push(Span::styled(&text[first..start], style));
            spans.push(Span::styled(
                &text[start..end],
                style.add_modifier(Modifier::REVERSED),
            ));
            spans.push(Span::styled(&text[end..], style));
        } else {
            spans.push(Span::styled(&text[first..], style));
        }
        frame.render_widget(Line::from(spans), area);
        let col = str_width(&text[first..caret]) as u16;
        frame.set_cursor_position((content.x + col.min(content.width - 1), content.y));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyModifiers, MouseEvent};
    use ratatui::{backend::TestBackend, Terminal};

    fn key(field: &mut TextField, code: KeyCode) -> Answer {
        field.key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn click(field: &mut TextField, column: u16, row: u16) {
        field.mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        });
    }

    #[test]
    fn clicks_use_terminal_cells_inside_the_last_drawn_answer_only() {
        for edit in [Edit::Emacs, Edit::Vi, Edit::Nano] {
            let mut input = TextField::new(edit);
            let mut terminal = Terminal::new(TestBackend::new(40, 12)).unwrap();
            input.paste("123456789界e\u{301}z");
            terminal
                .draw(|frame| input.draw(frame, Rect::new(6, 4, 8, 1), "> "))
                .unwrap();
            click(&mut input, 10, 4);
            click(&mut input, 10, 5);
            key(&mut input, KeyCode::Char('!'));
            assert_eq!(input.text(), "123456789!界e\u{301}z");
            terminal
                .draw(|frame| input.draw(frame, Rect::new(3, 3, 29, 1), "> "))
                .unwrap();
            click(&mut input, 18, 3);
            key(&mut input, KeyCode::Backspace);
            assert_eq!(input.text(), "123456789!界z");
            terminal
                .draw(|frame| input.draw(frame, Rect::new(0, 0, 1, 1), "> "))
                .unwrap();
            assert!(matches!(key(&mut input, KeyCode::Enter), Answer::Accept));
        }
    }

    /// A click queued behind a clear must not index into the old,
    /// horizontally scrolled answer before the next draw.
    #[test]
    fn stale_click_after_clear_ignores_the_old_crop() {
        let mut field = TextField::new(Edit::Emacs);
        field.paste("A long visible answer");
        let mut terminal = Terminal::new(TestBackend::new(8, 1)).unwrap();
        terminal
            .draw(|frame| field.draw(frame, frame.area(), "> "))
            .unwrap();
        field.clear();
        click(&mut field, 3, 0);
        assert_eq!(field.text(), "");
    }

    #[test]
    fn vi_confirms_only_this_answer_and_never_turns_a_paste_into_a_command() {
        let mut input = TextField::new(Edit::Vi);
        input.paste("north\r\nwest");
        assert!(matches!(key(&mut input, KeyCode::Esc), Answer::Editing));
        for c in ":wq".chars() {
            key(&mut input, KeyCode::Char(c));
        }
        assert!(matches!(key(&mut input, KeyCode::Enter), Answer::Editing));
        input.paste("y\n");
        assert_eq!(input.text(), "northwest");
        assert!(matches!(
            key(&mut input, KeyCode::Char('n')),
            Answer::Editing
        ));
        for c in ":w".chars() {
            key(&mut input, KeyCode::Char(c));
        }
        assert!(matches!(key(&mut input, KeyCode::Enter), Answer::Accept));
        assert!(matches!(key(&mut input, KeyCode::Esc), Answer::Cancel));
    }

    #[test]
    fn each_field_keeps_its_preset_and_undo_history() {
        let mut nano = TextField::new(Edit::Nano);
        let mut emacs = TextField::new(Edit::Emacs);
        for field in [&mut nano, &mut emacs] {
            field.paste("note");
        }
        let ctrl = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL);
        emacs.key(ctrl('a'));
        key(&mut emacs, KeyCode::Char('*'));
        nano.key(ctrl('k'));
        assert_eq!(emacs.text(), "*note");
        assert!(nano.text().is_empty());
        nano.key(ctrl('u'));
        assert_eq!(nano.text(), "note");
        assert!(matches!(nano.key(ctrl('x')), Answer::Cancel));
        assert!(matches!(emacs.key(ctrl('x')), Answer::Editing));
    }
}
