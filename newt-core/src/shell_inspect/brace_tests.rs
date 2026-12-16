//! Brace expansion that can reassemble shell syntax (#557).
//!
//! Brush brace-expands a word and parses each result again as a word of its
//! own, so a `$` copied into a result can complete syntax that the source
//! never held.

use super::*;

/// Before this fix the inspector approved each source. `tests/brush_real.rs`
/// shows Brush running the payload of forms 1, 3, 4 and 5, the for loop,
/// the array element and the array index.
#[test]
fn brace_expansion_that_can_reassemble_syntax_is_refused() {
    for source in [
        // 1. `${payload@P}` assembled from brace members.
        "payload='$(touch M)'; echo ${{payload@P,y}}",
        // 2. The transform split across members.
        "payload='$(touch M)'; echo ${payload{@P,}}",
        // 3. No variable: `$(touch M)` assembled inside a default value.
        r#"echo "${unset:-"${(,x}touch M){}"}""#,
        // 4. The same through the quotes Brush adds around an operand.
        r#"echo "${unset:-x"${(,y}touch M){}"}""#,
        // 5. A redirect target.
        "payload='$(touch M)'; echo hi > /dev/null${{payload@P,y}}",
        // A bare `$` beside the brace expression, in other word positions.
        "payload='$(touch M)'; echo {$,}{payload@P}",
        "payload='$(touch M)'; for v in {$,}{payload@P}; do :; done",
        "payload='$(touch M)'; a=(${{payload@P,y}})",
        "payload='$(touch M)'; a[{$,}{payload@P}]=1",
        "payload='$(touch M)'; echo x={$,}{payload@P}",
        r#"echo "${unset:-"{$,}(touch M; printf ran)"}""#,
        // A `${a[` that fails to parse, completed by a member (a fuzz finding).
        "echo ${x%?{${a[,}{:(]?,]}%}@~",
    ] {
        let error = inspect_shell(source).expect_err("brace reassembly must fail closed");
        assert!(
            error.message().contains("brace expansion"),
            "`{source}`: {error}"
        );
    }
}

/// Brush does not brace-expand the value of a scalar assignment, a
/// here-string or a here-document body, operands included, so these stay
/// approved. `tests/brush_real.rs` runs the first and second in Brush.
#[test]
fn words_that_brush_does_not_brace_expand_are_admitted() {
    for source in [
        r#"payload='$(touch M)'; x=${{payload@P,y}}; echo "$x""#,
        "payload='$(touch M)'; read -r v <<< {$,}{payload@P}",
        "out=${TMPDIR:-/tmp}/x.{log,err}",
        r#"x="${unset:-"{$,}(touch M)"}""#,
        "cat <<EOF\n${unset:-\"{$,}(touch M)\"}\nEOF\n",
    ] {
        inspect_shell(source).unwrap_or_else(|error| panic!("`{source}`: {error}"));
    }
}

/// Text, quoted text and plain variable reads are copied whole into every
/// result, so these stay approved.
#[test]
fn brace_expansion_beside_plain_reads_is_admitted() {
    for word in [
        r#""$dir"/{a,b}"#,
        r#""$f"{,.bak}"#,
        "$HOME/{a,b}",
        "${HOME}/{a,b}",
        "$x{a,b}",
        r"{a,b}$'\n'",
        r#""$v".{a,b}"#,
        "src/{lib,main}.rs",
        "file{1..3}.txt",
    ] {
        inspect_shell(&format!("echo {word}")).unwrap_or_else(|error| panic!("`{word}`: {error}"));
    }
}

/// What the rule costs: the realistic commands, approved before this fix,
/// that it refuses among 48 surveyed.
#[test]
fn brace_expansion_beside_a_runtime_value_is_refused() {
    for source in [
        r#"mv "${file%.*}".{txt,md}"#,
        r#"echo "${XDG_CONFIG_HOME:-$HOME/.config}"/app/{a,b}"#,
        r#"cp -r "$(git rev-parse --show-toplevel)"/{a,b} /tmp/x"#,
    ] {
        let error = inspect_shell(source).expect_err("a runtime value beside braces");
        assert!(
            error.message().contains("assign the"),
            "`{source}`: {error}"
        );
    }
}

