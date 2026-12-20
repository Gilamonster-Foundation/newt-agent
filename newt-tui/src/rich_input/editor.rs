//! Map the host's Crossterm events and inline presentation to NewtUI.
//! The shared widget owns the only editable copy of the draft.
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use newtui::editor::{Command, Edit, Editor, Input, Key, Mode, Step, Tab};
use ratatui::style::{Modifier, Style};
use tui_textarea::{CursorMove, TextArea};

use crate::tabs::TabAction;

/// The application uses a different Crossterm version from NewtUI's optional
/// Ratatui adapter. Translate the input once, for both the prompt and forms.
pub(crate) fn stroke(event: KeyEvent) -> Input {
    let key = match event.code {
        KeyCode::Char(c) => Key::Char(c),
        KeyCode::F(n) => Key::F(n),
        KeyCode::Esc => Key::Esc,
        KeyCode::Enter => Key::Enter,
        KeyCode::Backspace => Key::Backspace,
        KeyCode::Delete => Key::Delete,
        KeyCode::Tab | KeyCode::BackTab => Key::Tab,
        KeyCode::Left => Key::Left,
        KeyCode::Right => Key::Right,
        KeyCode::Up => Key::Up,
        KeyCode::Down => Key::Down,
        KeyCode::Home => Key::Home,
        KeyCode::End => Key::End,
        KeyCode::PageUp => Key::PageUp,
        KeyCode::PageDown => Key::PageDown,
        _ => Key::Null,
    };
    Input {
        key,
        ctrl: event.modifiers.contains(KeyModifiers::CONTROL),
        alt: event.modifiers.contains(KeyModifiers::ALT),
        shift: event.modifiers.contains(KeyModifiers::SHIFT) || event.code == KeyCode::BackTab,
    }
}

/// Convert the number typed in `2gt` to the same index as `/tab 2`.
pub(super) fn tab_action(tab: Tab) -> TabAction {
    match tab {
        Tab::Next => TabAction::Next,
        Tab::Prev(n) => TabAction::Prev(n),
        Tab::Goto(n) => TabAction::Goto(n.saturating_sub(1)),
    }
}

pub(super) trait AgentEditor {
    fn input(&mut self, key: KeyEvent) -> Step;
    fn presentation(&self) -> TextArea<'static>;
    fn mode_hint(&self, turn_running: bool, agents: bool) -> String;
    fn header_mode(&self) -> &'static str;
    #[cfg(unix)]
    fn claims(&self, claims: &mut precedence_ladder::ClaimSet);
    #[cfg(test)]
    fn label(&self) -> &'static str;
}

impl AgentEditor for Editor {
    fn input(&mut self, key: KeyEvent) -> Step {
        if key.code == KeyCode::Enter && !self.confirming() {
            // The prompt keeps its existing explicit newline even when
            // the operator has a partially typed ex command.
            if self.ex().is_some() && key.modifiers.contains(KeyModifiers::SHIFT) {
                self.insert("\n");
                return Step::Continue;
            }
            if self.ex().is_none() && crate::footer_continues(&self.text()) {
                return self.command(Command::Newline);
            }
        }
        self.handle(stroke(key))
    }

    // Project onto the host's Ratatui 0.29 drawing path. Moving the anchor
    // first preserves selections in either direction across a redraw.
    fn presentation(&self) -> TextArea<'static> {
        let mut ta = TextArea::new(self.lines().to_vec());
        let jump = |(row, col): (usize, usize)| {
            CursorMove::Jump(
                u16::try_from(row).unwrap_or(u16::MAX),
                u16::try_from(col).unwrap_or(u16::MAX),
            )
        };
        let cursor = self.cursor();
        if let Some((a, b)) = self.selection() {
            ta.move_cursor(jump(if cursor == a { b } else { a }));
            ta.start_selection();
        }
        ta.move_cursor(jump(cursor));
        let hint = match self.edit() {
            Edit::Vi => "type…  (Esc=NORMAL · o/O open line · Enter submit · :help · :q quit)",
            Edit::Nano => "type…  (Enter submit · Ctrl-O/Shift-Enter newline · ^G help · ^X exit)",
            Edit::Emacs => {
                "type…  (Enter submit · Ctrl-O/Shift-Enter newline · Ctrl-h help · C-x C-c exit)"
            }
        };
        ta.set_placeholder_text(hint);
        ta.set_cursor_style(Style::default().add_modifier(Modifier::REVERSED));
        ta.set_cursor_line_style(Style::default());
        ta
    }

    // The presenter's Escape ladder must give the editor the first chance
    // to cancel a confirmation, prefix, selection or Insert mode (#2005).
    #[cfg(unix)]
    fn claims(&self, claims: &mut precedence_ladder::ClaimSet) {
        let Some(mode) = self.mode() else { return };
        if self.confirming() {
            claims.claiming("vi-confirm");
        }
        if self.ex().is_some() {
            claims.claiming("vi-ex");
        }
        if mode == Mode::Insert {
            claims.claiming("vi-insert");
        }
        if self.pending() || mode == Mode::Visual {
            claims.claiming("vi-pending");
        }
    }

    #[cfg(test)]
    fn label(&self) -> &'static str {
        match self.mode() {
            Some(Mode::Normal) => "vi N",
            Some(Mode::Insert) => "vi I",
            Some(Mode::Visual) => "vi V",
            None => self.header_mode(),
        }
    }

    fn header_mode(&self) -> &'static str {
        match self.mode() {
            Some(Mode::Normal) => "vi --NORMAL--",
            Some(Mode::Insert) => "vi --INSERT--",
            Some(Mode::Visual) => "vi --VISUAL--",
            None if self.edit() == Edit::Nano => "nano",
            None => "emacs",
        }
    }

    // #2006 and #2010. The same condition controls the hint and the action.
    fn mode_hint(&self, turn_running: bool, agents: bool) -> String {
        let head = match (self.mode(), agents) {
            (Some(Mode::Insert), false) => "vi INSERT — Esc: NORMAL · :help · /settings edit-mode",
            (Some(Mode::Normal), false) => "vi NORMAL — i: insert · :cmd · /settings edit-mode",
            (Some(Mode::Insert), true) => "vi INSERT — ↓ agents · Esc: NORMAL · :help",
            (Some(Mode::Normal), true) => "vi NORMAL — ↓ agents · i: insert · :cmd",
            (Some(Mode::Visual), _) => "vi VISUAL — y copy · d cut · Esc cancel",
            (None, false) if self.edit() == Edit::Nano => {
                "nano — Enter sends · ^G help · /settings edit-mode"
            }
            (None, true) if self.edit() == Edit::Nano => "nano — ↓ agents · Enter sends · ^G help",
            (None, false) => "emacs — Enter sends · Ctrl-h help · /settings edit-mode",
            (None, true) => "emacs — ↓ agents · Enter sends · Ctrl-h help",
        };
        let keys = if turn_running {
            "^C interrupt"
        } else {
            "^C clear · ^D exit"
        };
        format!("{head} · {keys}")
    }
}
