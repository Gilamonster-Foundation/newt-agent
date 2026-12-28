//! Reading surfaces share a disclosure vocabulary and a single body palette.
mod sections;
use newt_core::ColorMode;
use newtui::components::accordion::{Accordion, Action, Command};
use newtui::components::fold_list::FoldState;
use ratatui::style::{Color, Style};
pub(crate) use sections::{Section, Sections};

/// Offsets increase towards newer rows, including inside a nested window.
pub(crate) fn wheel(kind: crossterm::event::MouseEventKind) -> Option<isize> {
    use crossterm::event::MouseEventKind::{ScrollDown, ScrollUp};
    match kind {
        ScrollUp => Some(-1),
        ScrollDown => Some(1),
        _ => None,
    }
}

/// A disclosure is independent of the focus and response of its parent.
pub(crate) fn toggle(list: &mut Accordion, index: usize) -> Option<bool> {
    list.items().get(index)?;
    list.command(Command::Select(index));
    match list.command(Command::Toggle) {
        Action::Expansion { open, .. } => Some(open),
        _ => None,
    }
}

pub(crate) fn collapsed(mode: ColorMode) -> char {
    if mode.is_mono() {
        '>'
    } else {
        '▶'
    }
}

pub(crate) fn disclosure(mode: ColorMode, state: FoldState) -> char {
    match state {
        FoldState::Collapsed => collapsed(mode),
        FoldState::Expanded if mode.is_mono() => 'v',
        FoldState::Expanded => '▼',
        FoldState::Plain => ' ',
    }
}

pub(crate) fn detail_style(color: ColorMode) -> Style {
    match color {
        ColorMode::Light => Style::default()
            .bg(Color::Rgb(232, 240, 244))
            .fg(Color::Black),
        ColorMode::Mono | ColorMode::Never => Style::default(),
        _ => Style::default()
            .bg(Color::Rgb(30, 38, 44))
            .fg(Color::Rgb(220, 228, 234)),
    }
}
