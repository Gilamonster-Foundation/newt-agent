use brush_parser::{parse_tokens, tokenize_str, ParserOptions, Token};

use crate::agentic::routing::parse_trim_spec;

/// Remove numeric head/tail display stages from the end of a proposed check.
/// Return the original source up to the last retained stage, including its redirections.
#[must_use]
pub fn without_output_trim(source: &str) -> &str {
    if !source.contains('|') || source.len() > crate::shell_inspect::MAX_SOURCE_BYTES {
        return source;
    }
    let Ok(tokens) = tokenize_str(source) else {
        return source;
    };
    let Ok(program) = parse_tokens(&tokens, &ParserOptions::default()) else {
        return source;
    };
    let Some((_, pipeline)) = program
        .complete_commands
        .last()
        .and_then(|list| list.0.last())
        .and_then(|item| item.0.iter().last())
    else {
        return source;
    };
    // Only pipes in the last top-level pipeline can be trailing display filters.
    let stage_count = pipeline.seq.len().saturating_sub(1);
    let separators = tokens
        .windows(2)
        .rev()
        .filter(|pair| matches!(&pair[1], Token::Operator(op, _) if op == "|" || op == "|&"));
    let offsets = super::byte_offsets(source);
    let mut check = source;
    for pair in separators.take(stage_count) {
        let [last, pipe] = pair else { break };
        let (Some(&end), Some(&start)) = (
            offsets.get(last.location().end.index),
            offsets.get(pipe.location().end.index),
        ) else {
            break;
        };
        let (Some(upstream), Some(spec)) = (check.get(..end), check.get(start..)) else {
            break;
        };
        // Shell blanks are narrower than parse_trim_spec's ASCII whitespace.
        if pipe.to_str() != "|"
            || spec.contains(['\r', '\x0b', '\x0c'])
            || parse_trim_spec(spec).is_none()
        {
            break;
        }
        // A cmd.exe pipe can be literal through a caret, a quoted string or
        // variable expansion. Only rewrite an unambiguous separator there.
        if cfg!(windows)
            && (upstream.contains(['^', '%', '!']) || upstream.matches('"').count() % 2 != 0)
        {
            break;
        }
        check = upstream;
    }
    check
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_only_terminal_display_stages_and_preserves_the_exact_check() {
        for (check, expected) in [
            ("cargo check 2>&1 | tail -40", "cargo check 2>&1"),
            ("just check|head -n 2", "just check"),
            (
                "cd 'café' && cargo test | tail -n 5 | head -2",
                "cd 'café' && cargo test",
            ),
            ("printf 'a|b' | sort | head -3", "printf 'a|b' | sort"),
            (r"echo x\  | tail -1", r"echo x\ "),
        ] {
            assert_eq!(without_output_trim(check), expected, "{check:?}");
            assert_eq!(without_output_trim(expected), expected);
        }
        for check in [
            "git log | head -1 && cargo test",
            "printf '%s' '| tail -40'",
            "true || tail -40",
            "cargo test |& head -1",
            "cargo test | tail -n +2",
            "cargo test | head -c 1",
            "cargo test | tail -0",
            "cargo test | tail -1 fixture",
            "cargo test | tail -5 > log",
            "cargo test # | head -1",
            "cargo test | head -2 # | tail -1",
            "cat <<'EOF'\n| tail -1\nEOF",
            "printf '%s' \"$(git log | head -1)\"",
            "cargo check | tail\x0c-40",
            "cargo check | tail -40\r",
            "cargo check | tail -40 &",
            "if cargo test | tail -3",
        ] {
            assert_eq!(without_output_trim(check), check, "{check:?}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn leaves_cmd_specific_quoting_and_expansion_to_the_operator() {
        for command in [
            "echo literal ^| tail -40",
            "echo %VALUE% | head -3",
            "echo !VALUE! | tail -2",
        ] {
            assert_eq!(without_output_trim(command), command);
        }
    }
}
