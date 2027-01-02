//! The **lean** input surface (issue #527): a dead-simple, word-wrapped text box.
//!
//! LeanTUI is the flight / wyvern / cloud morphology — the prompt doubles as a
//! timestamped server-log line (`[2026-06-19 20:44:12] ❯ …`). This surface is
//! deliberately minimal by owner directive: typed text, basic cursor editing,
//! copy-and-paste, and ↑/↓ history. **No vi / emacs / nano editing modes** — that
//! richness lives in the rich [`RichSurface`](crate::rich_input::RichSurface). It
//! satisfies the [`InputSurface`](crate::InputSurface) contract so `run_chat`
//! drives it exactly like the other surfaces.
//!
//! On a non-TTY (piped / headless / wyvern) it bypasses raw mode and reads plain
//! lines from stdin, echoing the prompt so a captured log still reads
//! `[ts] ❯ <input>`.
//!
//! ## Scope / limitations (deliberate)
//! - One *logical* line (visually wrapped). Pasted newlines/tabs collapse to
//!   spaces — no multi-line editing here.
//! - Wrapping uses grapheme widths. The editor still moves by Unicode scalar.
//! - Cursor math uses relative moves; input wrapping past the bottom of a full
//!   screen is an accepted edge case for this minimal surface.

mod layout;

use layout::Layout;
use std::io::{self, BufRead, IsTerminal, Write};
use std::path::PathBuf;

use crossterm::event::{
    DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers,
};
use crossterm::terminal::{Clear, ClearType};
use crossterm::{cursor, queue};
use newt_core::tty::raw_mode::RawModeGuard;

use crate::{InputSurface, ReadOutcome};

/// What a key resolved to. `None` from [`apply_key`] means "buffer changed,
/// redraw"; a `Some` ends the read.
#[derive(Debug, PartialEq, Eq)]
enum Signal {
    Submit(String),
    Interrupt,
    Eof,
}

/// The pure editing state for one `read_line` — buffer, cursor (byte index into
/// `buf`), and history-navigation cursor. Kept free of terminal I/O so the whole
/// edit/keymap is unit-testable with synthetic [`KeyEvent`]s.
#[derive(Default)]
struct ReadState {
    buf: String,
    cursor: usize,
    /// `None` = editing the live buffer; `Some(i)` = viewing `history[i]`.
    hist_idx: Option<usize>,
    /// The live buffer, stashed while browsing history so ↓ past the newest
    /// entry restores what the user was typing.
    stash: String,
}

impl ReadState {
    fn insert_str(&mut self, s: &str) {
        self.buf.insert_str(self.cursor, s);
        self.cursor += s.len();
    }

    fn insert_char(&mut self, c: char) {
        self.buf.insert(self.cursor, c);
        self.cursor += c.len_utf8();
    }

    /// Byte length of the char immediately before the cursor, if any.
    fn prev_char_len(&self) -> Option<usize> {
        self.buf[..self.cursor]
            .chars()
            .next_back()
            .map(char::len_utf8)
    }

    /// Byte length of the char at the cursor, if any.
    fn next_char_len(&self) -> Option<usize> {
        self.buf[self.cursor..].chars().next().map(char::len_utf8)
    }

    fn backspace(&mut self) {
        if let Some(n) = self.prev_char_len() {
            self.cursor -= n;
            self.buf.remove(self.cursor);
        }
    }

    fn delete(&mut self) {
        if self.next_char_len().is_some() {
            self.buf.remove(self.cursor);
        }
    }

    fn left(&mut self) {
        if let Some(n) = self.prev_char_len() {
            self.cursor -= n;
        }
    }

    fn right(&mut self) {
        if let Some(n) = self.next_char_len() {
            self.cursor += n;
        }
    }

    fn home(&mut self) {
        self.cursor = 0;
    }

    fn end(&mut self) {
        self.cursor = self.buf.len();
    }

