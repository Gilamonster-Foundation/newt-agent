//! Advice after a Rust edit: does the file still parse, and if not, where
//! does it first break (#3383). It rides in the tool result so the model
//! learns of a broken delimiter before a build round. Never a refusal, never
//! a spawn: it reuses the compiled-in tree-sitter grammar behind the `ast`
//! feature, and is empty (no advice) in builds without it.

/// Sources larger than this are not checked; the advice says so.
#[cfg(feature = "ast")]
const MAX_CHECK_BYTES: usize = 4 * 1024 * 1024;
/// Wall-clock budget for one parse; past it the advice says so.
#[cfg(feature = "ast")]
const MAX_CHECK_TIME: std::time::Duration = std::time::Duration::from_millis(750);

/// Advice line (starting with a newline) for `path` holding `text`, or "".
/// Empty for a non-`.rs` path, a clean parse, or a build without `ast`.
pub(super) fn advice(path: &str, text: &str) -> String {
    if std::path::Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        != Some("rs")
    {
        return String::new();
    }
    advice_rust(text)
}

#[cfg(not(feature = "ast"))]
fn advice_rust(_text: &str) -> String {
    String::new()
}

#[cfg(feature = "ast")]
fn advice_rust(text: &str) -> String {
    if text.len() > MAX_CHECK_BYTES {
        return format!(
            "\nparse check skipped: file is over {} MiB (advice only)",
            MAX_CHECK_BYTES >> 20
        );
    }
    match first_error(text, MAX_CHECK_TIME) {
        Ok(None) => String::new(),
        Ok(Some((line, col, what))) => format!(
            "\nparse check: this Rust file no longer parses. First error at line {line}, column {col}: {what}. \
             The edit was applied; fix it before building."
        ),
        Err(why) => format!("\nparse check skipped: {why} (advice only)"),
    }
}

/// `Ok(Some((line, column, description)))` (1-based) for the first syntax error.
#[cfg(feature = "ast")]
fn first_error(
    text: &str,
    budget: std::time::Duration,
) -> Result<Option<(usize, usize, String)>, String> {
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&tree_sitter_rust::LANGUAGE.into())
        .map_err(|e| e.to_string())?;
    let start = std::time::Instant::now();
    let mut over = |_: &tree_sitter::ParseState| {
        if start.elapsed() > budget {
            std::ops::ControlFlow::Break(())
        } else {
            std::ops::ControlFlow::Continue(())
        }
    };
    let bytes = text.as_bytes();
    let tree = parser
        .parse_with_options(
            &mut |at, _| &bytes[at.min(bytes.len())..],
            None,
            Some(tree_sitter::ParseOptions::new().progress_callback(&mut over)),
        )
        .ok_or_else(|| format!("parse exceeded {} ms", budget.as_millis()))?;
    let root = tree.root_node();
    if !root.has_error() {
        return Ok(None);
    }
    let mut node = root;
    // Descend to the earliest error-bearing leaf of the tree.
    'down: loop {
        if node.is_error() || node.is_missing() {
            break;
        }
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            if child.has_error() || child.is_missing() {
                node = child;
                continue 'down;
            }
        }
        break;
    }
    let at = node.start_position();
    let what = if node.is_missing() {
        format!("missing `{}`", node.kind())
    } else {
        let snippet: String = text[node.start_byte()..]
            .chars()
            .take_while(|c| *c != '\n')
            .take(40)
            .collect();
        format!("unexpected `{}`", snippet.trim_end())
    };
    // Column counts bytes in tree-sitter; report characters.
    let line_start = text[..node.start_byte()].rfind('\n').map_or(0, |i| i + 1);
    let col = text[line_start..node.start_byte()].chars().count() + 1;
    Ok(Some((at.row + 1, col, what)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_rust_paths_and_clean_files_give_no_advice() {
        assert_eq!(advice("a.py", "def ("), "");
        assert_eq!(advice("a.rs", "fn main() {}\n"), "");
    }

    #[cfg(feature = "ast")]
    #[test]
    fn a_stray_closing_brace_is_named_with_line_and_column() {
        let out = advice("a.rs", "fn a() {\n    1\n}\n}\n");
        assert!(out.contains("no longer parses"), "{out}");
        assert!(out.contains("line 4, column 1"), "{out}");
        assert!(out.contains('}'), "{out}");
    }

    #[cfg(feature = "ast")]
    #[test]
    fn an_oversize_source_is_skipped_and_says_so() {
        let big = "//".repeat(MAX_CHECK_BYTES);
        assert!(advice("a.rs", &big).contains("skipped"));
    }

    #[cfg(feature = "ast")]
    #[test]
    fn an_exhausted_time_budget_is_skipped_and_says_so() {
        let src = "fn a() {}\n".repeat(50_000);
        let r = first_error(&src, std::time::Duration::ZERO);
        assert!(r.is_err(), "{r:?}");
    }

    /// Run 6 leftover (#3383): the model moved a block out of a large file and
    /// left an extra `}` behind. Fixture: the leftover diff's shape, in memory.
    #[cfg(feature = "ast")]
    #[test]
    fn the_run6_extraction_leftover_is_named() {
        let mut src = String::from("impl RepeatCallGuard {\n    fn f(&self) {}\n}\n\n");
        // The cut removed the item header and body start but left its tail.
        src.push_str("    fn tail(&self) {\n        work();\n    }\n}\n\nfn after() {}\n");
        let out = advice("newt-core/src/agentic/mod.rs", &src);
        assert!(out.contains("First error at line"), "{out}");
    }
}
