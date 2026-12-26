//! Row layout shares SGR replay, display widths and link boundaries between
//! the physical terminal and the word-wrapping history reader.
use super::{scan, Row, SgrState, Token};

/// How selecting this row and its predecessor reconstructs the source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::cockpit) enum Join {
    Newline,
    Adjacent,
    Space,
}

/// Split one row into physical rows of at most `cols` visible columns, so
/// every row the cockpit writes occupies exactly one terminal row (autowrap
/// is off while the cockpit owns the terminal). Styling carries across the
/// split by replaying the row's SGR state: the presenter resets styles before
/// writing each physical row.
pub(crate) fn wrap_row(row: &[u8], cols: usize) -> Vec<Row> {
    let mut rows = Vec::new();
    visit_lines(row, cols, false, |_, line, _| rows.push(line));
    rows
}

/// Report each physical line and its starting display column in the source.
/// The history reader can discard off-screen lines as soon as it counts them.
#[cfg(any(feature = "live-spill", test))]
pub(in crate::cockpit) fn visit_wrapped_row(
    row: &[u8],
    cols: usize,
    emit: impl FnMut(usize, Row, Join),
) {
    visit_lines(row, cols, true, emit);
}

/// Only choose earlier breaks for prose in the reader. Keep all the source
/// separators for copying, including a space just beyond the margin.
/// Measuring across tokens keeps emphasis within a word from splitting it.
fn word_breaks(tokens: &[Token], cols: usize) -> Vec<(usize, bool)> {
    let mut breaks = Vec::new();
    let (mut start, mut column, mut word) = (0, 0, 0);
    let mut space = true;
    for tok in tokens {
        let Token::Text(text) = tok else { continue };
        for ch in String::from_utf8_lossy(text).chars() {
            let width = newt_core::tty::ch_width(ch);
            if space && !ch.is_whitespace() {
                word = column;
            }
            if column + width > start + cols && column > start {
                let skip = ch == ' ' && !space;
                let at = if !ch.is_whitespace() && word > start {
                    word
                } else {
                    column
                };
                breaks.push((at, skip));
                start = at + usize::from(skip);
            }
            space = ch.is_whitespace();
            column += width;
        }
    }
    breaks
}

fn visit_lines(row: &[u8], cols: usize, prose: bool, mut emit: impl FnMut(usize, Row, Join)) {
    let close = crate::terminal_hyperlink::OSC8_CLOSE.as_bytes();
    let mut link = Vec::new();
    let cols = cols.max(1);
    let (tokens, _) = scan(row);
    let mut breaks = if prose && row.len() > cols {
        word_breaks(&tokens, cols)
    } else {
        Vec::new()
    }
    .into_iter()
    .peekable();
    let mut column = 0;
    let mut join = Join::Newline;
    let mut cur: Row = Vec::new();
    let mut used = 0usize;
    let mut styling = SgrState::default();
    for tok in tokens {
        match tok {
            Token::Text(t) => {
                for ch in String::from_utf8_lossy(&t).chars() {
                    let w = newt_core::tty::ch_width(ch);
                    let planned = breaks.next_if(|(at, _)| *at == column + used);
                    if used > 0 && (planned.is_some() || used + w > cols) {
                        if !link.is_empty() {
                            cur.extend_from_slice(close);
                        }
                        emit(column, std::mem::take(&mut cur), join);
                        column += used;
                        cur.extend_from_slice(&styling.prefix());
                        cur.extend_from_slice(&link);
                        used = 0;
                        if planned.is_some_and(|(_, skip)| skip) {
                            join = Join::Space;
                            column += 1;
                            continue;
                        }
                        join = Join::Adjacent;
                    }
                    let mut buf = [0u8; 4];
                    cur.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                    used += w;
                }
            }
            Token::Sgr(seq) => {
                styling.apply(&seq);
                cur.extend_from_slice(&seq);
            }
            Token::Link(seq) => {
                cur.extend_from_slice(&seq);
                if seq == close {
                    link.clear();
                } else {
                    link = seq;
                }
            }
            _ => {}
        }
    }
    if !link.is_empty() {
        cur.extend_from_slice(close);
    }
    if used != 0 || column == 0 {
        emit(column, cur, join);
    }
}
