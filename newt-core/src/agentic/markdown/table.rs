//! GFM table rendering (Step 25.2): box-drawing layout with display-width
//! column fit and per-column alignment.
//!
//! Borders are dim (`FADE`); header cells are bold. Column widths are the max
//! *display* width of their cells (CJK/emoji counted correctly via
//! `unicode-width`), shrunk to fit the wrap budget by shaving the widest column
//! first, with overflowing cells word-wrapped onto further lines. Like the rest of
//! the renderer this runs color-on only (color-off returns source verbatim a
//! layer up), so there is no ASCII-border fallback path here.

use super::emitter::fade;
use super::inline::{render_cells, wrap_cells, Cell, RESET};
use super::width::ch_width;
use pulldown_cmark::Alignment;

/// Accumulates a table's cells as the parser walks it; rendered on `End(Table)`.
pub(super) struct TableBuilder {
    pub aligns: Vec<Alignment>,
    pub header: Vec<Vec<Cell>>,
    pub rows: Vec<Vec<Vec<Cell>>>,
    /// Cells of the row currently being parsed.
    pub cur_row: Vec<Vec<Cell>>,
}

impl TableBuilder {
    pub(super) fn new(aligns: Vec<Alignment>) -> Self {
        Self {
            aligns,
            header: Vec::new(),
            rows: Vec::new(),
            cur_row: Vec::new(),
        }
    }
}

/// Display width of a cell's content.
fn vis_width(cells: &[Cell]) -> usize {
    cells.iter().map(|c| ch_width(c.ch)).sum()
}

/// Wrap a border fragment in the dim hue.
fn dim(s: &str) -> String {
    format!("{}{s}{RESET}", fade())
}

/// Word-wrap a cell to `width` display columns. A word wider than the column is
/// split, because overflowing it would push the borders out of line.
fn wrap(cells: &[Cell], width: usize) -> Vec<Vec<Cell>> {
    if vis_width(cells) <= width {
        return vec![cells.to_vec()];
    }
    let mut lines = Vec::new();
    for line in wrap_cells(cells, width) {
        let (mut start, mut w) = (0, 0);
        for (i, c) in line.iter().enumerate() {
            let cw = ch_width(c.ch);
            if w + cw > width && i > start {
                lines.push(line[start..i].to_vec());
                (start, w) = (i, 0);
            }
            w += cw;
        }
        lines.push(line[start..].to_vec());
    }
    lines
}

/// Render one wrapped line of a cell: padded, aligned, styled (no borders).
fn render_cell(
    cells: &[Cell],
    width: usize,
    align: Alignment,
    header: bool,
    links: &[(String, String)],
) -> String {
    let mut content = cells.to_vec();
    if header {
        for c in &mut content {
            c.style.bold = true;
        }
    }
    let pad = width.saturating_sub(vis_width(cells));
    let (lp, rp) = match align {
        Alignment::Right => (pad, 0),
        Alignment::Center => (pad / 2, pad - pad / 2),
        Alignment::Left | Alignment::None => (0, pad),
    };
    format!(
        "{}{}{}",
        " ".repeat(lp),
        render_cells(&content, links),
        " ".repeat(rp)
    )
}

/// Render one row as `│ c1 │ c2 │` lines, as many as its tallest cell needs.
fn render_row(
    row: &[Vec<Cell>],
    widths: &[usize],
    aligns: &[Alignment],
    header: bool,
    links: &[(String, String)],
    padding: &str,
) -> Vec<String> {
    let cells: Vec<Vec<Vec<Cell>>> = widths
        .iter()
        .enumerate()
        .map(|(i, &w)| wrap(row.get(i).map_or(&[][..], Vec::as_slice), w))
        .collect();
    let height = cells.iter().map(Vec::len).max().unwrap_or(1);
    (0..height)
        .map(|n| {
            let mut s = String::new();
            for (i, &w) in widths.iter().enumerate() {
                s.push_str(&dim("│"));
                s.push_str(padding);
                let line = cells[i].get(n).map_or(&[][..], Vec::as_slice);
                let align = aligns.get(i).copied().unwrap_or(Alignment::None);
                s.push_str(&render_cell(line, w, align, header, links));
                s.push_str(padding);
            }
            s.push_str(&dim("│"));
            s
        })
        .collect()
}

