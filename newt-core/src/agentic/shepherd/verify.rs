//! Diagnostics for verify commands shown at plan approval.

use brush_parser::{tokenize_str, unquote_str, Token};

mod trim;
pub use trim::without_output_trim;

const OUTPUT_FILTERS: &[&str] = &["head", "tail"];
const WORKTREE_NAMES: &[&str] = &["workspace", "worktree"];

/// An advisory and the exact fragment that triggered it, borrowed from the verify command.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VerifyWarning<'a> {
    /// The pipe operator and output filter that can mask a failed check.
    MaskedExit(&'a str),
    /// The `cd` command and its fixed directory or worktree placeholder.
    LeavesWorktree(&'a str),
}

/// Return each match in source order. The command remains the operator's to approve or edit.
#[must_use]
pub fn warnings(source: &str) -> Vec<VerifyWarning<'_>> {
    if source.len() > crate::shell_inspect::MAX_SOURCE_BYTES {
        return Vec::new();
    }
    let Ok(tokens) = tokenize_str(source) else {
        return Vec::new();
    };
    let fragment = |first: &Token, last: &Token| {
        source.get(first.location().start.byte_offset..last.location().end.byte_offset)
    };
    let mut warnings = Vec::new();
    for (index, token) in tokens.iter().enumerate() {
        let following = &tokens[index + 1..];
        let warning = match (token.to_str(), following) {
            ("|" | "|&", [filter @ Token::Word(word, _), ..])
                if unquote_str(word)
                    .rsplit('/')
                    .next()
                    .is_some_and(|name| OUTPUT_FILTERS.contains(&name)) =>
            {
                fragment(token, filter).map(VerifyWarning::MaskedExit)
            }
            ("cd", target)
                if index == 0 || matches!(tokens[index - 1].to_str(), "&&" | "||" | ";" | "\n") =>
            {
                fixed_cd_operand(target)
                    .and_then(|last| fragment(token, last))
                    .map(VerifyWarning::LeavesWorktree)
            }
            _ => None,
        };
        if let Some(warning) = warning {
            warnings.push(warning);
        }
    }
    warnings
}

/// The last token of the operand, including the closing angle of an unquoted placeholder.
fn fixed_cd_operand(tokens: &[Token]) -> Option<&Token> {
    match tokens {
        [Token::Operator(open, _), Token::Word(name, _), close @ Token::Operator(end, _), ..]
            if open == "<" && WORKTREE_NAMES.contains(&name.as_str()) && end == ">" =>
        {
            Some(close)
        }
        [target @ Token::Word(word, _), ..] if fixed_cd_target(word) => Some(target),
        _ => None,
    }
}

fn fixed_cd_target(word: &str) -> bool {
    // Keep Windows path separators. POSIX shell unquoting consumes them.
    let literal = word.trim_matches(['\'', '"']);
    let drive_root = matches!(literal.as_bytes(), [drive, b':', b'/' | b'\\', ..] if drive.is_ascii_alphabetic());
    drive_root
        || std::path::Path::new(literal).has_root()
        || literal.starts_with(r"\\")
        || unquote_str(word)
            .strip_prefix('<')
            .and_then(|name| name.strip_suffix('>'))
            .is_some_and(|name| WORKTREE_NAMES.contains(&name))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Converting Brush byte offsets twice misplaced approval warnings and
    /// prevented removal of the final display filter after Unicode (#3778).
    #[test]
    fn utf8_warnings_and_trim_preserve_the_same_check() {
        use VerifyWarning::{LeavesWorktree, MaskedExit};
        let command = "printf '🌱' && cd '/café' && cargo check |  tail -1";
        assert_eq!(
            warnings(command),
            [LeavesWorktree("cd '/café'"), MaskedExit("|  tail")]
        );
        assert_eq!(
            without_output_trim(command),
            "printf '🌱' && cd '/café' && cargo check"
        );
    }

    #[test]
    fn returns_the_matching_source_for_each_warning_in_command_order() {
        use VerifyWarning::{LeavesWorktree, MaskedExit};
        let command = "echo café && cd  '<workspace>' && cargo check |&  '/bin/tail' -40; cd <worktree> && cargo test|head";
        assert_eq!(
            warnings(command),
            [
                LeavesWorktree("cd  '<workspace>'"),
                MaskedExit("|&  '/bin/tail'"),
                LeavesWorktree("cd <worktree>"),
                MaskedExit("|head"),
            ]
        );
    }

    #[test]
    fn flags_the_observed_pipeline_and_worktree_prefix_together() {
        use VerifyWarning::{LeavesWorktree, MaskedExit};
        assert_eq!(
            warnings("cd <worktree> && cargo check 2>&1 | tail -40"),
            [LeavesWorktree("cd <worktree>"), MaskedExit("| tail")]
        );
        assert_eq!(
            warnings("cargo test|/usr/bin/head -5"),
            [MaskedExit("|/usr/bin/head")]
        );
        // A later check can determine the final status. The pipe still gets an advisory.
        assert_eq!(
            warnings("git log | head -1 && cargo test"),
            [MaskedExit("| head")]
        );
        assert_eq!(
            warnings("cd '/some/checkout' && cargo test"),
            [LeavesWorktree("cd '/some/checkout'")]
        );
        assert_eq!(
            warnings(r#"cd "C:\other\checkout" && cargo test"#),
            [LeavesWorktree(r#"cd "C:\other\checkout""#)]
        );
        assert_eq!(
            warnings("cd '<workspace>' && cargo test"),
            [LeavesWorktree("cd '<workspace>'")]
        );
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

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 10:35 EST | Date: 2026-12-27
