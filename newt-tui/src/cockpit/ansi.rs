//! The transcript stream: bytes off the session's pty, turned into lines.
//!
//! Everything the session writes to fd 1/2 arrives here as a byte stream —
//! transcript lines, the spinner's `\r ESC[K …` frames, a permission
//! question, a tracing `WARN`. This module is the ONE place that decides what
//! is a finished line (goes into scrollback above the cockpit), what is the
//! in-progress row (shown as the cockpit's status row), and what must be
//! forwarded to the real terminal untouched (an allowlisted mouse-tracking
//! mode — meaningful to the tty; see [`private_mode_forwarded`]). Bracketed
//! paste, the alternate screen, cursor show/hide and autowrap belong to the
//! presenter, so a child or tool cannot toggle them through this gate.
//!
//! It is a scanner over the sequences *newt itself emits* (crossterm output),
//! not a VT emulator. Cursor motion is dropped on purpose: under the cockpit
//! the two cursor-relative renderers are not constructed, so anything moving
//! the cursor is a stray, and passing it through would let it move the
//! terminal's real cursor into the editor. Unknown sequences are dropped, not
//! forwarded — forwarding is the dangerous default here.

use newt_core::tty::str_width;

/// A control sequence the scanner recognised, in the terms the stream needs.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    /// A printable UTF-8 chunk (no escapes, no `\n`, no `\r`).
    Text(Vec<u8>),
    Newline,
    CarriageReturn,
    /// `ESC[…m` — kept inline in the row bytes; the terminal styles it.
    Sgr(Vec<u8>),
    /// A locally rendered GitHub target. Never accepted from the pty.
    Link(Vec<u8>),
    /// `ESC[K` (0) · `ESC[1K` · `ESC[2K`.
    EraseInLine(u8),
    /// `ESC[nG` — 1-based column.
    MoveToColumn(usize),
    /// `ESC[?…h` / `ESC[?…l` — an allowlisted (mouse-tracking) DEC private mode,
    /// forwarded verbatim. Presenter-owned modes never become this token.
    PrivateMode(Vec<u8>),
    /// Anything else the scanner could delimit — dropped.
    Other,
}

/// Cut `bytes` into tokens. Incomplete trailing sequences are returned as the
/// unconsumed tail so a chunk boundary inside `ESC[` never mis-tokenises.
fn scan(bytes: &[u8]) -> (Vec<Token>, Vec<u8>) {
    let mut out = Vec::new();
    let mut text = Vec::new();
    let mut i = 0;
    let flush_text = |text: &mut Vec<u8>, out: &mut Vec<Token>| {
        if !text.is_empty() {
            out.push(Token::Text(std::mem::take(text)));
        }
    };
    while i < bytes.len() {
        match bytes[i] {
            b'\n' => {
                flush_text(&mut text, &mut out);
                out.push(Token::Newline);
                i += 1;
            }
            b'\r' => {
                flush_text(&mut text, &mut out);
                out.push(Token::CarriageReturn);
                i += 1;
            }
            0x1b => {
                flush_text(&mut text, &mut out);
                match scan_escape(&bytes[i..]) {
                    Some((tok, len)) => {
                        out.push(tok);
                        i += len;
                    }
                    // Incomplete: hand the tail back for the next chunk.
                    None => return (out, bytes[i..].to_vec()),
                }
            }
            // Other C0 controls (BEL, BS, TAB…): TAB is text to a terminal
            // (it advances the cursor); the rest are dropped so they cannot
            // ring or backspace into the cockpit.
            b'\t' => {
                text.push(b'\t');
                i += 1;
            }
            0x00..=0x1f | 0x7f => {
                i += 1;
            }
            _ => {
                text.push(bytes[i]);
                i += 1;
            }
        }
    }
    // Hold back an incomplete trailing UTF-8 sequence, exactly as the escape
    // scanner holds back an incomplete `ESC[`: a multibyte char split across a
    // chunk boundary (a spinner glyph, CJK, a combining mark) must not be
    // tokenised as two partial `Text` runs, or its width is mis-measured and it
    // decodes to replacement characters. What remains in `text` is all complete
    // chars; the carried tail is prepended to the next chunk by `feed`.
    let carry = split_incomplete_utf8(&mut text);
    flush_text(&mut text, &mut out);
    (out, carry)
}