    fn set_line(&mut self, line: &str) {
        self.buf = line.to_string();
        self.cursor = self.buf.len();
    }

    fn history_up(&mut self, history: &[String]) {
        if history.is_empty() {
            return;
        }
        let next = match self.hist_idx {
            None => {
                self.stash = self.buf.clone();
                history.len() - 1
            }
            Some(0) => 0,
            Some(i) => i - 1,
        };
        self.hist_idx = Some(next);
        let line = history[next].clone();
        self.set_line(&line);
    }

    fn history_down(&mut self, history: &[String]) {
        match self.hist_idx {
            None => {}
            Some(i) if i + 1 < history.len() => {
                self.hist_idx = Some(i + 1);
                let line = history[i + 1].clone();
                self.set_line(&line);
            }
            Some(_) => {
                // Past the newest entry → back to the stashed live buffer.
                self.hist_idx = None;
                let stash = std::mem::take(&mut self.stash);
                self.set_line(&stash);
            }
        }
    }
}

/// Collapse a pasted blob into single-line text: control chars (newlines, tabs,
/// …) become spaces so the buffer stays one logical line.
fn sanitize_paste(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// Apply one key press to the edit state. Returns `Some(Signal)` to end the read,
/// or `None` to keep going (buffer/cursor may have changed → redraw). Pure: no
/// terminal I/O, so the keymap is fully unit-testable.
fn apply_key(state: &mut ReadState, key: KeyEvent, history: &[String]) -> Option<Signal> {
    // Ignore key-release events (some terminals emit them under the kitty
    // protocol); act on press/repeat only.
    if key.kind == KeyEventKind::Release {
        return None;
    }
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    match key.code {
        KeyCode::Enter => return Some(Signal::Submit(state.buf.clone())),
        KeyCode::Char('c') if ctrl => return Some(Signal::Interrupt),
        KeyCode::Char('d') if ctrl => {
            if state.buf.is_empty() {
                return Some(Signal::Eof);
            }
            state.delete();
        }
        // Plain typed text (Shift is fine; Ctrl/Alt chords are not text).
        KeyCode::Char(c) if !ctrl && !key.modifiers.contains(KeyModifiers::ALT) => {
            state.insert_char(c);
        }
        KeyCode::Backspace => state.backspace(),
        KeyCode::Delete => state.delete(),
        KeyCode::Left => state.left(),
        KeyCode::Right => state.right(),
        KeyCode::Home => state.home(),
        KeyCode::End => state.end(),
        KeyCode::Up => state.history_up(history),
        KeyCode::Down => state.history_down(history),
        _ => {}
    }
    None
}

/// RAII: restore the terminal (cooked mode, bracketed paste off) on every exit
/// path — normal return, `?`, or panic.
/// **Composed onto [`RawModeGuard`] (#1905), not replaced by it.** This owns
/// bracketed paste as well as raw mode, so the raw half becomes a FIELD and
/// the paste half stays in the body. Rust drops a struct's fields AFTER
/// running its `Drop::drop`, so paste is released first — the order this type
/// always had, now given by the language rather than by statement order.
struct RawGuard {
    _raw: RawModeGuard,
}
impl Drop for RawGuard {
    fn drop(&mut self) {
        let _ = queue!(io::stdout(), DisableBracketedPaste);
        let _ = io::stdout().flush();
    }
}

/// The lean input surface: a minimal crossterm text box + ↑/↓ file-backed history.
pub(crate) struct LeanSurface {
    history: Vec<String>,
    history_path: Option<PathBuf>,
    /// Entries submitted since the last [`save_history`](InputSurface::save_history),
    /// appended on save (rustyline-compatible: one line per entry, oldest first).
    pending: Vec<String>,
    last_draw: Layout,
}

impl LeanSurface {
    pub(crate) fn new(history_path: Option<PathBuf>) -> anyhow::Result<Self> {
        let history = history_path
            .as_ref()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .map(|s| s.lines().map(str::to_string).collect())
            .unwrap_or_default();
        Ok(Self {
            history,
            history_path,
            pending: Vec::new(),
            last_draw: Layout::default(),
        })
    }

    /// Piped / headless path: echo the prompt + the consumed line so a captured
    /// log reads `[ts] ❯ <input>`; no raw mode.
    fn read_piped(&mut self, prompt: &str) -> io::Result<ReadOutcome> {
        let mut out = io::stdout();
        write!(out, "{prompt}")?;
        out.flush()?;
        let mut line = String::new();
        if io::stdin().lock().read_line(&mut line)? == 0 {
            writeln!(out)?;
            return Ok(ReadOutcome::Eof);
        }
        let line = line.trim_end_matches(['\n', '\r']).to_string();
        // stdin was a pipe (not echoed by a tty); surface it into the log.
        writeln!(out, "{line}")?;
        Ok(ReadOutcome::Line(line))
    }

    /// Draw the prompt and draft. Only the final prompt line needs repainting.
    fn render<'a>(&mut self, prompt: &'a str, state: &ReadState) -> io::Result<&'a str> {
        let cols = crossterm::terminal::size()
            .map(|(c, _)| c)
            .unwrap_or(80)
            .max(1) as usize;
        let mut out = io::stdout();
        queue!(out, cursor::MoveToColumn(0))?;
        // A paste can arrive before the resize event.
        let rewind = self.last_draw.rewind(cols);
        if rewind > 0 {
            queue!(out, cursor::MoveUp(rewind))?;
        }
        queue!(out, Clear(ClearType::FromCursorDown))?;
        // Commit title lines to scrollback once. In raw mode LF alone
        // leaves the next line at the previous column.
        let prompt = if let Some((title, line)) = prompt.rsplit_once('\n') {
            for row in title.split('\n') {
                write!(out, "{}\r\n", row.trim_end_matches('\r'))?;
            }
            line
        } else {
            prompt
        };
        let draw = Layout::measure(prompt, &state.buf, state.cursor, cols);
        draw.write_to(&mut out, prompt, &state.buf)?;
        // An exact fill leaves the terminal in pending wrap. Moving down
        // can clamp at the bottom, so the next rewind would erase history.
        if draw.cursor_row < draw.rows {
            let up = draw.rows - 1 - draw.cursor_row;
            if up > 0 {
                queue!(out, cursor::MoveUp(u16::try_from(up).unwrap_or(u16::MAX)))?;
            }
            queue!(out, cursor::MoveToColumn(draw.cursor_col as u16))?;
        }
        out.flush()?;
        self.last_draw = draw;
        Ok(prompt)
    }

    /// Interactive TTY path: raw-mode editing until Enter / Ctrl-C / Ctrl-D.
    fn read_tty(&mut self, prompt: &str) -> io::Result<ReadOutcome> {
        let _guard = RawGuard {
            _raw: RawModeGuard::enter()?,
        };
        queue!(io::stdout(), EnableBracketedPaste)?;
        io::stdout().flush()?;

        let mut state = ReadState::default();
        // Persistent-prompt phase 1: anything typed while the last turn ran was
        // captured as type-ahead — pre-fill it so nothing the user typed is
        // lost (sanitized exactly like a paste; it is turn-time typed input).
        let typed_ahead = crate::type_ahead::take();
        if !typed_ahead.is_empty() {
            state.insert_str(&sanitize_paste(&typed_ahead));
        }
        self.last_draw = Layout::default();
        let prompt = self.render(prompt, &state)?;

        let signal = loop {
            match newt_core::tty::input::read()? {
                Event::Key(k) => {
                    if let Some(sig) = apply_key(&mut state, k, &self.history) {
                        break sig;
                    }
                    self.render(prompt, &state)?;
                }
                Event::Paste(text) => {
                    state.insert_str(&sanitize_paste(&text));
                    self.render(prompt, &state)?;
                }
                Event::Resize(..) => {
                    self.render(prompt, &state)?;
                }
                _ => {}
            }
        };

        // Leave the committed prompt+input in scrollback (it IS the log line):
        // park the cursor below the block, then drop to cooked mode.
        let cols = crossterm::terminal::size()
            .map(|(c, _)| c)
            .unwrap_or(80)
            .max(1) as usize;
        let draw = Layout::measure(prompt, &state.buf, state.cursor, cols);
        let down = draw.rows.saturating_sub(1).saturating_sub(draw.cursor_row);
        let mut out = io::stdout();
        if down > 0 {
            queue!(
                out,
                cursor::MoveDown(u16::try_from(down).unwrap_or(u16::MAX))
            )?;
        }
        write!(out, "\r\n")?;
        out.flush()?;

        Ok(match signal {
            Signal::Submit(s) => ReadOutcome::Line(s),
            Signal::Interrupt => ReadOutcome::Interrupted,
            Signal::Eof => ReadOutcome::Eof,
        })
    }
}

