//! Input wrapping, visual rows and cursor projection for the rich editor.

use newt_core::tty::str_width;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;
use tui_textarea::TextArea;

/// Soft-wrap one logical line into visual segments that fit the input width.
/// `first_w` is the available text width for the first segment (after the prompt
/// or gutter indent), `cont_w` for each wrapped continuation. Breaks at the last
/// space within the width (word wrap), falling back to a hard mid-token break so
/// an unbreakable run still fits. Every char belongs to exactly one segment (the
/// breaking space ends its segment, nothing is dropped) so the cursor maps back
/// cleanly. Each entry is `(char_index_where_the_segment_starts, segment_text)`;
/// there is always at least one segment (empty for an empty line).
pub(super) fn wrap_segments(text: &str, first_w: usize, cont_w: usize) -> Vec<(usize, String)> {
    if text.is_empty() {
        return vec![(0, String::new())];
    }
    // Ratatui already supplies complete graphemes, including selectors and
    // joined emoji. Track the scalar index separately for the editor.
    let mut parts = Vec::new();
    let mut start = 0;
    let mut scalar = 0;
    while start < text.len() {
        let width = if start == 0 { first_w } else { cont_w }.max(1);
        let mut end = start;
        let mut space = None;
        let line = text[start..]
            .split_once('\n')
            .map_or(&text[start..], |(s, _)| s);
        for cluster in Span::raw(line).styled_graphemes(Style::default()) {
            let next = end + cluster.symbol.len();
            if end > start && str_width(&text[start..next]) > width {
                break;
            }
            end = next;
            if cluster.symbol == " " {
                space = Some(end);
            }
        }
        if end < text.len() {
            end = space.unwrap_or(end);
        }
        if end == start {
            // A standalone line break can be omitted by the span iterator.
            end += text[start..].chars().next().unwrap().len_utf8();
        }
        let part = &text[start..end];
        parts.push((scalar, part.to_owned()));
        scalar += part.chars().count();
        start = end;
    }
    parts
}

type Selection = ((usize, usize), (usize, usize));

fn append_segment(
    spans: &mut Vec<Span<'static>>,
    text: &str,
    line: usize,
    start: usize,
    selection: Option<Selection>,
) {
    let Some((from, to)) = selection.filter(|(a, b)| (a.0..=b.0).contains(&line)) else {
        spans.push(Span::raw(text.to_owned()));
        return;
    };
    let byte = |col: usize| {
        text.char_indices()
            .nth(col.saturating_sub(start))
            .map_or(text.len(), |(index, _)| index)
    };
    let a = if line == from.0 { byte(from.1) } else { 0 };
    let b = if line == to.0 { byte(to.1) } else { text.len() };
    spans.push(Span::raw(text[..a].to_owned()));
    spans.push(Span::styled(
        text[a..b].to_owned(),
        Style::default().add_modifier(Modifier::REVERSED),
    ));
    spans.push(Span::raw(text[b..].to_owned()));
}

/// Build the wrapped visual rows for the overhang surface, plus the cursor's
/// position in full-row space `(col, row)`. Row 0 is prefixed by `prompt`;
/// wrapped continuations and later logical lines hang-indent by `g`. Pure
/// (no `Frame`) so the wrap + cursor math is unit-tested; `draw_overhang`
/// renders it (with vertical scroll) and `event_loop` uses the row count to
/// size the inline viewport.
pub(super) fn overhang_rows(
    prompt: &Line<'static>,
    lines: &[String],
    cursor: (usize, usize),
    g: u16,
    width: u16,
    hint: Option<&str>,
) -> (Vec<Line<'static>>, u16, u16) {
    input_rows(prompt, lines, cursor, g, width, hint, None)
}

fn input_rows(
    prompt: &Line<'static>,
    lines: &[String],
    cursor: (usize, usize),
    g: u16,
    width: u16,
    hint: Option<&str>,
    selection: Option<Selection>,
) -> (Vec<Line<'static>>, u16, u16) {
    let pw = prompt.width() as u16;
    let (crow, ccol) = cursor;
    let cont_w = width.saturating_sub(g).max(1) as usize;
    let mut rows: Vec<Line> = Vec::new();
    let (mut cx, mut cy) = (pw, 0u16);
    for (i, text) in lines.iter().enumerate() {
        let first_indent = if i == 0 { pw } else { g };
        let first_w = width.saturating_sub(first_indent).max(1) as usize;
        let segs = wrap_segments(text, first_w, cont_w);
        let n = segs.len();
        for (s, (seg_start, seg_text)) in segs.into_iter().enumerate() {
            let indent = if s == 0 { first_indent } else { g };
            let first = i == 0 && s == 0;
            let mut spans = if first {
                prompt.spans.clone()
            } else {
                vec![Span::raw(" ".repeat(indent as usize))]
            };
            append_segment(&mut spans, &seg_text, i, seg_start, selection);
            // The real cursor on an empty draft belongs over the first
            // placeholder cell. A selection never extends into this hint.
            if let Some(h) = hint.filter(|_| first) {
                spans.push(Span::styled(
                    h.to_owned(),
                    Style::default().fg(Color::DarkGray),
                ));
            }
            let line = Line::from(spans);
            if i == crow {
                let seg_end = seg_start + seg_text.chars().count();
                let last = s + 1 == n;
                if (ccol >= seg_start && ccol < seg_end) || (last && ccol >= seg_end) {
                    cy = rows.len() as u16;
                    let cursor_chars = ccol.saturating_sub(seg_start);
                    let cursor_prefix: String = seg_text.chars().take(cursor_chars).collect();
                    let cursor_cells = str_width(&cursor_prefix);
                    cx = indent + cursor_cells as u16;
                }
            }
            rows.push(line);
        }
    }
    (rows, cx, cy)
}