/// Split off any trailing bytes of `text` that begin — but do not complete — a
/// UTF-8 character, returning them to be carried into the next chunk. A
/// genuinely invalid sequence in the interior is left in place for lossy
/// decoding; only a truncation at the very end is held back.
fn split_incomplete_utf8(text: &mut Vec<u8>) -> Vec<u8> {
    match std::str::from_utf8(text) {
        Ok(_) => Vec::new(),
        // `error_len() == None` is std's signal for "valid so far, but the
        // input ended mid-character" — precisely the chunk-boundary split. The
        // incomplete bytes start at `valid_up_to`.
        Err(e) if e.error_len().is_none() => text.split_off(e.valid_up_to()),
        // A real encoding error (`Some(len)`) is not a boundary artefact; leave
        // it for `from_utf8_lossy` to replace so we still make progress.
        Err(_) => Vec::new(),
    }
}

/// Delimit one escape sequence starting at `bytes[0] == ESC`. Returns the
/// token and its byte length, or `None` when the sequence is incomplete.
fn scan_escape(bytes: &[u8]) -> Option<(Token, usize)> {
    let &second = bytes.get(1)?;
    match second {
        b'[' => {
            // CSI: params 0x30–0x3F, intermediates 0x20–0x2F, final 0x40–0x7E.
            let mut j = 2;
            while j < bytes.len() && (0x30..=0x3f).contains(&bytes[j]) {
                j += 1;
            }
            while j < bytes.len() && (0x20..=0x2f).contains(&bytes[j]) {
                j += 1;
            }
            let &fin = bytes.get(j)?;
            if !(0x40..=0x7e).contains(&fin) {
                // Malformed; consume the ESC alone so we make progress.
                return Some((Token::Other, 1));
            }
            let seq = &bytes[..=j];
            let params = &bytes[2..j];
            let tok = match fin {
                b'm' => Token::Sgr(seq.to_vec()),
                b'K' => Token::EraseInLine(first_param(params).unwrap_or(0) as u8),
                b'G' => Token::MoveToColumn(first_param(params).unwrap_or(1).max(1)),
                // A DEC private mode. Forward ONLY the allowlisted mouse family
                // to the real terminal; drop everything else so a child or tool
                // printing to the pty cannot switch the alternate screen, hide
                // the cursor, retoggle bracketed paste, or disable autowrap —
                // all state the presenter owns (#3). `params[1..]` skips the `?`.
                b'h' | b'l' if params.first() == Some(&b'?') => {
                    if private_mode_forwarded(&params[1..]) {
                        Token::PrivateMode(seq.to_vec())
                    } else {
                        Token::Other
                    }
                }
                _ => Token::Other,
            };
            Some((tok, j + 1))
        }
        b']' => {
            // The owned renderer uses one canonical BEL-terminated form.
            // The stream drops even these. Only row layout can retain links.
            let mut j = 2;
            while j < bytes.len() {
                if bytes[j] == 0x07 {
                    if let Some(uri) = bytes[2..j].strip_prefix(b"8;;") {
                        if uri.is_empty()
                            || std::str::from_utf8(uri)
                                .ok()
                                .and_then(crate::terminal_hyperlink::github_number)
                                .is_some()
                        {
                            return Some((Token::Link(bytes[..=j].to_vec()), j + 1));
                        }
                    }
                    return Some((Token::Other, j + 1));
                }
                if bytes[j] == 0x1b && bytes.get(j + 1) == Some(&b'\\') {
                    return Some((Token::Other, j + 2));
                }
                j += 1;
            }
            None
        }
        // Two-byte ESC sequences (ESC 7 / ESC 8 / ESC = …): dropped.
        _ => Some((Token::Other, 2)),
    }
}

fn first_param(params: &[u8]) -> Option<usize> {
    let digits: Vec<u8> = params
        .iter()
        .copied()
        .take_while(u8::is_ascii_digit)
        .collect();
    if digits.is_empty() {
        return None;
    }
    std::str::from_utf8(&digits).ok()?.parse().ok()
}

/// DEC private modes the cockpit forwards from the session's pty to the real
/// terminal — the mouse-tracking family and its coordinate encodings only.
/// These change what the terminal DELIVERS to stdin (input side); they touch
/// none of the presenter-owned OUTPUT state. Deliberately excluded, and dropped
/// by [`private_mode_forwarded`]: alternate screen (47 / 1047 / 1048 / 1049),
/// cursor visibility (25), bracketed paste (2004), autowrap (7), and every
/// other unlisted mode — the presenter owns each of those and a child/tool must
/// not be able to move them out from under it.
const FORWARDED_PRIVATE_MODES: &[u16] = &[1000, 1002, 1003, 1005, 1006, 1015, 1016];

