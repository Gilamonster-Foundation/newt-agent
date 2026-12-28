//! **RichTUI dialog for a pending clarification** (#2524 item 7).
//!
//! One decision at a time: the question, the answers on offer, and a row to
//! type one. The list works as radio buttons (move, Enter) or as check boxes
//! (Space ticks several, Enter sends them); its last row leaves the question
//! open and goes back to chat, as Esc and `/discuss` do. Whatever the
//! operator does comes out as the one line the intake already reads
//! (`1: <answer>`, or `/discuss`), so every surface answers the same way.
//!
//! The pending decision lives in a NewtUI accordion item. Its draggable
//! window keeps the text editor and key legend below the scrolling list.
//! The host owns selection, ticking and submission on every presentation.

use std::io;
use std::time::Duration;

use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers, MouseEventKind};
use newt_core::tty::raw_mode::RawModeGuard;
use newt_core::tty::OnCollision;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::Paragraph;

use crate::chat::ReadOutcome;
use crate::inline_viewport::InlineTerm;
use crate::modal::window::{Layout, Pointer, Window};
use crate::modal::{Detail, Regions};
use crate::rich_input::{current_edit, Answer, Edit, TextField};

/// The keys, most needed first: the legend is one row and is cut on the right.
const LEGEND: &str = "Enter confirm · Esc back to chat · ↑↓ move · Space tick · or type an answer";

/// The last row of every list: the way out that answers nothing.
const TALK: &str = "talk it through in chat (leaves this open)";

/// Include the disclosure, border, typed answer, legend and room to move.
pub(crate) fn requested_rows(batch: &str, options: &[String], cols: u16) -> u16 {
    let body_rows =
        Dialog::with_edit(options, Edit::default()).height(batch, cols.saturating_sub(2));
    u16::try_from(body_rows + 7).unwrap_or(u16::MAX)
}

/// One read in progress: where the operator is in the list, what is ticked,
/// and what has been typed.
struct Dialog {
    options: Vec<String>,
    /// A row of the list: an option, or one past them, [`TALK`].
    cursor: usize,
    ticked: Vec<bool>,
    answer: TextField,
    /// Start at the question. Arrow navigation follows the selected row.
    top: Option<usize>,
    pressed: Option<(usize, bool)>,
}

/// What one key/paste event did to the read in progress.
enum Step {
    /// Nothing yet — keep reading.
    Continue,
    Done(ReadOutcome),
}

impl Dialog {
    fn new(options: &[String]) -> Self {
        Self::with_edit(options, current_edit())
    }

    fn with_edit(options: &[String], edit: Edit) -> Self {
        Self {
            options: options.to_vec(),
            cursor: 0,
            ticked: vec![false; options.len()],
            answer: TextField::new(edit),
            top: Some(0),
            pressed: None,
        }
    }

    /// The text above the answer row: the question, then the list. Radio
    /// marks until something is ticked, check boxes after.
    fn body(&self, batch: &str) -> Vec<String> {
        let any = self.ticked.contains(&true);
        let rows = self.options.iter().map(String::as_str).chain([TALK]);
        let list = rows.enumerate().map(|(row, label)| {
            let at = if row == self.cursor { '›' } else { ' ' };
            let mark = match self.ticked.get(row) {
                Some(true) => "[x]",
                Some(false) if any => "[ ]",
                _ if row == self.cursor => "(•)",
                _ => "( )",
            };
            // An option answers to its number; the way out has none.
            let key = match row < self.options.len() {
                true => (row + 1).to_string(),
                false => " ".to_string(),
            };
            format!("{at} {key} {mark} {label}")
        });
        batch
            .lines()
            .map(str::to_string)
            .chain([String::new()])
            .chain(list)
            .collect()
    }

    fn height(&self, batch: &str, width: u16) -> usize {
        self.body(batch)
            .iter()
            .map(|s| newt_core::tty::wrap_line(s, width.into()).len())
            .sum()
    }