/// One million random words through the whole inspector. For each word it
/// admits as a single argument, expand the braces as Brush does
/// (brush-ocap-core 0.6.0-rc.1 `expansion.rs`) and parse each non-empty
/// result again; a construct the source did not hold is a bypass. Run with
/// `cargo test -p agent-bridle-tool-shell --all-features --lib
/// brace_reassembly_fuzz -- --ignored --nocapture`.
#[test]
#[ignore = "one million words; about 40 seconds in a debug build"]
fn brace_reassembly_fuzz() {
    const SEED: u64 = 0x9E37_79B9_7F4A_7C15;
    const ITERATIONS: u64 = 1_000_000;
    const ALPHABET: &[&str] = &[
        "$", "$", "$", "{", "{", "{", "}", "}", "}", ",", ",", ",", "(", ")", "[", "]", "@P", "x",
        "y", "\"", "'", "`", "\\", "!", ":", "-", "..", "1", "2", " ", "#", "%", "/", "=", "+",
        "?", "*", "~", "$(", "${", "$[", "$((", "))", ":-", "a", "\n", "$'", "$\"", "${x}", "$x",
        "${x:-", "${x%", "${x/", "${!", "@", "${a[", "${x:", "]}", ":(", "^", "<(", ">(",
    ];
    let mut state = SEED;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let (mut one_word, mut admitted, mut checked, mut process_tokens) = (0, 0, 0, 0);
    let mut bypasses = Vec::new();
    for _ in 0..ITERATIONS {
        let shape = next() % 3;
        let mut run = |max: u64| -> String {
            (0..next() % (max + 1))
                .map(|_| ALPHABET[usize::try_from(next()).unwrap() % ALPHABET.len()])
                .collect()
        };
        let word = match shape {
            0 => run(14),
            1 => format!("{}{{{},{}}}{}", run(5), run(4), run(4), run(5)),
            _ => format!(
                "{}{{{},{}}}{}{{{},{}}}{}",
                run(3),
                run(3),
                run(3),
                run(3),
                run(3),
                run(3),
                run(3)
            ),
        };
        let Ok(inspection) = inspect_shell(&format!("echo {word}")) else {
            continue;
        };
        if inspection.commands.len() != 1 || inspection.commands[0].argv != ["echo", word.as_str()]
        {
            continue;
        }
        one_word += 1;
        let Some(results) = brush_brace_expansion(&word) else {
            continue;
        };
        admitted += 1;
        process_tokens += u64::from(word.contains("<(") || word.contains(">("));
        let Some(before) = construct_sources(&word) else {
            continue;
        };
        // A result that does not parse fails its expansion and runs nothing.
        for (result, after) in results
            .iter()
            .filter_map(|result| Some((result, construct_sources(result)?)))
        {
            checked += 1;
            let novel: Vec<_> = after.iter().filter(|text| !before.contains(text)).collect();
            if !novel.is_empty() {
                bypasses.push(format!("{word:?} -> {result:?}: {novel:?}"));
            }
        }
    }
    eprintln!(
        "brace fuzz: seed {SEED:#x}, {ITERATIONS} words, {one_word} admitted as one word, \
         {admitted} with a brace expression ({process_tokens} holding `<(` or `>(`), \
         {checked} results reparsed, {} bypasses",
        bypasses.len()
    );
    assert!(bypasses.is_empty(), "{}", bypasses.join("\n"));
}