/// Whether a DEC private-mode parameter list — the bytes between `?` and the
/// final `h`/`l` — may be forwarded. True only when it is non-empty and EVERY
/// `;`-separated parameter is allowlisted; an empty, mixed, or unparseable set
/// is dropped whole. Default-deny is the safe posture here (the module's own
/// doctrine: "forwarding is the dangerous default").
fn private_mode_forwarded(params: &[u8]) -> bool {
    let mut any = false;
    for part in params.split(|&b| b == b';') {
        any = true;
        let Ok(text) = std::str::from_utf8(part) else {
            return false;
        };
        let Ok(mode) = text.parse::<u16>() else {
            return false;
        };
        if !FORWARDED_PRIVATE_MODES.contains(&mode) {
            return false;
        }
    }
    any
}

/// One row of styled bytes with no `\n`/`\r` and no cursor motion — safe to
/// write to the terminal at a known position, followed by `\r\n`.
pub(crate) type Row = Vec<u8>;

/// What one chunk of session output produced.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Drained {
    /// Finished rows, in order, for scrollback.
    pub(crate) lines: Vec<Row>,
    /// Sequences to forward to the real terminal verbatim (DEC private modes).
    pub(crate) passthrough: Vec<u8>,
    /// Whether the in-progress row changed (the status row needs a repaint).
    pub(crate) partial_changed: bool,
}

/// The stream model: complete lines out, an in-progress row kept.
#[derive(Debug, Default)]
pub(crate) struct TranscriptStream {
    /// Bytes held back because they ended mid-escape.
    carry: Vec<u8>,
    /// The in-progress row (no newline yet). The spinner lives here.
    partial: Row,
    styling: SgrState,
    /// Where the next print lands in `partial`, in display columns. `\r` and
    /// `ESC[nG` move it; text past the end appends, text before the end
    /// truncates then appends — the terminal would overwrite in place, and for
    /// the sequences newt emits (always erase-then-write) the two agree.
    col: usize,
}

impl TranscriptStream {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// The in-progress row as it currently stands.
    pub(crate) fn partial(&self) -> &[u8] {
        &self.partial
    }

    /// Feed a chunk. Returns the finished lines and what else changed.
    pub(crate) fn feed(&mut self, chunk: &[u8]) -> Drained {
        let mut input = std::mem::take(&mut self.carry);
        input.extend_from_slice(chunk);
        let (tokens, carry) = scan(&input);
        self.carry = carry;
        let mut out = Drained::default();
        for tok in tokens {
            match tok {
                Token::Text(t) => {
                    self.overwrite_at_col();
                    self.partial.extend_from_slice(&t);
                    self.col += str_width(&String::from_utf8_lossy(&t));
                    out.partial_changed = true;
                }
                Token::Sgr(seq) => {
                    // Styling never moves the column.
                    self.overwrite_at_col();
                    self.styling.apply(&seq);
                    self.partial.extend_from_slice(&seq);
                    out.partial_changed = true;
                }
                Token::Newline => {
                    out.lines.push(std::mem::take(&mut self.partial));
                    self.col = 0;
                    out.partial_changed = true;
                }
                Token::CarriageReturn => {
                    self.col = 0;
                }
                Token::MoveToColumn(n) => {
                    self.col = n - 1;
                }
                Token::EraseInLine(mode) => {
                    match mode {
                        // From the cursor to the end.
                        0 => self.truncate_to_col(),
                        // Whole line, either way (1 = to the start, which for a
                        // status row we treat the same as all).
                        _ => {
                            self.partial.clear();
                            self.col = 0;
                        }
                    }
                    out.partial_changed = true;
                }
                Token::PrivateMode(seq) => out.passthrough.extend_from_slice(&seq),
                Token::Link(_) | Token::Other => {}
            }
        }
        out
    }

    /// Prepare `partial` for a print at `self.col`: if the column is inside
    /// the existing row, drop what lies at and after it.
    fn overwrite_at_col(&mut self) {
        if self.col < visible_width(&self.partial) {
            self.truncate_to_col();
        }
        if self.partial.is_empty() {
            self.partial = self.styling.prefix();
        }
    }

    fn truncate_to_col(&mut self) {
        let col = self.col;
        self.partial = clip_to_width(&self.partial, col);
    }
}

/// Display width of a row, ignoring its embedded SGR sequences.
pub(crate) fn visible_width(row: &[u8]) -> usize {
    let (tokens, _) = scan(row);
    tokens
        .iter()
        .map(|t| match t {
            Token::Text(t) => str_width(&String::from_utf8_lossy(t)),
            _ => 0,
        })
        .sum()
}

/// The characters of a row as the terminal shows them, each with its width,
/// styling dropped: what a selection over the row copies (#3474).
#[cfg(any(unix, test))]
pub(crate) fn plain_cells(row: &[u8]) -> Vec<(char, usize)> {
    let (tokens, _) = scan(row);
    tokens
        .iter()
        .filter_map(|t| match t {
            Token::Text(t) => Some(String::from_utf8_lossy(t).into_owned()),
            _ => None,
        })
        .flat_map(|t| t.chars().collect::<Vec<_>>())
        .map(|ch| (ch, newt_core::tty::ch_width(ch)))
        .collect()
}