    /// The line this read answers with. Typed text wins: an option's number
    /// picks it, a `/command` goes as typed, anything else is the answer.
    /// Then what is ticked; then the row the cursor is on.
    fn line(&self) -> String {
        let typed = self.answer.text().trim();
        let numbered = typed
            .parse::<usize>()
            .ok()
            .and_then(|n| self.options.get(n.checked_sub(1)?));
        let ticked: Vec<&str> = self
            .options
            .iter()
            .zip(&self.ticked)
            .filter_map(|(option, ticked)| ticked.then_some(option.as_str()))
            .collect();
        // `1: …` typed out in full is already the line.
        let after_digits = typed.trim_start_matches(|c: char| c.is_ascii_digit());
        let spelled_out = after_digits.len() < typed.len()
            && [":", ")", ". "]
                .iter()
                .any(|sep| after_digits.starts_with(sep));
        let value = match (numbered, typed) {
            (Some(option), _) => option.clone(),
            (None, line) if line.starts_with('/') || spelled_out => return line.to_string(),
            (None, "") if !ticked.is_empty() => ticked.join("; "),
            (None, "") => match self.options.get(self.cursor) {
                Some(option) => option.clone(),
                None => return "/discuss".to_string(),
            },
            (None, answer) => answer.to_string(),
        };
        // The dialog shows the first pending decision: ordinal 1.
        format!("1: {value}")
    }