/// The words Brush parses after brace-expanding `word`, or `None` when the
/// word has no brace expression or expands past the fuzz's size bounds.
fn brush_brace_expansion(word: &str) -> Option<Vec<String>> {
    let parsed =
        std::panic::catch_unwind(|| word::parse_brace_expansions(word, &ParserOptions::default()));
    let pieces = parsed.ok()?.ok()??;
    if !pieces
        .iter()
        .any(|piece| matches!(piece, word::BraceExpressionOrText::Expr(_)))
    {
        return None;
    }
    // Brush drops an empty result.
    let mut results = expand_braces(&pieces)?;
    results.retain(|result| !result.is_empty());
    Some(results)
}

/// The cartesian product Brush forms, bounded to 256 results and sequences
/// of 16 members.
fn expand_braces(pieces: &[word::BraceExpressionOrText]) -> Option<Vec<String>> {
    use word::{BraceExpressionMember, BraceExpressionOrText};
    let mut results = vec![String::new()];
    for piece in pieces {
        let options = match piece {
            BraceExpressionOrText::Text(text) => vec![text.clone()],
            BraceExpressionOrText::Expr(members) => {
                let mut options = Vec::new();
                for member in members {
                    match member {
                        BraceExpressionMember::NumberSequence {
                            start,
                            end,
                            increment,
                            zero_padded_width,
                        } => {
                            let step = increment.unsigned_abs().max(1);
                            if start.abs_diff(*end) / step > 16 {
                                return None;
                            }
                            let step = i64::try_from(step).ok()?;
                            let up = start <= end;
                            let mut value = Some(*start);
                            while let Some(current) =
                                value.filter(|v| if up { v <= end } else { v >= end })
                            {
                                options.push(match zero_padded_width {
                                    Some(width) => format!("{current:0width$}"),
                                    None => current.to_string(),
                                });
                                value = if up {
                                    current.checked_add(step)
                                } else {
                                    current.checked_sub(step)
                                };
                            }
                        }
                        BraceExpressionMember::CharSequence {
                            start,
                            end,
                            increment,
                        } => {
                            let step = u32::try_from(increment.unsigned_abs().max(1)).ok()?;
                            let (first, last) = (u32::from(*start), u32::from(*end));
                            let up = first <= last;
                            let mut value = Some(first);
                            while let Some(current) =
                                value.filter(|v| if up { *v <= last } else { *v >= last })
                            {
                                options.push(char::from_u32(current)?.to_string());
                                value = if up {
                                    current.checked_add(step)
                                } else {
                                    current.checked_sub(step)
                                };
                            }
                        }
                        BraceExpressionMember::Child(child) => {
                            options.extend(expand_braces(child)?)
                        }
                    }
                }
                options
            }
        };
        results = results
            .iter()
            .flat_map(|prefix| {
                options
                    .iter()
                    .map(move |option| format!("{prefix}{option}"))
            })
            .collect();
        if results.len() > 256 {
            return None;
        }
    }
    Some(results)
}

/// Source text of every piece in `text` that is not plain text, quoted text
/// or a plain variable read, or `None` when `text` does not parse.
fn construct_sources(text: &str) -> Option<Vec<String>> {
    fn walk(text: &str, pieces: &[WordPieceWithSource], out: &mut Vec<String>) {
        for piece in pieces {
            match &piece.piece {
                WordPiece::Text(_)
                | WordPiece::SingleQuotedText(_)
                | WordPiece::AnsiCQuotedText(_)
                | WordPiece::EscapeSequence(_)
                | WordPiece::TildeExpansion(_)
                | WordPiece::ParameterExpansion(ParameterExpr::Parameter {
                    parameter:
                        Parameter::Named(_) | Parameter::Positional(_) | Parameter::Special(_),
                    indirect: false,
                }) => {}
                WordPiece::DoubleQuotedSequence(nested)
                | WordPiece::GettextDoubleQuotedSequence(nested) => walk(text, nested, out),
                _ => out.push(text[piece.start_index..piece.end_index].to_string()),
            }
        }
    }
    let pieces = word::parse(text, &ParserOptions::default()).ok()?;
    let mut out = Vec::new();
    walk(text, &pieces, &mut out);
    Some(out)
}