/// The longest prefix of `row` whose visible width is ≤ `cols`, keeping every
/// SGR sequence that precedes the cut so styling stays balanced.
pub(crate) fn clip_to_width(row: &[u8], cols: usize) -> Row {
    let (tokens, _) = scan(row);
    let mut out = Vec::new();
    let mut used = 0usize;
    for tok in tokens {
        match tok {
            Token::Text(t) => {
                if used >= cols {
                    continue;
                }
                let s = String::from_utf8_lossy(&t);
                let mut taken = String::new();
                for ch in s.chars() {
                    let w = newt_core::tty::ch_width(ch);
                    if used + w > cols {
                        break;
                    }
                    used += w;
                    taken.push(ch);
                }
                out.extend_from_slice(taken.as_bytes());
            }
            Token::Sgr(seq) | Token::Link(seq) => out.extend_from_slice(&seq),
            _ => {}
        }
    }
    out
}

/// Effective SGR attributes, bounded by attribute families rather than the
/// number of color changes in a tool's output. Covers the crossterm SGR
/// vocabulary consumed by this scanner, including indexed and RGB colors.
#[derive(Debug, Default)]
struct SgrState(std::collections::BTreeMap<u16, Vec<u16>>);

impl SgrState {
    /// A host-rendered illustration can carry the same foreground and
    /// background as the terminal asset without replaying any escapes.
    fn color(&self, family: u16) -> Option<ratatui::style::Color> {
        use ratatui::style::Color;
        match self.0.get(&family)?.as_slice() {
            [_, 2, r, g, b] => Some(Color::Rgb(
                (*r).try_into().ok()?,
                (*g).try_into().ok()?,
                (*b).try_into().ok()?,
            )),
            [_, 5, index] => Some(Color::Indexed((*index).try_into().ok()?)),
            [code @ (30..=37 | 40..=47)] => Some(Color::Indexed((code % 10) as u8)),
            [code @ (90..=97 | 100..=107)] => Some(Color::Indexed(8 + (code % 10) as u8)),
            _ => None,
        }
    }

    fn apply(&mut self, seq: &[u8]) {
        let Ok(body) = std::str::from_utf8(&seq[2..seq.len() - 1]) else {
            return;
        };
        let Some(params): Option<Vec<u16>> = body
            .split(';')
            .map(|part| {
                if part.is_empty() {
                    Some(0)
                } else {
                    part.parse().ok()
                }
            })
            .collect()
        else {
            return;
        };
        let mut i = 0;
        while i < params.len() {
            let code = params[i];
            let mut width = 1;
            let key = match code {
                0 => {
                    self.0.clear();
                    None
                }
                1..=9 | 20 | 21 | 51..=53 | 60..=64 | 73 | 74 => Some(match code {
                    21 => 4,
                    6 => 5,
                    52 => 51,
                    61..=64 => 60,
                    74 => 73,
                    _ => code,
                }),
                11..=19 => Some(10),
                30..=37 | 90..=97 => Some(38),
                40..=47 | 100..=107 => Some(48),
                38 | 48 | 58 => {
                    width = match params.get(i + 1) {
                        Some(2) => 5,
                        Some(5) => 3,
                        _ => return,
                    };
                    if i + width > params.len() {
                        return;
                    }
                    Some(code)
                }
                10 | 22..=29 | 39 | 49 | 54 | 55 | 59 | 65 | 75 => {
                    let reset: &[u16] = match code {
                        10 => &[10],
                        22 => &[1, 2],
                        23 => &[3, 20],
                        24 => &[4],
                        25 => &[5],
                        27 => &[7],
                        28 => &[8],
                        29 => &[9],
                        39 => &[38],
                        49 => &[48],
                        54 => &[51],
                        55 => &[53],
                        59 => &[58],
                        65 => &[60],
                        75 => &[73],
                        _ => &[],
                    };
                    for key in reset {
                        self.0.remove(key);
                    }
                    None
                }
                _ => None,
            };
            if let Some(key) = key {
                self.0.insert(key, params[i..i + width].to_vec());
            }
            i += width;
        }
    }

    fn prefix(&self) -> Vec<u8> {
        if self.0.is_empty() {
            return Vec::new();
        }
        let params = self
            .0
            .values()
            .flatten()
            .map(u16::to_string)
            .collect::<Vec<_>>()
            .join(";");
        format!("\x1b[{params}m").into_bytes()
    }
}

