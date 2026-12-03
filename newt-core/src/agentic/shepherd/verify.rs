//! Diagnostics for verify commands shown at plan approval.

use brush_parser::{tokenize_str, unquote_str, Token};

/// Flag observed command shapes that can test the wrong tree or report the
/// wrong exit status. The command remains the operator's to approve or edit.
#[must_use]
pub fn warnings(source: &str) -> Vec<&'static str> {
    if source.len() > crate::shell_inspect::MAX_SOURCE_BYTES {
        return Vec::new();
    }
    let Ok(tokens) = tokenize_str(source) else {
        return Vec::new();
    };
    let mut warnings = Vec::new();
    if tokens.windows(2).any(|pair| {
        matches!(&pair[0], Token::Operator(op, _) if op == "|" || op == "|&")
            && matches!(&pair[1], Token::Word(word, _) if matches!(unquote_str(word).rsplit('/').next(), Some("head" | "tail")))
    }) {
        warnings.push("Piping into head or tail can hide a failed check's exit status. Run the check directly.");
    }
    for (index, token) in tokens.iter().enumerate() {
        if token.to_str() != "cd"
            || (index > 0 && !matches!(tokens[index - 1].to_str(), "&&" | "||" | ";" | "\n"))
        {
            continue;
        }
        let target = &tokens[index + 1..];
        let placeholder = matches!(target, [Token::Operator(open, _), Token::Word(name, _), Token::Operator(close, _), ..]
            if open == "<" && matches!(name.as_str(), "workspace" | "worktree") && close == ">");
        let fixed_directory =
            matches!(target.first(), Some(Token::Word(word, _)) if fixed_cd_target(word));
        if placeholder || fixed_directory {
            warnings.push("The check starts in the step's worktree. A fixed directory or placeholder can fail or check a different checkout. Use a path relative to the step.");
            break;
        }
    }
    warnings
}

fn fixed_cd_target(word: &str) -> bool {
    // Keep Windows path separators. POSIX shell unquoting consumes them.
    let literal = word.trim_matches(['\'', '"']);
    let drive_root = matches!(literal.as_bytes(), [drive, b':', b'/' | b'\\', ..] if drive.is_ascii_alphabetic());
    drive_root
        || std::path::Path::new(literal).has_root()
        || literal.starts_with(r"\\")
        || matches!(unquote_str(word).as_str(), "<workspace>" | "<worktree>")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_the_observed_pipeline_and_worktree_prefix_together() {
        assert_eq!(
            warnings("cd <worktree> && cargo check 2>&1 | tail -40").len(),
            2
        );
        assert_eq!(warnings("cargo test|/usr/bin/head -5").len(), 1);
        assert_eq!(warnings("cd '/some/checkout' && cargo test").len(), 1);
        assert_eq!(warnings(r#"cd "C:\other\checkout" && cargo test"#).len(), 1);
        assert_eq!(warnings("cd '<workspace>' && cargo test").len(), 1);
        for command in [
            "cargo test",
            "cd crates/parser && cargo test",
            "echo 'cd <workspace> | tail'",
            "head -3 fixture | diff - expected",
            "cargo test && tail -5 results",
        ] {
            assert!(warnings(command).is_empty(), "{command}");
        }
    }
}
