//! The editor and transcript share a background. Only the authored cells
//! belong on the clipboard, including whitespace the operator typed.
use super::{ansi::Join, presenter::line_to_ansi, session::paint::input_style};
use newt_core::{tty::str_width, ColorMode};
use ratatui::text::{Line, Span};
use std::ops::Range;

pub(super) const GUTTER: usize = 2;

pub(super) struct PromptRow {
    pub text: String,
    pub join: Join,
    pub first: bool,
    pub color: ColorMode,
}

impl PromptRow {
    pub fn cells(&self) -> Range<usize> {
        GUTTER..GUTTER + str_width(&self.text)
    }

    fn line<'a>(
        first: bool,
        color: ColorMode,
        text: impl Into<std::borrow::Cow<'a, str>>,
    ) -> Line<'a> {
        let style = input_style(color);
        let mark = if !first {
            "  "
        } else if color.is_mono() {
            "> "
        } else {
            newt_core::tty::MODAL_INPUT_GLYPH
        };
        let cue = if style.bg.is_some() {
            style.fg(crate::theme::color(crate::theme::Role::Dim))
        } else {
            style
        };
        Line::from(vec![Span::styled(mark, cue), Span::styled(text, style)])
    }

    pub fn into_line(self) -> Line<'static> {
        Self::line(self.first, self.color, self.text)
    }

    pub fn render(&self, cols: usize) -> String {
        let mut line = Self::line(self.first, self.color, self.text.as_str());
        let style = input_style(self.color);
        if style.bg.is_none() {
            return line.to_string();
        }
        let pad = cols.saturating_sub(self.cells().end);
        if pad > 0 {
            line.push_span(Span::styled(" ".repeat(pad), style));
        }
        String::from_utf8(line_to_ansi(&line).expect("writing to a vector")).expect("UTF-8 spans")
    }

    /// A soft break preserves every byte, including the separating space.
    pub fn wrap(
        line: &str,
        width: usize,
        color: ColorMode,
        first: bool,
        join: Join,
    ) -> impl Iterator<Item = Self> {
        crate::rich_input::geometry::wrap_segments(line, width, width)
            .into_iter()
            .enumerate()
            .map(move |(i, (_, text))| Self {
                text,
                join: if i == 0 { join } else { Join::Adjacent },
                first: first && i == 0,
                color,
            })
    }
}