/// Decode color runs once when mounting the brand. Never let a logo
/// override change cursor position, modes, or the next column's style.
pub(super) fn artwork_row(row: &str, width: usize) -> ratatui::text::Line<'static> {
    use ratatui::{
        style::Style,
        text::{Line, Span},
    };
    let mut colors = SgrState::default();
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut remaining = width;
    'row: for token in scan(row.as_bytes()).0 {
        match token {
            Token::Sgr(seq) => colors.apply(&seq),
            Token::Text(bytes) => {
                let style = Style {
                    fg: colors.color(38),
                    bg: colors.color(48),
                    ..Style::default()
                };
                for c in String::from_utf8_lossy(&bytes)
                    .chars()
                    .filter(|c| !c.is_control())
                {
                    let cells = newt_core::tty::ch_width(c);
                    if cells > remaining {
                        break 'row;
                    }
                    remaining -= cells;
                    if let Some(last) = spans.last_mut().filter(|s| s.style == style) {
                        last.content.to_mut().push(c);
                    } else {
                        spans.push(Span::styled(c.to_string(), style));
                    }
                }
            }
            _ => {}
        }
    }
    if remaining != 0 {
        spans.push(Span::raw(" ".repeat(remaining)));
    }
    Line::from(spans)
}

#[cfg(any(unix, test))]
mod wrapping;
#[cfg(any(all(unix, feature = "live-spill"), test))]
pub(super) use wrapping::visit_wrapped_row;
#[cfg(any(unix, test))]
pub(crate) use wrapping::wrap_row;
#[cfg(all(unix, feature = "live-spill"))]
pub(super) use wrapping::Join;

#[cfg(test)]
mod tests {
    use super::*;

    fn feed_all(s: &mut TranscriptStream, chunks: &[&[u8]]) -> Vec<String> {
        let mut lines = Vec::new();
        for c in chunks {
            lines.extend(
                s.feed(c)
                    .lines
                    .into_iter()
                    .map(|l| String::from_utf8_lossy(&l).into_owned()),
            );
        }
        lines
    }

    #[test]
    fn plain_lines_split_on_newline_and_keep_the_partial() {
        let mut s = TranscriptStream::new();
        assert_eq!(feed_all(&mut s, &[b"one\ntwo\nthr"]), ["one", "two"]);
        assert_eq!(s.partial(), b"thr");
        assert_eq!(feed_all(&mut s, &[b"ee\n"]), ["three"]);
        assert_eq!(s.partial(), b"");
    }

    /// The spinner's frame: `\r ESC[K text`, repeated with no newline. Each
    /// frame REPLACES the status row; nothing is ever emitted as a line.
    #[test]
    fn spinner_frames_replace_the_partial_and_never_become_lines() {
        let mut s = TranscriptStream::new();
        let d = s.feed(b"\r\x1b[K\xe2\xa0\x8b thinking\xe2\x80\xa6 0.1s");
        assert!(d.lines.is_empty());
        assert!(d.partial_changed);
        let d = s.feed(b"\r\x1b[K\xe2\xa0\x99 thinking\xe2\x80\xa6 0.2s");
        assert!(d.lines.is_empty());
        assert_eq!(
            String::from_utf8_lossy(s.partial()),
            "⠙ thinking… 0.2s",
            "the second frame fully replaced the first"
        );
    }

    /// `LineLease::emit_line`: erase the ephemeral row, write a permanent line
    /// with `\n`, and the spinner repaints on the next tick. The permanent
    /// line comes out clean; the stale frame does not leak into it.
    #[test]
    fn erase_then_permanent_line_yields_a_clean_line() {
        let mut s = TranscriptStream::new();
        s.feed(b"\r\x1b[K\xe2\xa0\x8b thinking\xe2\x80\xa6 0.1s");
        let d = s.feed(b"\r\x1b[K  retrying in 1s\n");
        assert_eq!(d.lines, vec![b"  retrying in 1s".to_vec()]);
        assert_eq!(s.partial(), b"");
    }

    /// SGR rides along inside the row bytes — the terminal styles it, and
    /// width is measured on the visible text only.
    #[test]
    fn sgr_is_kept_inline_and_ignored_for_width() {
        let mut s = TranscriptStream::new();
        let d = s.feed(b"\x1b[38;5;208m\xe2\x9a\x99  read_file\x1b[0m: x\n");
        assert_eq!(d.lines.len(), 1);
        assert!(d.lines[0].starts_with(b"\x1b[38;5;208m"));
        assert_eq!(
            visible_width(&d.lines[0]),
            "⚙  read_file: x".chars().count() + 1 - 1
        );
        assert_eq!(visible_width(b"\x1b[1mab\x1b[0m"), 2);
    }