/// Render the prompt as an inline prefix on row 0, the input flowing after it
/// and **soft-wrapping** within the terminal width; continuation/wrapped rows
/// hang-indent by `g`. tui-textarea can't vary indent per row or soft-wrap, so
/// we render the buffer ourselves as a `Paragraph` and place the block cursor by
/// hand. A vertical scroll keeps the cursor row visible when the wrapped input
/// is taller than the inline region.
pub(super) fn draw_overhang(
    f: &mut Frame,
    area: Rect,
    prompt: &Line<'static>,
    textarea: &TextArea,
    g: u16,
    hint: Option<&str>,
    show_cursor: bool,
) -> u16 {
    let (rows, cx, cy) = input_rows(
        prompt,
        textarea.lines(),
        textarea.cursor(),
        g,
        area.width,
        hint,
        textarea.selection_range(),
    );

    // Vertical scroll so the cursor row stays visible past MAX_INPUT_ROWS.
    let last_row = area.height.saturating_sub(1);
    let scroll_y = cy.saturating_sub(last_row);
    f.render_widget(Paragraph::new(rows).scroll((scroll_y, 0)), area);

    // Place the REAL terminal cursor at the input position so it blinks (the
    // terminal's native cursor), sitting on the first hint cell when the line is
    // empty — a placeholder-style cursor rather than a static block tacked on at
    // the end of the dim hint.
    let cur_x = area.x + cx;
    let cur_y = area.y + cy - scroll_y;
    if show_cursor
        && cur_x <= area.right().saturating_sub(1)
        && cur_y <= area.bottom().saturating_sub(1)
    {
        f.set_cursor_position((cur_x, cur_y));
    }
    scroll_y
}

/// A left crop skips a partially visible cluster. A click on the second
/// cell of a wide glyph still lands at the beginning of that glyph.
pub(super) fn cell_offset(text: &str, target: usize, crop: bool) -> usize {
    if text.is_ascii() {
        return target.min(text.len());
    }
    let span = Span::raw(text);
    let mut cells = 0;
    let mut bytes = 0;
    for group in span.styled_graphemes(Style::default()) {
        let next = cells + str_width(group.symbol);
        if cells >= target || (!crop && next > target) {
            break;
        }
        bytes += group.symbol.len();
        cells = next;
    }
    bytes
}
/// The host draws its own soft wraps around the prompt. Reuse those
/// segments on a click, counting bytes in the original, unwrapped draft.
#[cfg(all(unix, feature = "live-spill"))]
pub(super) fn prompt_byte(
    editor: &super::Editor,
    gutter: Option<u16>,
    (area, scroll_y): (Rect, u16),
    col: u16,
    row: u16,
) -> Option<usize> {
    if !area.contains((col, row).into()) || editor.ex().is_some() || editor.confirming() {
        return None;
    }
    let text = editor.text();
    let x = col - area.x;
    let mut y = usize::from(row - area.y) + usize::from(scroll_y);
    let g = super::resolve_gutter(gutter, area.width);
    let hidden = super::command::bang_prefix_chars(&text).filter(|_| editor.selection().is_none());
    let (mut start, prompt, indent) = if let Some(hidden) = hidden {
        let byte = text
            .char_indices()
            .nth(hidden)
            .map_or(text.len(), |(at, _)| at);
        if y == 0 && x == 0 {
            return Some(byte - 1);
        }
        (byte, 1, 1)
    } else if g >= super::GUTTER_W {
        // The wide gutter draws a fresh TextArea. It scrolls by the
        // cursor's overflow in each dimension and never soft wraps.
        let (line, column) = editor.cursor();
        y += (line + 1).saturating_sub(usize::from(area.height));
        let left = (column + 1).saturating_sub(usize::from(area.width - g));
        let start = editor
            .lines()
            .get(..y)?
            .iter()
            .map(|s| s.len() + 1)
            .sum::<usize>();
        let line = editor.lines().get(y)?;
        return Some(start + cell_offset(line, left + usize::from(x.saturating_sub(g)), false));
    } else {
        (0, super::prompt_line(editor, true).width() as u16, g)
    };
    let available = |gap| usize::from(area.width.saturating_sub(gap).max(1));
    let mut gap = prompt;
    for line in text[start..].split('\n') {
        for (_, segment) in wrap_segments(line, available(gap), available(indent)) {
            if y == 0 {
                return Some(
                    start + cell_offset(&segment, usize::from(x.saturating_sub(gap)), false),
                );
            }
            y -= 1;
            gap = indent;
            start += segment.len();
        }
        start += 1;
    }
    // Blank rows below a short draft are still inside the input.
    Some(text.len())
}
