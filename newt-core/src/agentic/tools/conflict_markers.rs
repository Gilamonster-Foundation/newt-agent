//! Names conflict hunks in a file tool's result (#3679).
//!
//! Advice only: it reads the bytes the tool already holds, never refuses,
//! never spawns, and is the same for every file type and every git operation
//! that leaves markers.

/// Hunk lines listed before the rest are only counted.
const MAX_LISTED: usize = 8;

/// How every note begins; [`split_note`] finds it by this.
const LEAD: &str = "\nconflict markers: this file holds ";

/// The marker character if `line` starts with exactly seven of `<`, `|`, `=`
/// or `>` followed by a space or the line end.
fn marker(line: &str) -> Option<u8> {
    let b = line.as_bytes();
    let c = *b.first()?;
    let run = b.iter().take_while(|&&x| x == c).count();
    let end = b.get(7).is_none_or(|&x| x == b' ' || x == b'\r');
    (b"<|=>".contains(&c) && run == 7 && end).then_some(c)
}

/// 1-based line of each `<<<<<<<` that opens a full hunk: `<<<<<<<`, an
/// optional diff3 `|||||||`, `=======`, then `>>>>>>>`, in that order.
fn hunks(text: &str) -> Vec<usize> {
    let (mut found, mut open, mut split) = (Vec::new(), None, false);
    for (i, line) in text.lines().enumerate() {
        match (marker(line), open) {
            (Some(b'<'), _) => (open, split) = (Some(i + 1), false),
            (Some(b'='), Some(_)) if !split => split = true,
            (Some(b'>'), Some(start)) if split => {
                found.push(start);
                open = None;
            }
            _ => {}
        }
    }
    found
}

/// Note line (starting with a newline) naming the conflict hunks in `text`,
/// or "" when it has none. Covers the whole file, not one page of it.
pub(crate) fn note(text: &str) -> String {
    let found = hunks(text);
    let n = found.len();
    if n == 0 {
        return String::new();
    }
    let lines: Vec<String> = found
        .iter()
        .take(MAX_LISTED)
        .map(usize::to_string)
        .collect();
    let more = match n.saturating_sub(MAX_LISTED) {
        0 => String::new(),
        rest => format!(", and {rest} more"),
    };
    let (hunk, line) = if n == 1 {
        ("hunk", "line")
    } else {
        ("hunks", "lines")
    };
    // States what was seen: docs and tests show full hunks on purpose.
    format!(
        "{LEAD}{n} conflict {hunk} (`<<<<<<<` at {line} {}{more}, whole file).",
        lines.join(", ")
    )
}

/// `(rest, note)` when `content` ends with a note shaped like [`note`]'s, else
/// `None`. Shape only: the caller decides whether the note is really ours.
pub(crate) fn split_note(content: &str) -> Option<(&str, &str)> {
    let at = content.rfind(LEAD)?;
    let note = &content[at..];
    (!note[1..].contains('\n')).then(|| (&content[..at], note))
}

#[cfg(test)]
mod tests {
    use super::*;

    const HUNK: &str = "<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> topic\n";

    #[test]
    fn a_full_hunk_is_named_by_its_opening_line() {
        let text = format!("a\nb\n{HUNK}c\n{HUNK}");
        assert_eq!(hunks(&text), [3, 9]);
        let note = note(&text);
        assert!(note.contains("2 conflict hunks"), "{note}");
        assert!(note.contains("at lines 3, 9, whole file"), "{note}");
    }

    #[test]
    fn a_diff3_base_section_is_allowed() {
        let text = "<<<<<<< ours\na\n||||||| base\nb\n=======\nc\n>>>>>>> theirs\n";
        assert_eq!(hunks(text), [1]);
        assert!(note(text).contains("1 conflict hunk (`<<<<<<<` at line 1,"));
    }

    #[test]
    fn prose_and_lone_markers_are_not_hunks() {
        for text in [
            "Title\n=======\n\nBody text.\n",
            "let fixture = 1;\n<<<<<<< HEAD\nno split or close follows\n",
            "=======\n>>>>>>> out of order\n<<<<<<< opener last\n",
            "<<<<<<<< eight\n========\n>>>>>>>> eight\n",
            "<<<<<<<x\n=======x\n>>>>>>>x\n",
        ] {
            assert_eq!(note(text), "", "{text:?}");
        }
    }

    #[test]
    fn crlf_markers_count() {
        assert_eq!(hunks("<<<<<<< a\r\nx\r\n=======\r\ny\r\n>>>>>>>\r\n"), [1]);
    }

    #[test]
    fn many_hunks_are_counted_not_all_listed() {
        let text = HUNK.repeat(300);
        let note = note(&text);
        assert!(note.contains("300 conflict hunks"), "{note}");
        assert!(
            note.contains("at lines 1, 6, 11, 16, 21, 26, 31, 36, and 292 more"),
            "{note}"
        );
    }
}