    #[test]
    fn stream_style_survives_paragraphs_chunk_boundaries_and_physical_wraps() {
        let mut stream = TranscriptStream::new();
        let style = "\x1b[2;3;38;2;70;80;90m";
        let lines = feed_all(
            &mut stream,
            &[b"\x1b[2;3;38;2;70;80", b";90mone\n\ntw", b"o\r\nthree"],
        );
        assert_eq!(
            lines,
            [format!("{style}one"), String::new(), format!("{style}two")]
        );
        assert_eq!(stream.partial(), format!("{style}three").as_bytes());
        assert_eq!(
            wrap_row(stream.partial(), 3),
            [
                format!("{style}thr").into_bytes(),
                format!("{style}ee").into_bytes()
            ]
        );
    }

    #[test]
    fn stream_style_respects_selective_and_full_resets_between_lines() {
        let mut stream = TranscriptStream::new();
        let lines = feed_all(
            &mut stream,
            &[b"\x1b[2;3;38;5;8ma\n\x1b[22;39mb\nc\n\x1b[0m"],
        );
        assert_eq!(lines[2], "\x1b[3mc");
        let answer = feed_all(&mut stream, &[b"\x1b[38;5;7manswer\x1b[0m\nplain\n"]);
        assert!(answer[0].ends_with("\x1b[0m\x1b[38;5;7manswer\x1b[0m"));
        assert_eq!(answer[1], "plain");
        assert!(stream.partial().is_empty());
    }

    #[test]
    fn stream_style_survives_carriage_return_and_erased_status_rows() {
        let mut stream = TranscriptStream::new();
        let lines = feed_all(
            &mut stream,
            &[b"\x1b[38;5;8mold\r\x1b[2Knew\nnext\r\x1b[Kreplacement\n"],
        );
        assert_eq!(lines, ["\x1b[38;5;8mnew", "\x1b[38;5;8mreplacement"]);
    }

    /// Allowlisted DEC private modes (the mouse family) are for the real
    /// terminal, not for a line: forwarded verbatim, never in a row.
    #[test]
    fn allowlisted_private_modes_pass_through_and_leave_no_trace_in_rows() {
        let mut s = TranscriptStream::new();
        let d = s.feed(b"\x1b[?1000h\x1b[?1006hhello\n\x1b[?1000l");
        assert_eq!(d.passthrough, b"\x1b[?1000h\x1b[?1006h\x1b[?1000l");
        assert_eq!(d.lines, vec![b"hello".to_vec()]);
    }

    /// #3 hardening: presenter-owned modes from child/tool output are DROPPED,
    /// never forwarded — a tool cannot switch the alternate screen, hide the
    /// cursor, retoggle bracketed paste, or disable autowrap under the cockpit.
    #[test]
    fn presenter_owned_private_modes_are_dropped_not_forwarded() {
        let mut s = TranscriptStream::new();
        let d = s.feed(b"\x1b[?1049h\x1b[?25l\x1b[?2004l\x1b[?7lhi\n\x1b[?1049l\x1b[?25h\x1b[?7h");
        assert!(
            d.passthrough.is_empty(),
            "alt-screen/cursor/paste/wrap must never reach the terminal: {:?}",
            d.passthrough
        );
        assert_eq!(d.lines, vec![b"hi".to_vec()], "text between them survives");
    }

    /// The mouse-tracking family — single and `;`-combined, enable and disable —
    /// is the one allowlisted family, so newt's own capture and an interactive
    /// child tool keep working.
    #[test]
    fn mouse_tracking_private_modes_are_forwarded() {
        let mut s = TranscriptStream::new();
        let d = s.feed(b"\x1b[?1000h\x1b[?1002;1003;1006h\x1b[?1000;1006l");
        assert_eq!(
            d.passthrough,
            b"\x1b[?1000h\x1b[?1002;1003;1006h\x1b[?1000;1006l",
        );
    }

    /// Default-deny: a mouse mode paired with a presenter-owned one in one `;`
    /// set is dropped whole, not partially applied.
    #[test]
    fn a_mixed_private_mode_set_is_dropped_whole() {
        let mut s = TranscriptStream::new();
        let d = s.feed(b"\x1b[?1000;25hx\n");
        assert!(
            d.passthrough.is_empty(),
            "1000 is allowlisted but 25 is not — deny the set: {:?}",
            d.passthrough
        );
        assert_eq!(d.lines, vec![b"x".to_vec()]);
    }

    /// Cursor motion is DROPPED, not forwarded — forwarding would move the
    /// terminal's real cursor into the cockpit. Pinned because "pass unknown
    /// through" is the tempting default and the wrong one here.
    #[test]
    fn cursor_motion_is_dropped_never_forwarded() {
        let mut s = TranscriptStream::new();
        let d = s.feed(b"\x1b[3A\x1b[Jgone\n\x1b[2Bx");
        assert!(d.passthrough.is_empty());
        assert_eq!(d.lines, vec![b"gone".to_vec()]);
        assert_eq!(s.partial(), b"x");
    }