/// Shrink columns to fit `avail` total content columns by shaving the widest
/// column. A column must still fit its widest glyph between the borders.
fn shrink(natural: &[usize], minimum: &[usize], avail: usize) -> Vec<usize> {
    let mut widths = natural.to_vec();
    let mut sum: usize = widths.iter().sum();
    while sum > avail {
        let target = widths
            .iter()
            .enumerate()
            .filter(|(i, &w)| w > minimum[*i])
            .max_by_key(|(_, &w)| w)
            .map(|(i, _)| i);
        match target {
            Some(i) => {
                widths[i] -= 1;
                sum -= 1;
            }
            None => break,
        }
    }
    widths
}

/// Render a complete table to styled lines (no container prefix — the caller
/// prepends blockquote bars / list indent). `budget` is the display width
/// available for the whole table.
pub(super) fn render_table(
    aligns: &[Alignment],
    header: &[Vec<Cell>],
    rows: &[Vec<Vec<Cell>>],
    budget: usize,
    links: &[(String, String)],
) -> Vec<String> {
    let ncols = aligns
        .len()
        .max(header.len())
        .max(rows.iter().map(Vec::len).max().unwrap_or(0));
    if ncols == 0 {
        return Vec::new();
    }

    // Natural (unconstrained) column widths.
    let mut natural = vec![0usize; ncols];
    let mut minimum = vec![1usize; ncols];
    for row in std::iter::once(header).chain(rows.iter().map(Vec::as_slice)) {
        for (i, cell) in row.iter().enumerate() {
            let mut width = 0;
            for c in cell {
                let w = ch_width(c.ch);
                minimum[i] = minimum[i].max(w);
                width += w;
            }
            natural[i] = natural[i].max(width);
        }
    }

    // Drop optional spaces before squeezing a wide character through a
    // border. Rules and rows must use exactly the same amount of padding.
    let borders = ncols + 1;
    let padding = if borders + 2 * ncols + minimum.iter().sum::<usize>() <= budget {
        " "
    } else {
        ""
    };
    let overhead = borders + 2 * ncols * padding.len();
    let widths = shrink(&natural, &minimum, budget.saturating_sub(overhead));

    let rule = |left: &str, mid: &str, right: &str| -> String {
        let mut s = String::from(left);
        for (i, &w) in widths.iter().enumerate() {
            s.push_str(&"─".repeat(w + 2 * padding.len()));
            s.push_str(if i + 1 < widths.len() { mid } else { right });
        }
        dim(&s)
    };

    let mut out = Vec::with_capacity(rows.len() + 4);
    out.push(rule("┌", "┬", "┐"));
    out.extend(render_row(header, &widths, aligns, true, links, padding));
    out.push(rule("├", "┼", "┤"));
    for r in rows {
        out.extend(render_row(r, &widths, aligns, false, links, padding));
    }
    out.push(rule("└", "┴", "┘"));
    out
}

/// #3859. In a narrow Framed pane a two-cell character must still fit
/// between borders, even if this leaves no space for optional padding.
#[cfg(test)]
#[test]
fn a_column_never_splits_a_wide_glyph_across_its_border() {
    use super::{render_markdown, RenderOpts};
    let text = "| A | B | C | D |\n|---|---|---|---|\n| 東方 | 京都 | 題名 | 西日 |";
    for cols in [19, 20, 21, 22] {
        let rendered = render_markdown(text, RenderOpts { cols, color: true });
        let plain = crate::tty::width::strip_ansi(&rendered);
        let mut widths = plain.lines().map(crate::tty::str_width);
        let top = widths.next().expect("table");
        assert!(
            top <= cols && widths.all(|width| width == top),
            "{rendered:?}"
        );
        for ch in "東方京都題名西日".chars() {
            assert!(rendered.contains(ch));
        }
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 07:54 EST | Date: 2026-12-26
