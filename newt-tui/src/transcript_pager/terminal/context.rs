//! Reuse the read-only NewtUI output window, including its search field,
//! pointer tracking, scrollbars, screen loan and restoration guards.
use super::super::OutputView;
use super::{AltScreenGuard, Chrome, CrosstermBackend, InputSurface, Layout, Pointer};
use crate::context_browser::{Browser, Move};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::Rect;

fn navigation(key: KeyEvent, searching: bool) -> Option<Move> {
    if searching
        || key.kind != KeyEventKind::Press
        || key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
    {
        return None;
    }
    Some(match key.code {
        KeyCode::Char('[') => Move::Previous,
        KeyCode::Char(']') => Move::Next,
        KeyCode::Char('{') => Move::PreviousTurn,
        KeyCode::Char('}') => Move::NextTurn,
        KeyCode::Tab => Move::NextLink,
        KeyCode::BackTab => Move::PreviousLink,
        KeyCode::Enter => Move::Follow,
        KeyCode::Backspace => Move::Back,
        _ => return None,
    })
}

pub(crate) fn run_context_browser(
    mut browser: Browser<'_>,
    surface: &mut dyn InputSurface,
    terminal_owns_turn: bool,
) -> anyhow::Result<()> {
    let mut guard = AltScreenGuard::for_surface(surface, terminal_owns_turn)?;
    #[cfg(unix)]
    let _mouse = guard.capture()?;
    let mut layout = Layout::viewer();
    let mut window = layout.open();
    let mut terminal = ratatui::Terminal::new(CrosstermBackend::new(&mut guard.out))?;
    terminal.clear()?;
    let mut view = OutputView::new(browser.lines());
    let mut held = None;
    loop {
        let mut body = Rect::default();
        terminal.draw(|frame| {
            body = view.draw_window(
                frame,
                &mut window,
                &Chrome {
                    title: &browser.page.title,
                    subtitle: Some(
                        "[ ] request · { } turn · Tab source · Enter open · Backspace back".into(),
                    ),
                    hint: None,
                },
            );
        })?;
        let event = newt_core::tty::input::read()?;
        let pressed = held.take();
        if let Event::Mouse(mouse) = event {
            use crossterm::event::{
                MouseButton::Left,
                MouseEventKind::{Down, Up},
            };
            match window.pointer(mouse) {
                Pointer::Close => return Ok(()),
                Pointer::Scroll { top, left } => view.scroll_to(top, left),
                Pointer::Body if body.contains((mouse.column, mouse.row).into()) => {
                    let index = view.scroll + usize::from(mouse.row - body.y);
                    if index < browser.page.links.len() {
                        match mouse.kind {
                            Down(Left) => held = Some(index),
                            Up(Left) if pressed == Some(index) => {
                                browser.follow(index)?;
                                view = OutputView::new(browser.lines());
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
            continue;
        }
        window.cancel_press();
        if let Event::Key(key) = event {
            if let Some(action) = navigation(key, view.query.is_some()) {
                browser.navigate(action)?;
                view = OutputView::new(browser.lines());
                view.scroll_to(browser.selected, 0);
            } else if view.key(key, usize::from(body.height)) {
                return Ok(());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The search editor owns its text and Enter, even over a source link.
    #[test]
    fn context_browser_search_never_navigates() {
        for key in [KeyCode::Char(']'), KeyCode::Enter, KeyCode::Backspace] {
            assert!(navigation(key.into(), true).is_none());
            assert!(navigation(key.into(), false).is_some());
        }
        assert!(navigation(KeyCode::Esc.into(), false).is_none());
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 16:16 EST | Date: 2026-12-25