    /// The modal prompt's redraw: `ESC[1G ESC[2K prompt value`.
    #[test]
    fn move_to_column_and_erase_whole_line_redraw_the_partial() {
        let mut s = TranscriptStream::new();
        s.feed(b"allow? y");
        s.feed(b"\x1b[1G\x1b[2Kallow? ye");
        assert_eq!(s.partial(), b"allow? ye");
    }

    /// A chunk boundary inside an escape sequence must not mis-tokenise: the
    /// tail is carried into the next feed.
    #[test]
    fn an_escape_split_across_chunks_is_reassembled() {
        let mut s = TranscriptStream::new();
        let d1 = s.feed(b"a\x1b[3");
        assert!(d1.lines.is_empty());
        assert_eq!(
            s.partial(),
            b"a",
            "the half-sequence is held back, not printed"
        );
        let d2 = s.feed(b"8;5;1mb\n");
        assert_eq!(d2.lines, vec![b"a\x1b[38;5;1mb".to_vec()]);
    }

    /// #5: a multibyte glyph split across a chunk boundary is reassembled, not
    /// mangled into replacement characters. The braille spinner frame `⠋` (E2
    /// A0 8B) arrives two bytes then one.
    #[test]
    fn a_spinner_glyph_split_across_chunks_is_reassembled_not_mangled() {
        let mut s = TranscriptStream::new();
        let d1 = s.feed(b"\r\x1b[K\xe2\xa0");
        assert!(d1.lines.is_empty());
        assert_eq!(s.partial(), b"", "the half glyph is held back, not shown");
        s.feed(b"\x8b thinking");
        let partial = String::from_utf8_lossy(s.partial());
        assert_eq!(partial, "⠋ thinking", "reassembled cleanly");
        assert!(
            !partial.contains('\u{fffd}'),
            "no replacement char: {partial:?}"
        );
    }

    /// #5: a wide CJK char split across chunks keeps its width and its bytes.
    #[test]
    fn a_cjk_char_split_across_chunks_keeps_its_width() {
        let mut s = TranscriptStream::new();
        s.feed(b"ab\xe4\xb8"); // "ab" + first two bytes of 世 (E4 B8 96)
        assert_eq!(
            s.partial(),
            b"ab",
            "the half CJK char is not in the row yet"
        );
        let d = s.feed(b"\x96 world\n");
        assert_eq!(d.lines, vec!["ab世 world".as_bytes().to_vec()]);
        assert_eq!(
            visible_width(&d.lines[0]),
            2 + 2 + 6,
            "ab + 世(2) + ' world'"
        );
    }

    /// #5: a combining mark split from its base still measures zero width once
    /// reattached — the split does not inflate the column count.
    #[test]
    fn a_combining_mark_split_from_its_base_stays_zero_width() {
        let mut s = TranscriptStream::new();
        s.feed(b"e\xcc"); // 'e' + first byte of the combining acute (CC 81)
        let d = s.feed(b"\x81\n");
        assert_eq!(d.lines, vec!["e\u{301}".as_bytes().to_vec()]);
        assert_eq!(
            visible_width(&d.lines[0]),
            1,
            "base + combining is one cell"
        );
    }

    #[test]
    fn overwrite_after_carriage_return_without_erase_truncates_then_appends() {
        let mut s = TranscriptStream::new();
        s.feed(b"12345");
        s.feed(b"\rab");
        // A real terminal would show "ab345"; the sequences newt emits always
        // erase first, so the simpler truncate-then-append is documented here.
        assert_eq!(s.partial(), b"ab");
    }

    #[test]
    fn clip_keeps_leading_sgr_and_cuts_on_a_cell_boundary() {
        let row = b"\x1b[1mhello \xe4\xb8\x96\xe7\x95\x8c!\x1b[0m".to_vec();
        // "hello " (6) + 世 (2) = 8; a clip at 7 must not split 世.
        let clipped = clip_to_width(&row, 7);
        assert_eq!(clipped, b"\x1b[1mhello \x1b[0m".to_vec());
        assert_eq!(visible_width(&clipped), 6);
    }