impl InputSurface for LeanSurface {
    /// **The terminal adapter** (C1, #1862). This surface owns the terminal,
    /// so it — and not the session — acquires the sealed `PromptWindow`.
    fn present_interaction(
        &mut self,
        interaction: &newt_core::interaction_surface::SurfaceInteraction,
    ) -> newt_policy::HumanQuestionOutcome {
        let window = newt_core::tty::Terminal::suspend_for_prompt(
            newt_core::tty::TerminalTaker::LeanSurfaceModal,
        );
        crate::permissions::present_on_terminal(&window, interaction)
    }

    fn read_line(&mut self, prompt: &str) -> anyhow::Result<ReadOutcome> {
        if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
            return Ok(self.read_piped(prompt)?);
        }
        // EMFILE pre-check: a full fd table means enable_raw_mode / opening the
        // tty would fail; surface a clean message (parity with the rich/rustyline
        // surfaces) rather than a raw error.
        if !crate::terminal_fd_available() {
            return Ok(ReadOutcome::Fatal(newt_core::build_info::name_the_agent(
                "\n{agent}: EMFILE — file descriptor table is full.\n      \
                 Too many subprocesses (e.g. cargo test workers) inherited fds.\n      \
                 Restart {agent}. The O_CLOEXEC fix prevents recurrence on rebuilt binaries.",
            )));
        }
        Ok(self.read_tty(prompt)?)
    }

    fn add_history(&mut self, entry: &str) {
        if entry.is_empty() {
            return;
        }
        if self.history.last().map(String::as_str) == Some(entry) {
            return; // collapse consecutive duplicates
        }
        self.history.push(entry.to_string());
        self.pending.push(entry.to_string());
    }

    fn save_history(&mut self) {
        let Some(path) = self.history_path.clone() else {
            return;
        };
        if self.pending.is_empty() {
            return;
        }
        // Append the pending entries, one per line (rustyline-compatible format).
        use std::io::Write as _;
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
        {
            for e in self.pending.drain(..) {
                let _ = writeln!(f, "{e}");
            }
        }
    }

    fn reload(&mut self) -> anyhow::Result<()> {
        // Lean has no edit-mode/config state to rebuild; nothing to do.
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }
    fn ctrl(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }
    fn typ(state: &mut ReadState, s: &str) {
        for c in s.chars() {
            assert_eq!(apply_key(state, key(KeyCode::Char(c)), &[]), None);
        }
    }

    #[test]
    fn types_and_submits_on_enter() {
        let mut s = ReadState::default();
        typ(&mut s, "hello");
        assert_eq!(s.buf, "hello");
        assert_eq!(s.cursor, 5);
        assert_eq!(
            apply_key(&mut s, key(KeyCode::Enter), &[]),
            Some(Signal::Submit("hello".to_string()))
        );
    }

    #[test]
    fn backspace_and_mid_line_insert() {
        let mut s = ReadState::default();
        typ(&mut s, "helo");
        apply_key(&mut s, key(KeyCode::Left), &[]); // cursor before 'o'
        apply_key(&mut s, key(KeyCode::Char('l')), &[]); // "hello"
        assert_eq!(s.buf, "hello");
        s.end();
        apply_key(&mut s, key(KeyCode::Backspace), &[]);
        assert_eq!(s.buf, "hell");
    }

    #[test]
    fn cursor_motion_home_end_delete() {
        let mut s = ReadState::default();
        typ(&mut s, "abc");
        apply_key(&mut s, key(KeyCode::Home), &[]);
        assert_eq!(s.cursor, 0);
        apply_key(&mut s, key(KeyCode::Delete), &[]); // remove 'a'
        assert_eq!(s.buf, "bc");
        apply_key(&mut s, key(KeyCode::End), &[]);
        assert_eq!(s.cursor, s.buf.len());
    }

    #[test]
    fn unicode_cursor_is_char_aware() {
        let mut s = ReadState::default();
        typ(&mut s, "café"); // 'é' is 2 bytes
        apply_key(&mut s, key(KeyCode::Left), &[]); // before 'é'
        apply_key(&mut s, key(KeyCode::Backspace), &[]); // remove 'f'
        assert_eq!(s.buf, "caé");
    }

    #[test]
    fn ctrl_c_interrupts_ctrl_d_eofs_when_empty() {
        let mut s = ReadState::default();
        assert_eq!(apply_key(&mut s, ctrl('c'), &[]), Some(Signal::Interrupt));
        assert_eq!(apply_key(&mut s, ctrl('d'), &[]), Some(Signal::Eof));
        // Ctrl-D on a non-empty buffer deletes forward instead of EOF.
        typ(&mut s, "ab");
        s.home();
        assert_eq!(apply_key(&mut s, ctrl('d'), &[]), None);
        assert_eq!(s.buf, "b");
    }

    #[test]
    fn ctrl_chords_are_not_typed_text() {
        let mut s = ReadState::default();
        // Ctrl-A is not a vi/emacs binding here and must NOT insert 'a'.
        assert_eq!(apply_key(&mut s, ctrl('a'), &[]), None);
        assert_eq!(s.buf, "");
    }

    #[test]
    fn history_up_down_recall_and_restore_live() {
        let hist = vec!["first".to_string(), "second".to_string()];
        let mut s = ReadState::default();
        typ(&mut s, "draft");
        apply_key(&mut s, key(KeyCode::Up), &hist); // newest
        assert_eq!(s.buf, "second");
        apply_key(&mut s, key(KeyCode::Up), &hist);
        assert_eq!(s.buf, "first");
        apply_key(&mut s, key(KeyCode::Up), &hist); // clamp at oldest
        assert_eq!(s.buf, "first");
        apply_key(&mut s, key(KeyCode::Down), &hist);
        assert_eq!(s.buf, "second");
        apply_key(&mut s, key(KeyCode::Down), &hist); // past newest → live draft
        assert_eq!(s.buf, "draft");
    }

    #[test]
    fn paste_collapses_newlines_to_single_line() {
        assert_eq!(sanitize_paste("a\nb\tc\rd"), "a b c d");
        let mut s = ReadState::default();
        s.insert_str(&sanitize_paste("two\nlines"));
        assert_eq!(s.buf, "two lines");
    }

    #[test]
    fn add_history_skips_empty_and_consecutive_dupes() {
        let mut surf = LeanSurface::new(None).unwrap();
        surf.add_history("");
        surf.add_history("a");
        surf.add_history("a");
        surf.add_history("b");
        assert_eq!(surf.history, vec!["a".to_string(), "b".to_string()]);
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 18:51 EST | Date: 2026-12-27