    fn window_event(&mut self, page: &Page, event: Event, window: &mut Window<'_>) -> Step {
        use crossterm::event::{
            MouseButton::Left,
            MouseEventKind::{Down, Up},
        };
        if let Event::Mouse(mouse) = event {
            let held = self.pressed.take();
            match window.pointer(mouse) {
                Pointer::Close => return Step::Done(ReadOutcome::Line(String::new())),
                Pointer::Scroll { top, .. } => self.top = Some(top),
                Pointer::Body => {
                    let hit = page.target(mouse.column, mouse.row);
                    match mouse.kind {
                        Down(Left) => {
                            self.pressed = hit;
                            self.answer.mouse(mouse);
                        }
                        Up(Left) if held == hit => {
                            if let Some((index, mark)) = hit {
                                self.cursor = index;
                                if let Some(tick) = self.ticked.get_mut(index).filter(|_| mark) {
                                    *tick = !*tick;
                                }
                            }
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
            return Step::Continue;
        }
        self.pressed = None;
        window.cancel_press();
        if let Event::Key(key) = event {
            if window.disclosure(key) {
                return Step::Continue;
            }
            if window.folded() && key.code == KeyCode::Esc && key.kind == KeyEventKind::Press {
                return Step::Done(ReadOutcome::Line(String::new()));
            }
            if key.modifiers.contains(KeyModifiers::CONTROL)
                && matches!(key.code, KeyCode::Char('c' | 'd'))
            {
                return self.event(event);
            }
        }
        if window.folded()
            || page.body.is_empty() && matches!(event,Event::Key(k) if k.code == KeyCode::Enter)
        {
            return Step::Continue;
        }
        if let Some(top) = page.scroll(&event) {
            self.top = Some(top);
            return Step::Continue;
        }
        self.event(event)
    }

    fn event(&mut self, event: Event) -> Step {
        match event {
            Event::Mouse(mouse) => {
                self.answer.mouse(mouse);
                Step::Continue
            }
            Event::Paste(text) => {
                self.answer.paste(&text);
                Step::Continue
            }
            Event::Key(key) if key.kind == KeyEventKind::Press => {
                let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
                let rows = self.options.len() + 1;
                match key.code {
                    KeyCode::Char('c' | 'd') if ctrl => {
                        let outcome = if key.code == KeyCode::Char('c') {
                            ReadOutcome::Interrupted
                        } else {
                            ReadOutcome::Eof
                        };
                        Step::Done(outcome)
                    }
                    KeyCode::Up => {
                        self.cursor = (self.cursor + rows - 1) % rows;
                        self.top = None;
                        Step::Continue
                    }
                    KeyCode::Down => {
                        self.cursor = (self.cursor + 1) % rows;
                        self.top = None;
                        Step::Continue
                    }
                    // Space ticks the option under the cursor; once an answer
                    // is being typed it is a space in that answer.
                    KeyCode::Char(' ')
                        if self.answer.text().is_empty() && !self.answer.editing() =>
                    {
                        if let Some(ticked) = self.ticked.get_mut(self.cursor) {
                            *ticked = !*ticked;
                            self.top = None;
                        }
                        Step::Continue
                    }
                    // #2540 round 2 item 1: Ctrl-U clears the whole line, the
                    // same accelerator the mounted editor and the permission
                    // modal's own free-text mode both honor.
                    KeyCode::Char('u') if ctrl => {
                        self.answer.clear();
                        Step::Continue
                    }
                    _ => match self.answer.key(key) {
                        Answer::Editing => Step::Continue,
                        Answer::Accept => Step::Done(ReadOutcome::Line(self.line())),
                        Answer::Cancel => Step::Done(ReadOutcome::Line(String::new())),
                    },
                }
            }
            _ => Step::Continue,
        }
    }
}

/// The visible page of the question. Wrapping uses the same unit and width
/// as requested_rows so the selection never drifts from the painted text.
#[derive(Default)]
struct Page {
    top: usize,
    last: usize,
    body: Rect,
    starts: Vec<usize>,
}

impl Page {
    fn wrap(input: &Dialog, batch: &str, body: Rect) -> (Self, Vec<Line<'static>>) {
        let first = batch.lines().count() + 1;
        let selected = first + input.cursor;
        let mut starts = Vec::new();
        let height = usize::from(body.height);
        let mut lines = Vec::new();
        let mut reveal = 0;
        for (index, line) in input.body(batch).into_iter().enumerate() {
            if index >= first {
                starts.push(lines.len());
            }
            let wrapped = newt_core::tty::wrap_line(&line, usize::from(body.width));
            if index == selected {
                // A long option may be taller than the viewport. Keep its
                // marker visible and let the operator page through the rest.
                reveal = (lines.len() + wrapped.len())
                    .saturating_sub(height)
                    .min(lines.len());
            }
            lines.extend(wrapped.into_iter().map(|line| {
                if index == selected {
                    Line::styled(line, Style::new().add_modifier(Modifier::BOLD))
                } else {
                    Line::from(line)
                }
            }));
        }
        let last = lines.len().saturating_sub(height);
        let top = input.top.unwrap_or(reveal).min(last);
        let visible = lines.into_iter().skip(top).take(height).collect();
        (
            Self {
                top,
                last,
                body,
                starts,
            },
            visible,
        )
    }

    /// The label and any continuation select the row. Only the three
    /// visible cells of its marker can toggle a check box.
    fn target(&self, x: u16, y: u16) -> Option<(usize, bool)> {
        if !self.body.contains((x, y).into()) {
            return None;
        }
        let line = self.top + usize::from(y - self.body.y);
        let index = self
            .starts
            .partition_point(|&row| row <= line)
            .checked_sub(1)?;
        let column = usize::from(x - self.body.x);
        let first = 3 + (index + 1).to_string().len();
        let mark = line == self.starts[index] && (first..first + 3).contains(&column);
        Some((index, mark))
    }

    fn scroll(&self, event: &Event) -> Option<usize> {
        if self.last == 0 || self.body.is_empty() {
            return None;
        }
        let page = usize::from(self.body.height);
        Some(match event {
            Event::Key(key) if key.kind == KeyEventKind::Press && key.modifiers.is_empty() => {
                match key.code {
                    KeyCode::PageUp => self.top.saturating_sub(page),
                    KeyCode::PageDown => self.top.saturating_add(page).min(self.last),
                    _ => return None,
                }
            }
            Event::Mouse(mouse) if self.body.contains((mouse.column, mouse.row).into()) => {
                match mouse.kind {
                    MouseEventKind::ScrollUp => self.top.saturating_sub(1),
                    MouseEventKind::ScrollDown => self.top.saturating_add(1).min(self.last),
                    _ => return None,
                }
            }
            _ => return None,
        })
    }
}

fn draw_window(
    frame: &mut ratatui::Frame,
    window: &mut Window<'_>,
    batch: &str,
    input: &Dialog,
) -> Page {
    window.project(frame.area(), None, |width| input.height(batch, width));
    let mut page = Page::default();
    if !window.area().is_empty() {
        page = draw(frame, window.area(), batch, input);
        window.scroll_to(page.top);
    }
    window.paint(frame, None);
    page
}

/// Draw the question and return the page that owns the next scroll event.
fn draw(frame: &mut ratatui::Frame, area: Rect, batch: &str, input: &Dialog) -> Page {
    let regions = Regions::new(area, Detail::Answer);
    let (page, visible) = Page::wrap(input, batch, regions.body);
    let legend = if input.answer.editing() {
        format!("Enter confirm · Esc normal · {}", input.answer.label())
    } else {
        format!("{LEGEND} · {}", input.answer.label())
    };
    let subtitle = (page.last > 0 && !page.body.is_empty()).then(|| {
        let height = usize::from(page.body.height);
        format!(
            "· lines {}–{} of {} · PgUp/PgDn",
            page.top + 1,
            page.top + height,
            page.last + height
        )
    });
    regions.draw(
        frame,
        &crate::modal::Chrome {
            title: "decision required",
            subtitle,
            hint: Some(&legend),
        },
    );
    frame.render_widget(Paragraph::new(visible), regions.body);
    input.answer.draw(frame, regions.detail, "> ");
    page
}

/// Run the modal's event loop on an already-positioned terminal (the
/// cockpit's real-terminal handoff, mirroring `interaction_view::present_in`).
///
/// `#[cfg(unix)]` to match its only caller, [`present_in`], exactly as that
/// function is gated and for the same reason: the live cockpit is unix-only,
/// so on Windows this has nobody to serve and `-D warnings` correctly calls
/// it dead (measured on the Windows CI leg). The classic [`present`] opens
/// its own frame per pass and drives [`read_until_resize`] directly.
#[cfg(unix)]
fn run(
    mut terminal: InlineTerm,
    batch: &str,
    options: &[String],
    mut resize: impl FnMut(u16) -> io::Result<InlineTerm>,
) -> io::Result<ReadOutcome> {
    let mut input = Dialog::new(options);
    let mut layout = Layout::question(true);
    let mut window = layout.open();
    loop {
        let outcome = read_until_resize(&mut terminal, batch, &mut input, &mut window, true)?;
        if let Some(outcome) = outcome {
            return Ok(outcome);
        }
        // The presenter lends what the dialog needs now, as it does for
        // `interaction_view`'s reader: another width wraps the batch
        // differently, and a folded dialog keeps its header row.
        let (cols, _) = crossterm::terminal::size()?;
        terminal = resize(if window.folded() {
            1
        } else {
            requested_rows(batch, options, cols)
        })?;
    }
}

/// Draw and read until the operator is done, or `None` when the terminal was
/// resized, so the caller can re-open the frame at the new size. A fold ends
/// the pass too for a caller that can `refit` the frame without asking the
/// terminal where it is.
fn read_until_resize(
    terminal: &mut InlineTerm,
    batch: &str,
    input: &mut Dialog,
    window: &mut Window<'_>,
    refit: bool,
) -> io::Result<Option<ReadOutcome>> {
    loop {
        let mut page = Page::default();
        terminal.draw(|f| page = draw_window(f, window, batch, input))?;
        let Some(event) = newt_core::tty::input::next(Duration::from_millis(250))? else {
            continue;
        };
        match event {
            Event::Resize(..) => {
                input.pressed = None;
                window.cancel_press();
                return Ok(None);
            }
            event => {
                let folded = window.folded();
                if let Step::Done(outcome) = input.window_event(&page, event, window) {
                    return Ok(Some(outcome));
                }
                if refit && window.folded() != folded {
                    return Ok(None);
                }
            }
        }
    }
}

#[cfg(unix)]
/// Present the modal on the terminal `terminal` already occupies (the
/// cockpit's saved real terminal — the presenter owns row reservation and
/// cleanup; this loop owns input until dismissal). The `_inline`
/// sibling this is, is [`present`] below.
///
/// #2540 round 2 item 1/5 (BLOCKING, measured live): this used to trust the
/// cockpit's ambient terminal state and read with no guard of its own — the
/// ONE difference from `interaction_view::present_in`, whose `ModalReader`
/// holds its OWN `RawModeGuard` for the read loop's lifetime
/// (`interaction_view::terminal::ModalReader::new`). Without it, keys arrived
/// as raw, undecoded bytes: a paste showed as literal `^[[200~…^[[201~`,
/// Enter as a literal `^M`, Esc/Ctrl-C/Ctrl-U did nothing — the modal could
/// neither be answered nor left. Entering the SAME guard here, the same way
/// the working modal does, is the fix: `RawModeGuard` composes under nesting
/// (its own doc), so this is harmless if the cockpit's ambient guard was
/// already up, and load-bearing if it was not. RAII restores on every exit
/// path (return, `?`, panic) — item 5.
pub(crate) fn present_in(
    terminal: InlineTerm,
    batch: &str,
    options: &[String],
    resize: impl FnMut(u16) -> io::Result<InlineTerm>,
) -> io::Result<ReadOutcome> {
    let _raw = RawModeGuard::enter()?;
    run(terminal, batch, options, resize)
}

/// Present the modal on a freshly leased region of the classic (non-cockpit)
/// terminal, mirroring `interaction_view::present`.
pub(crate) fn present(batch: &str, options: &[String]) -> io::Result<ReadOutcome> {
    let _raw = RawModeGuard::enter()?;
    #[cfg(unix)]
    let _mouse =
        crate::mouse::MouseCaptureGuard::enable_drag(crate::mouse::MouseSink::Stdout, true);
    let mut layout = Layout::question(true);
    let mut window = layout.open();
    let mut input = Dialog::new(options);
    // Each pass opens the frame afresh; a resize ends a pass, and the answer
    // typed so far carries over to the next.
    loop {
        let (cols, rows) = crossterm::terminal::size().unwrap_or((80, 24));
        let height = requested_rows(batch, options, cols).min(rows).max(1);
        let lease = crate::inline_viewport::lease_below_transcript(height, OnCollision::Shift)?;
        // Rows the arbiter placed come blank and are erased when the lease
        // drops, with the cursor returned to the transcript
        // (`Terminal::lease_below_cursor`). The bottom-anchored fallback is
        // ratatui's `Inline` viewport, which has to be cleared on open (a
        // fresh back buffer repaints only what the frame touches) and erased
        // on close, as `interaction_view::ModalReader` does for the same
        // reason.
        let erase_here = lease.cursor_return().is_none();
        let mut terminal = crate::inline_viewport::inline_terminal(lease)?;
        if erase_here {
            terminal.clear()?;
        }
        let outcome = read_until_resize(&mut terminal, batch, &mut input, &mut window, false);
        if erase_here {
            let _ = terminal.clear();
        }
        if let Some(outcome) = outcome? {
            return Ok(outcome);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    fn options() -> Vec<String> {
        vec!["SQLite".to_string(), "Postgres".to_string()]
    }

    fn key(code: KeyCode) -> Event {
        Event::Key(crossterm::event::KeyEvent::new(code, KeyModifiers::NONE))
    }

    #[test]
    fn a_folded_clarification_cannot_be_answered_and_keeps_its_draft() {
        let mut layout = Layout::question(true);
        let mut window = layout.open();
        let mut input = Dialog::with_edit(&options(), Edit::Emacs);
        typed(&mut input, "my draft");
        let mut term = Terminal::new(TestBackend::new(86, 18)).unwrap();
        let mut page = Page::default();
        for code in [
            KeyCode::F(6),
            KeyCode::Down,
            KeyCode::Char('x'),
            KeyCode::Enter,
        ] {
            term.draw(|frame| page = draw_window(frame, &mut window, "Which database?", &input))
                .unwrap();
            assert!(matches!(
                input.window_event(&page, key(code), &mut window),
                Step::Continue
            ));
        }
        assert!(!window.folded());
        assert_eq!(input.cursor, 0);
        assert_eq!(input.line(), "1: my draft");
    }

    #[test]
    fn clicking_a_wrapped_option_selects_it_and_its_mark_toggles_without_submitting() {
        use crossterm::event::{
            MouseButton::Left,
            MouseEvent,
            MouseEventKind::{Down, Up},
        };
        let mut layout = Layout::question(true);
        let mut window = layout.open();
        let mut input = Dialog::new(&[
            "SQLite".into(),
            "A longer database description across lines".into(),
        ]);
        let mut term = Terminal::new(TestBackend::new(28, 18)).unwrap();
        let mut page = Page::default();
        term.draw(|frame| page = draw_window(frame, &mut window, "DB?", &input))
            .unwrap();
        let (x, y) = (page.body.x, page.body.y + 3);
        for (col, row) in [(x + 2, y + 1), (x + 5, y)] {
            for kind in [Down(Left), Up(Left)] {
                let mouse = Event::Mouse(MouseEvent {
                    kind,
                    column: col,
                    row,
                    modifiers: KeyModifiers::NONE,
                });
                assert!(matches!(
                    input.window_event(&page, mouse, &mut window),
                    Step::Continue
                ));
                term.draw(|frame| page = draw_window(frame, &mut window, "DB?", &input))
                    .unwrap();
            }
            assert_eq!(input.cursor, 1);
            assert_eq!(input.ticked, [false, row == y]);
        }
        assert!(
            matches!(input.window_event(&page, key(KeyCode::Enter),&mut window),Step::Done(ReadOutcome::Line(line)) if line.starts_with("1: A longer"))
        );
    }

    fn typed(input: &mut Dialog, text: &str) {
        for ch in text.chars() {
            input.event(key(KeyCode::Char(ch)));
        }
    }

    /// What Enter sends, after `keys`.
    fn sent(keys: &[KeyCode], text: &str) -> String {
        let mut input = Dialog::new(&options());
        for code in keys {
            input.event(key(*code));
        }
        typed(&mut input, text);
        match input.event(key(KeyCode::Enter)) {
            Step::Done(ReadOutcome::Line(line)) => line,
            _ => panic!("Enter ends the read with a line"),
        }
    }

    fn rendered(batch: &str, input: &Dialog, w: u16, h: u16) -> Vec<String> {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| {
            draw(f, f.area(), batch, input);
        })
        .unwrap();
        let buf = term.backend().buffer().clone();
        (0..h)
            .map(|y| {
                (0..w)
                    .map(|x| buf.cell((x, y)).unwrap().symbol().to_string())
                    .collect::<String>()
            })
            .collect()
    }

    /// The dialog is a question with answers to pick from, and a way out.
    /// It was the operator's own sentence and a blank line to type in.
    #[test]
    fn the_question_renders_with_its_options_and_the_way_out() {
        let rows = rendered("Which database?", &Dialog::new(&options()), 90, 10);
        let text = rows.join("\n");
        assert!(text.contains("decision required"), "title: {text}");
        assert!(text.contains("Which database?"), "question: {text}");
        assert!(text.contains("› 1 (•) SQLite"), "cursor row: {text}");
        assert!(text.contains("  2 ( ) Postgres"), "{text}");
        assert!(text.contains("( ) talk it through in chat"), "{text}");
        assert!(text.contains("Esc back to chat"), "legend: {text}");
        assert!(rows[0].starts_with('╭'), "modal chrome edge: {:?}", rows[0]);
    }

    /// A pending clarification used to append a correction even after Left.
    /// The displayed answer and the submitted answer should match.
    #[test]
    fn embedded_editor_corrects_a_typed_clarification_in_place() {
        let mut input = Dialog::new(&options());
        typed(&mut input, "ac");
        input.event(key(KeyCode::Left));
        typed(&mut input, "b");
        assert_eq!(input.line(), "1: abc");
    }

    /// Radio: Enter sends the row under the cursor.
    #[test]
    fn enter_sends_the_option_under_the_cursor() {
        assert_eq!(sent(&[], ""), "1: SQLite");
        assert_eq!(sent(&[KeyCode::Down], ""), "1: Postgres");
        // Up from the top wraps to the way out, which answers nothing.
        assert_eq!(sent(&[KeyCode::Up], ""), "/discuss");
        assert_eq!(sent(&[KeyCode::Down, KeyCode::Down], ""), "/discuss");
    }

    /// Check boxes: Space ticks, and Enter sends every ticked option
    /// wherever the cursor has moved to since.
    #[test]
    fn space_ticks_options_and_enter_sends_them_all() {
        let space = KeyCode::Char(' ');
        assert_eq!(
            sent(&[space, KeyCode::Down, space, KeyCode::Down], ""),
            "1: SQLite; Postgres"
        );
        // Ticked twice is not ticked.
        assert_eq!(sent(&[space, space, KeyCode::Down], ""), "1: Postgres");
        let mut input = Dialog::new(&options());
        input.event(key(KeyCode::Down));
        input.event(key(space));
        let text = rendered("Which database?", &input, 90, 10).join("\n");
        assert!(text.contains("  1 [ ] SQLite"), "{text}");
        assert!(text.contains("› 2 [x] Postgres"), "{text}");
    }

    /// A typed answer is the answer: no ordinal to remember. Seen live: a
    /// decision answered in plain words was refused for lacking `N:`.
    #[test]
    fn a_typed_answer_wins_and_needs_no_ordinal() {
        assert_eq!(
            sent(&[], "by configuration, data driven"),
            "1: by configuration, data driven"
        );
        assert_eq!(sent(&[], "2"), "1: Postgres", "a number picks an option");
        assert_eq!(sent(&[], "7"), "1: 7", "no such option: it is an answer");
        assert_eq!(sent(&[], "/discuss why ask?"), "/discuss why ask?");
        assert_eq!(sent(&[], "/new"), "/new");
        assert_eq!(sent(&[], "1: mine"), "1: mine", "already spelled out");
        assert_eq!(sent(&[], "3.5 seconds"), "1: 3.5 seconds");
    }

    /// With nothing to pick from, the list is the way out alone.
    #[test]
    fn a_decision_with_no_options_still_offers_the_way_out() {
        let mut input = Dialog::new(&[]);
        assert!(matches!(
            input.event(key(KeyCode::Enter)),
            Step::Done(ReadOutcome::Line(line)) if line == "/discuss"
        ));
    }

    #[test]
    fn the_typed_answer_is_shown_on_the_answer_row() {
        let mut input = Dialog::new(&options());
        typed(&mut input, "2");
        let rows = rendered("Which database?", &input, 60, 9);
        assert!(rows.iter().any(|r| r.contains("> 2")), "{rows:?}");
    }

    /// A short dialog used to confirm an option that had scrolled off the
    /// bottom. Moving the selection must bring it back above the editor.
    #[test]
    fn short_question_keeps_the_selected_answer_and_draft_visible() {
        let question = "Storage choice\nThe first option is local. The second option is a server.";
        let mut input = Dialog::new(&options());
        input.event(key(KeyCode::Down));
        typed(&mut input, "draft");
        for width in [42, 23, 80] {
            let rows = rendered(question, &input, width, 6);
            assert!(
                rows[1..3]
                    .iter()
                    .any(|row| row.contains("› 2 (•) Postgres")),
                "{rows:?}"
            );
            assert!(rows[3].contains("> draft"), "{rows:?}");
            assert!(rows[4].contains("Enter"), "{rows:?}");
        }
        assert_eq!(input.line(), "1: draft");
    }

    #[test]
    fn paging_a_wrapped_question_keeps_the_selection_and_draft() {
        let batch = "First row\n一二三四五六七八九十".repeat(3);
        let mut input = Dialog::new(&options());
        let body = Rect::new(3, 5, 18, 2);
        input.event(key(KeyCode::Down));
        typed(&mut input, "draft");
        let (page, lines) = Page::wrap(&input, &batch, body);
        assert!(lines
            .iter()
            .any(|line| line.to_string().contains("Postgres")));
        for _ in 0..12 {
            let (page, _) = Page::wrap(&input, &batch, body);
            input.top = page.scroll(&key(KeyCode::PageUp));
        }
        let (first, lines) = Page::wrap(&input, &batch, body);
        assert_eq!(lines[0].to_string(), "First row");
        assert_eq!(first.scroll(&key(KeyCode::PageDown)), Some(2));
        assert_eq!(page.scroll(&key(KeyCode::Enter)), None);
        let wheel = |kind, row| {
            Event::Mouse(crossterm::event::MouseEvent {
                kind,
                row,
                column: body.x,
                modifiers: KeyModifiers::NONE,
            })
        };
        assert_eq!(
            first.scroll(&wheel(MouseEventKind::ScrollDown, body.y)),
            Some(1)
        );
        assert_eq!(
            page.scroll(&wheel(MouseEventKind::ScrollUp, body.y)),
            Some(page.top - 1)
        );
        assert_eq!(
            first.scroll(&wheel(MouseEventKind::ScrollDown, body.bottom())),
            None
        );
        assert_eq!(input.cursor, 1);
        assert_eq!(input.line(), "1: draft");
    }

    #[test]
    fn requested_rows_grows_with_the_question_and_the_list() {
        let short = requested_rows("one line", &[], 40);
        assert!(requested_rows(&"x".repeat(200), &[], 40) > short);
        assert_eq!(requested_rows("one line", &options(), 40), short + 2);
    }

    #[test]
    fn ctrl_c_interrupts_and_ctrl_d_is_eof() {
        let mut input = Dialog::new(&options());
        let ctrl = |ch| {
            Event::Key(crossterm::event::KeyEvent::new(
                KeyCode::Char(ch),
                KeyModifiers::CONTROL,
            ))
        };
        assert!(matches!(
            input.event(ctrl('c')),
            Step::Done(ReadOutcome::Interrupted)
        ));
        assert!(matches!(
            input.event(ctrl('d')),
            Step::Done(ReadOutcome::Eof)
        ));
    }

    #[test]
    fn typed_text_accumulates_and_backspace_removes_it() {
        let mut input = Dialog::new(&options());
        typed(&mut input, "/disc");
        assert_eq!(input.answer.text(), "/disc");
        input.event(key(KeyCode::Backspace));
        assert_eq!(input.answer.text(), "/dis");
        // A space inside an answer is a space, not a tick.
        typed(&mut input, " it");
        assert_eq!(input.answer.text(), "/dis it");
        assert!(!input.ticked.contains(&true));
    }

    /// Esc ends the read with an empty answer, whatever was typed or ticked.
    /// The chat loop reads that as leaving the question open
    /// (`chat::leave_pending_clarification`).
    #[test]
    fn esc_dismisses_with_an_empty_answer() {
        let mut input = Dialog::new(&options());
        input.event(key(KeyCode::Char(' ')));
        typed(&mut input, "partial");
        if input.answer.editing() {
            assert!(matches!(input.event(key(KeyCode::Esc)), Step::Continue));
            assert_eq!(input.answer.text(), "partial");
        }
        let step = input.event(key(KeyCode::Esc));
        assert!(matches!(step, Step::Done(ReadOutcome::Line(a)) if a.is_empty()));
    }

    /// #2540 round 2 item 1: Ctrl-U clears the whole line, not just one char.
    #[test]
    fn ctrl_u_clears_the_whole_answer() {
        let mut input = Dialog::new(&options());
        typed(&mut input, "/discuss why the plan changed");
        let step = input.event(Event::Key(crossterm::event::KeyEvent::new(
            KeyCode::Char('u'),
            KeyModifiers::CONTROL,
        )));
        assert!(matches!(step, Step::Continue));
        assert_eq!(input.answer.text(), "");
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:22 EST | Date: 2026-12-25