    /// The Unix presenter and all test targets need this projection.
    /// Gating it only on Unix broke the Windows test build for #3793.
    /// The live header uses only graphic colors from an override. A
    /// cursor command or color past the 20th column must stay inside it.
    #[test]
    fn artwork_preserves_colors_but_never_controls_or_half_a_cell() {
        use ratatui::style::Color;
        let row = artwork_row("\x1b[31;104mA\x1b[2J\x1b[38;5;42mB\x1b[mC字", 4);
        assert_eq!(row.to_string(), "ABC ");
        assert_eq!(row.spans[0].style.fg, Some(Color::Indexed(1)));
        assert_eq!(row.spans[0].style.bg, Some(Color::Indexed(12)));
        assert_eq!(row.spans[1].style.fg, Some(Color::Indexed(42)));
        assert_eq!(row.spans[2].style, ratatui::style::Style::default());
        assert!(artwork_row("\x1b[38;2;1;2;999mX", 1).spans[0]
            .style
            .fg
            .is_none());
    }

    #[test]
    fn plain_cells_drop_styling_and_keep_widths() {
        assert_eq!(
            plain_cells(b"\x1b[1ma\x1b[0m\xe4\xbd\xa0b"),
            vec![('a', 1), ('你', 2), ('b', 1)]
        );
        assert_eq!(plain_cells(b"\x1b[0m"), Vec::new());
    }

    #[test]
    fn history_never_invents_a_whitespace_row_between_full_width_words() {
        for input in ["abc def", "abc \x1b[1mdef\x1b[0m", "abc 世界"] {
            let mut rows = Vec::new();
            visit_wrapped_row(input.as_bytes(), 3, |column, row, join| {
                if column == 4 {
                    assert_eq!(join, wrapping::Join::Space);
                }
                let text: String = plain_cells(&row).into_iter().map(|(c, _)| c).collect();
                rows.push((column, text));
            });
            assert!(rows.iter().all(|r| !r.1.trim().is_empty()), "{rows:?}");
            assert_eq!(rows[1].0, 4);
            if !input.contains('世') {
                assert_eq!(rows[1].1, "def");
            }
        }
    }

    #[test]
    fn owned_issue_links_survive_wrapping_but_never_enter_from_the_pty() {
        let open = "\x1b]8;;https://github.com/owner/repo/issues/12345\x07";
        let close = "\x1b]8;;\x07";
        let link = format!("{open}#12345{close}");
        let rows = wrap_row(link.as_bytes(), 4);
        assert_eq!(
            rows,
            [
                format!("{open}#123{close}").into_bytes(),
                format!("{open}45{close}").into_bytes()
            ]
        );
        let mut stream = TranscriptStream::new();
        let result = stream.feed(format!("{link}\n").as_bytes());
        assert_eq!(result.lines, [b"#12345".to_vec()]);
        assert!(result.passthrough.is_empty());
    }

    #[test]
    fn wrapped_offsets_measure_display_columns_across_colours_and_wide_characters() {
        let mut starts = Vec::new();
        visit_wrapped_row(
            "\x1b[36ma界界b\u{301}cdef\x1b[0m".as_bytes(),
            4,
            |start, _, _| starts.push(start),
        );
        assert_eq!(starts, [0, 3, 7]);
    }

    #[test]
    fn wrap_row_never_exceeds_cols_and_keeps_styling() {
        let row = b"\x1b[2mabcdefghij\x1b[0m".to_vec();
        let rows = wrap_row(&row, 4);
        assert_eq!(rows.len(), 3);
        for r in &rows {
            assert!(visible_width(r) <= 4, "{r:?}");
        }
        assert_eq!(rows[0], b"\x1b[2mabcd".to_vec());
        assert_eq!(rows[1], b"\x1b[2mefgh".to_vec());
        assert_eq!(rows[2], b"\x1b[2mij\x1b[0m".to_vec());
        // Empty in, one empty row out — an empty line still occupies a row.
        assert_eq!(wrap_row(b"", 10), vec![Vec::<u8>::new()]);
    }

    #[test]
    fn wrapped_rows_replay_color_changes_and_resets() {
        let rows = wrap_row(b"\x1b[38;2;100;110;120mabcd\x1b[1mefgh\x1b[0mijkl", 4);
        assert_eq!(rows[1], b"\x1b[1;38;2;100;110;120mefgh\x1b[0m");
        assert_eq!(rows[2], b"ijkl");
    }

    #[test]
    fn frequent_color_changes_do_not_accumulate_replay_history() {
        let input = "\x1b[31mx\x1b[32my".repeat(50_000);
        let rows = wrap_row(input.as_bytes(), 80);
        let bytes: usize = rows.iter().map(Vec::len).sum();
        assert!(
            bytes < input.len() + rows.len() * 32,
            "replay grew to {bytes} bytes"
        );
        assert!(rows.iter().all(|row| visible_width(row) <= 80));
    }

    #[test]
    fn wide_glyph_wraps_before_the_margin_not_across_it() {
        let rows = wrap_row("ab世".as_bytes(), 3);
        assert_eq!(rows, vec![b"ab".to_vec(), "世".as_bytes().to_vec()]);
    }
}
