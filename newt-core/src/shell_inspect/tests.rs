use super::*;

/// #3761: diff3 invokes a native helper that never crosses the Brush
/// interceptor. Project the literal helper before any redirect opens.
#[test]
fn diff3_preflights_its_child_without_treating_data_as_commands() {
    for (line, expected) in [
        (
            "diff3 -m -E left base right > out; echo done",
            vec!["diff3", "diff"],
        ),
        (
            "/usr/bin/diff3 left base right",
            vec!["/usr/bin/diff3", "diff"],
        ),
        (
            "diff3 --diff-program='/bin/special' a b c",
            vec!["diff3", "/bin/special"],
        ),
        ("diff3 --diff-program custom a b c", vec!["diff3", "custom"]),
        ("diff3 -L --diff-program a b c", vec!["diff3", "diff"]),
        ("diff3 -- --diff-program=x b c", vec!["diff3", "diff"]),
        ("echo 'diff3 a b c'", vec![]),
        ("diff3 --help", vec![]),
        ("diff3 --version", vec![]),
        ("diff3 --diff-program=$TOOL a b c", vec![]),
        ("diff3 --diff-program", vec![]),
        ("diff3 --diff-program= a b c", vec![]),
    ] {
        assert_eq!(known_delegated_programs(line), expected, "{line}");
    }
}

/// newt's permission diagnostics walk a model-proposed command with the
/// parser after `inspect_shell` refuses it. Before this fix that walk parsed
/// outside `contain_parser`, so these sources panicked the caller.
#[test]
fn known_delegated_programs_contains_parser_panics() {
    for source in [
        "{1..2..99999999999999999999}",
        "<<E$(($(( ))\nE\n)\n",
        "\"$(3<<EOF$(\t $[)])\n",
        "${x:-$(<<E)\nE\n",
    ] {
        assert!(known_delegated_programs(source).is_empty(), "{source:?}");
    }
    // One refused stage must not hide another stage's delegation.
    assert_eq!(
        known_delegated_programs("echo $x{1..2..99999999999999999999} | xargs wc"),
        ["xargs", "wc"]
    );
}

/// Approval diagnostics still name the literal child after Unicode.
/// Recovering the stage for display never makes the pipeline admissible.
#[test]
fn utf8_diagnostics_preserve_the_refusal_and_name_the_child() {
    let source = "printf 'café' | xargs wc -l";
    assert!(inspect_shell(source).is_err());
    assert_eq!(known_delegated_programs(source), ["xargs", "wc"]);
}

#[test]
fn descendant_exec_3276_recognizes_literals_without_inventing_children() {
    for (source, expected) in [
        ("printf file | xargs wc -l", vec!["xargs", "wc"]),
        (
            "printf file | '/usr/bin/xargs' -0 -r -- 'wc' -l",
            vec!["/usr/bin/xargs", "wc"],
        ),
        (
            "find . -exec wc -l {} +; xargs wc -l",
            vec!["find", "wc", "xargs", "wc"],
        ),
    ] {
        assert_eq!(known_delegated_programs(source), expected, "{source}");
    }
    for source in [
        "echo 'xargs wc -l'",
        "cat <<'EOF'\nxargs wc -l\nEOF",
        "python3 -c 'print(\"xargs wc\")'",
        "xargs -I {} {}",
        "xargs -n 1 wc -l",
        "xargs \"$PROGRAM\"",
    ] {
        assert!(known_delegated_programs(source).is_empty(), "{source}");
    }
    assert!(inspect_shell("xargs wc -l").is_err());
}

const COMPOUND_EXAMPLE: &str =
    r#"ls -1 $(find . -name "*.rs" -type f -exec wc -l {} + 2>/dev/null | sort -nr | head -10)"#;

#[test]
fn runtime_expanding_program_words_are_not_static() {
    assert!(inspect_shell("env").is_err());
    for word in [
        "@(a|b)", "+(x)", "!(x)", "?(x)", "*(x)", "{a}{b,c}", "a=(b c)",
    ] {
        let program = inspect_shell(word);
        assert!(
            program.is_err()
                || program
                    .unwrap()
                    .commands
                    .iter()
                    .all(|cmd| cmd.program.is_none()),
            "runtime-dependent program: {word}"
        );
        assert!(
            inspect_shell(&format!("find . -exec {word} \\;")).is_err(),
            "{word}"
        );
        assert!(
            inspect_shell(&format!("printf {word} literal")).is_err(),
            "{word}"
        );
    }
}

#[test]
fn timeout_refuses_option_like_descendant_programs() {
    let mut accepted = Vec::new();
    for program in [
        "-",
        "--",
        "-v",
        "--foreground",
        "-k",
        "--signal=TERM",
        "--unknown",
        "'-v'",
        r"\-v",
        r"\--",
        "'--'",
        r#""--""#,
    ] {
        let source = format!("timeout 5 {program} sh -c true");
        if inspect_shell(&source).is_ok() {
            accepted.push(source);
        }
    }
    assert!(accepted.is_empty(), "incorrectly projected: {accepted:?}");
    let inspected = inspect_shell("timeout -- 5 git status").unwrap();
    assert_eq!(inspected.commands[0].descendant_execs[0].program, "git");
}

#[test]
fn timeout_refuses_options_outside_gnu_reference_subset() {
    let mut accepted = Vec::new();
    for options in [
        "-f",
        "-p",
        "-fp",
        "-sTERM",
        "-k1",
        "--sig=TERM",
        "--help",
        "--version",
    ] {
        let source = format!("timeout {options} 5 git status");
        if inspect_shell(&source).is_ok() {
            accepted.push(source);
        }
    }
    assert!(accepted.is_empty(), "incorrectly projected: {accepted:?}");
}

#[test]
fn timeout_warns_when_its_process_group_can_outlive_tool_cancellation() {
    for options in ["", "--preserve-status -v", "--signal=TERM --"] {
        let inspected = inspect_shell(&format!("timeout {options} 5 git status")).unwrap();
        let child = &inspected.commands[0].descendant_execs[0];
        assert!(
            child.reason.contains("own process group"),
            "{}",
            child.reason
        );
        assert!(child
            .reason
            .contains("outlive the tool's timeout or cancellation"));
        assert!(inspected.warnings.contains(&child.reason));
    }
    let inspected = inspect_shell("timeout '--foreground' 5 git status").unwrap();
    assert!(inspected
        .warnings
        .iter()
        .all(|warning| !warning.contains("own process group")));
    assert!(inspected.commands[0].descendant_execs[0]
        .reason
        .contains("cannot independently intercept"));
}

const DYNAMIC_DESCENDANT_WORDS: &[&str] = &[
    "/usr/bin/@(env)",
    "/usr/bin/@(timeout)",
    "@(sh|env)",
    "+(sh)",
    "!(sh)",
    "?(sh)",
    "*(sh)",
    "a@(b)",
    "!()",
    "{x}{printf,}",
    "{}{1..2}",
    "'{a}'{b,c}",
    "x{a}{,}",
    "{a}{b,c}{d}",
    "a=(b c)",
];

#[test]
fn timeout_refuses_runtime_expanding_descendants() {
    let accepted: Vec<_> = DYNAMIC_DESCENDANT_WORDS
        .iter()
        .map(|program| format!("timeout 5 {program} sh -c true"))
        .filter(|source| inspect_shell(source).is_ok())
        .collect();
    assert!(accepted.is_empty(), "incorrectly projected: {accepted:?}");
}

#[test]
fn find_refuses_runtime_expanding_descendants() {
    let accepted: Vec<_> = DYNAMIC_DESCENDANT_WORDS
        .iter()
        .map(|program| format!(r"find . -exec {program} 5 sh -c true \;"))
        .filter(|source| inspect_shell(source).is_ok())
        .collect();
    assert!(accepted.is_empty(), "incorrectly projected: {accepted:?}");
}

#[test]
fn timeout_projects_a_literal_descendant_without_rewriting_source() {
    for prefix in [
        "timeout 120",
        "'timeout' --foreground --preserve-status --verbose -s TERM -k 2s 0.5m",
        "/usr/bin/timeout --signal=9 --kill-after=1s -- 3h",
    ] {
        let source = format!("printf before; {prefix} 'cargo' check --offline 2>&1 | tail -30");
        let inspected = inspect_shell(&source).unwrap();
        assert_eq!(inspected.source, source);
        let wrapper = &inspected.commands[1];
        assert_eq!(wrapper.descendant_execs.len(), 1);
        let child = &wrapper.descendant_execs[0];
        assert_eq!(child.program, "cargo");
        assert_eq!(child.argv, ["'cargo'", "check", "--offline"]);
        assert!(child.source.contains(prefix));
        assert!(child.source.ends_with("'cargo' check --offline"));
        assert!(child.reason.contains("cannot independently intercept"));
    }
}

#[test]
fn timeout_keeps_unproven_dispatch_out_of_the_inventory() {
    for source in [
        "timeout --unknown 2 cargo check",
        "timeout --help 2 cargo check",
        "timeout --version 2 cargo check",
        "timeout -s \"$SIGNAL\" 2 cargo check",
        "timeout $SECONDS cargo check",
        "timeout 2 \"$PROGRAM\" check",
        "timeout 2 sh -c 'cargo check'",
        "timeout 2 timeout 3 cargo check",
        "timeout NaN cargo check",
        "timeout -1 cargo check",
        "timeout 2",
    ] {
        assert!(inspect_shell(source).is_err(), "{source}");
    }
}

#[test]
fn timeout_retains_find_delegation_and_nested_argument_constructs() {
    let source = "timeout 2 find . -exec git commit -m message \\;";
    let inspected = inspect_shell(source).unwrap();
    let children = &inspected.commands[0].descendant_execs;
    assert_eq!(children.len(), 2);
    assert_eq!(children[0].program, "find");
    assert_eq!(children[1].program, "git");
    let inspected = inspect_shell("timeout 2 cargo check --package \"$(printf package)\"").unwrap();
    assert_eq!(inspected.constructs.len(), 1);
    assert_eq!(inspected.commands[0].descendant_execs[0].program, "cargo");
}

#[test]
fn find_cannot_hide_an_unprojected_timeout_descendant() {
    for source in [
        "find . -exec timeout 2 git commit -m delegated \\;",
        "timeout 3 find . -exec timeout 2 git commit -m delegated \\;",
        "git commit -m direct; find . -exec timeout 2 git commit -m delegated \\;",
    ] {
        assert!(inspect_shell(source).is_err(), "{source}");
    }
}

#[test]
fn timeout_option_operands_and_duration_boundaries_are_checked() {
    for options in [
        "--foreground --preserve-status -v --signal TERM --kill-after 0.25s -- 0",
        "-s 9 -k 0.1m 1d",
        "--signal=KILL --kill-after=2h 1e2s",
        "-- .5m",
        "+1E-2s",
        "1.d",
    ] {
        let source = format!("timeout {options} git status --short");
        let inspected = inspect_shell(&source).unwrap();
        assert_eq!(inspected.source, source);
        assert_eq!(inspected.commands[0].descendant_execs[0].program, "git");
    }
    for tail in [
        "-s",
        "-k",
        "--signal",
        "--kill-after",
        "--",
        "-- 2",
        "--signal= 2 git",
        "-s 'TERM!' 2 git",
        "--kill-after= 2 git",
        "-k -1 2 git",
        "-k NaN 2 git",
        "-k inf 2 git",
        "--kill-after=1e999 2 git",
        "-k \"$SECONDS\" 2 git",
        "-s $(printf TERM) 2 git",
        "-sTERM 2 git",
        "--unknown=2 2 git",
        "inf git",
        "1e999 git",
        "-0.1 git",
        "1ms git",
        "1d2h git",
        "0x1p0 git",
        "1_0 git",
        "'' git",
        "2 ''",
        "2 env git status",
        "2 /usr/bin/timeout 1 git status",
    ] {
        assert!(inspect_shell(&format!("timeout {tail}")).is_err(), "{tail}");
    }
}

#[test]
fn timeout_find_inventory_preserves_spelling_and_direct_command_identity() {
    let source = r"C:/Tools/TIMEOUT.EXE 2 find . -execdir 'git' status {} +";
    let inspected = inspect_shell(source).unwrap();
    assert_eq!(inspected.source, source);
    assert_eq!(inspected.commands.len(), 1);
    let wrapper = &inspected.commands[0];
    assert_eq!(wrapper.source, source);
    assert_eq!(wrapper.program.as_deref(), Some("C:/Tools/TIMEOUT.EXE"));
    assert_eq!(wrapper.descendant_execs[0].program, "find");
    assert_eq!(wrapper.descendant_execs[1].program, "git");
    assert_eq!(
        wrapper.descendant_execs[1].source,
        "-execdir 'git' status {} +"
    );
    for source in [
        r"find . -ok C:/Tools/TIMEOUT.EXE 2 git status \;",
        r"timeout 2 find . -okdir timeout 1 git status \;",
    ] {
        assert!(inspect_shell(source).is_err(), "{source}");
    }
}

#[test]
fn heredoc_quoted_body_is_inline_data_without_executable_words() {
    let body = "literal $(touch never) `touch neither` 'unmatched\n";
    let source = format!("cat <<'EOF'\n{body}EOF\n");
    let inspected = inspect_shell(&source).expect("quoted heredoc inspection");
    assert_eq!(inspected.commands.len(), 1);
    assert_eq!(inspected.commands[0].program.as_deref(), Some("cat"));
    assert_eq!(
        inspected.commands[0].redirects,
        vec![InspectedRedirect {
            fd: None,
            operation: RedirectOperation::LiteralHereDocument,
            target: body.to_owned(),
        }]
    );
    assert!(inspected.constructs.is_empty());
}

#[test]
fn heredoc_unquoted_body_inspects_expansion_with_literal_quotes() {
    let source = "cat <<EOF\n'$(printf nested)' `printf backquoted`\nEOF\n";
    let inspected = inspect_shell(source).expect("expanding heredoc inspection");
    assert_eq!(inspected.constructs.len(), 2);
    assert_eq!(
        inspected.constructs[0].kind,
        ShellConstructKind::CommandSubstitution
    );
    assert_eq!(
        inspected.constructs[1].kind,
        ShellConstructKind::BackquoteSubstitution
    );
    for construct in &inspected.constructs {
        assert_eq!(
            construct.inspection.as_ref().unwrap().commands[0]
                .program
                .as_deref(),
            Some("printf")
        );
        // A body's substitution output is not field-split or globbed.
        assert!(construct.quoted, "{construct:?}");
    }
    assert_eq!(
        inspected.commands[0].redirects[0].operation,
        RedirectOperation::HereDocument
    );
}

#[test]
fn heredoc_nested_in_commit_preserves_complete_inspection() {
    let source = "git branch --show-current && git commit -m \"$(cat <<'EOF'\nsubject\n\nbody\nEOF\n)\" 2>&1 | tail -5";
    let inspected = inspect_shell(source).expect("compound heredoc inspection");
    assert_eq!(
        inspected
            .commands
            .iter()
            .map(|command| command.program.as_deref())
            .collect::<Vec<_>>(),
        vec![Some("git"), Some("git"), Some("tail")]
    );
    let nested = inspected.constructs[0].inspection.as_ref().unwrap();
    assert_eq!(nested.commands[0].program.as_deref(), Some("cat"));
    assert_eq!(nested.commands[0].redirects[0].target, "subject\n\nbody\n");

    for source in [
        "cat <<EOF\n$(if)\nEOF\n",
        "cat <<EOF\n$(printf -v target value)\nEOF\n",
        "cat <<EOF\n${value@P}\nEOF\n",
    ] {
        assert!(
            inspect_shell(source).is_err(),
            "must retain nested refusal: {source}"
        );
    }
}

#[test]
fn heredoc_operation_records_whether_the_body_expands() {
    for (source, operation) in [
        (
            "cat <<'EOF'\n$TOKEN\nEOF\n",
            RedirectOperation::LiteralHereDocument,
        ),
        (
            "cat <<\"EOF\"\n$TOKEN\nEOF\n",
            RedirectOperation::LiteralHereDocument,
        ),
        (
            "cat <<\\EOF\n$TOKEN\nEOF\n",
            RedirectOperation::LiteralHereDocument,
        ),
        ("cat <<EOF\n$TOKEN\nEOF\n", RedirectOperation::HereDocument),
        (
            "cat <<-EOF\n\t$TOKEN\n\tEOF\n",
            RedirectOperation::HereDocument,
        ),
    ] {
        let inspected = inspect_shell(source).expect(source);
        let redirect = &inspected.commands[0].redirects[0];
        assert_eq!(redirect.operation, operation, "{source:?}");
        assert_eq!(redirect.target, "$TOKEN\n", "{source:?}");
    }
}

/// Keep the plain-word restriction across parser upgrades, including
/// cases where the current engines agree on the body boundary.
#[test]
fn heredoc_delimiters_that_are_not_plain_words_fail_closed() {
    for source in [
        // Mixed quotes, escapes and tab stripping.
        "cat <<\"a'b\"\na'b\nprintf hidden\nab\n",
        "cat <<\"a\\b\"\na\\b\nprintf hidden\nab\n",
        "cat <<'a\\b'\na\\b\nprintf hidden\nab\n",
        "cat <<'a\"b'\na\"b\nprintf hidden\nab\n",
        "cat <<-\"a'b\"\n\ta'b\n\tprintf hidden\n\tab\n",
        // Dollar-prefixed quotes.
        "cat <<$'EOF'\nEOF\nprintf hidden\n$EOF\n",
        "cat <<$\"EOF\"\nEOF\nprintf hidden\n$EOF\n",
        // Parameter, arithmetic and command syntax in the tag.
        "cat <<\"${EOF}\"\n${EOF}\nprintf hidden\nEOF\n",
        "cat <<'EOF'${x}\nEOF${x}\nprintf hidden\nx\n",
        "cat <<\"$((1))\"\n$((1))\nprintf hidden\n1\n",
        "cat <<${EOF}\n${EOF}\nprintf hidden\nEOF\n",
        "cat <<\"$(EOF)\"\n$(EOF)\nprintf hidden\nEOF\n",
        // Quotes nested inside a parameter expression.
        "cat <<${x:-\"y\"}\n$(printf hidden)\nx:-y\n",
        // Leading carriage returns and form feeds.
        "cat <<\r'EOF'\n\rEOF\nprintf hidden\nEOF\n",
        "cat <<\x0c'EOF'\n\x0cEOF\nprintf hidden\nEOF\n",
        "cat <<-\r'EOF'\n\rEOF\nprintf hidden\nEOF\n",
        "cat <<\rEOF\n\rEOF\nprintf hidden\nEOF\n",
        // Delimiter-like tokens inside other words.
        "cat <<\"${<<'EOF' }\"\n${<<'EOF' }\nprintf hidden\nEOF\n",
        "cat <<\"${<<'EOF' ; echo }\"\n${<<'EOF' ; echo }\nprintf hidden\nEOF\n",
        "cat <<\"${<<'EOF' |echo }\"\n${<<'EOF' |echo }\nprintf hidden\nEOF\n",
        // Include a nested body after multibyte text.
        "cat <<\"$(<<'EOF')\"\n$(<<'EOF')\nprintf hidden\nEOF\n",
        "echo $(cat <<'EOF')\nprintf hidden\nEOF\n",
        "echo `echo 😀 é$(cat <<'EOF')\nprintf hidden\nEOF\n`",
        // Only bash: dash stops at the bad substitution.
        "x=\"${<<'EOF' }\" cat\n${<<'EOF' }\nprintf hidden\nEOF\n",
        // After `; for` or `; y=(` the word that holds the tag becomes a
        // for-loop name or an array element, which the parse tree keeps
        // without a span. bash and dash run the line in both.
        "cat <<\"${<<'EOF' ; for }\"\n${<<'EOF' ; for }\nprintf hidden; cat <<'Z'\nEOF\ndo true; done\nZ\n",
        "cat <<\"${<<'EOF' ; y=( }\"\n${<<'EOF' ; y=( }\nprintf hidden; cat <<'Z'\nEOF\n)\nZ\n",
    ] {
        let error = inspect_shell(source).expect_err(source);
        assert!(
            error
                .to_string()
                .contains("is not a plain word, the only delimiter the inspector accepts")
                || error.message().contains("unterminated here document")
                || error.message().contains("here-document operator in unparsed parameter text"),
            "{source:?}: {error}"
        );
    }
    for source in [
        "cat <<EOF\nbody\nEOF\n",
        "cat << 'EOF'\nbody\nEOF\n",
        "cat <<\t\"EOF\"\nbody\nEOF\n",
        "cat <<\\EOF\nbody\nEOF\n",
        "cat <<-END_2.x-y\n\tbody\n\tEND_2.x-y\n",
        "cat 3<<EOF\nbody\nEOF\n",
        "cat <<EOF;\nbody\nEOF\n",
    ] {
        let inspected = inspect_shell(source).expect(source);
        assert_eq!(inspected.commands.len(), 1, "{source:?}");
    }
}

/// No known source is refused by these three checks alone, so they are
/// pinned directly: the text at the tag's span must be Brush's tag, follow
/// `<<` or `<<-`, and end its word. A tag split from its word lies inside
/// that word, which `refuse_untiled_tokens` refuses first, and a
/// backslash-newline in or before the tag also fails the character check.
#[test]
fn plain_tag_is_brushs_tag_and_ends_its_word() {
    let tag = |value: &str, start: usize, end: usize| {
        let at = |index| {
            std::sync::Arc::new(brush_parser::SourcePosition {
                byte_offset: index,
                line: 1,
                column: index + 1,
            })
        };
        Word {
            value: value.to_string(),
            loc: Some(brush_parser::SourceSpan {
                start: at(start),
                end: at(end),
            }),
        }
    };
    let source = "cat <<EOF\nbody\nEOF\n";
    assert!(is_plain_here_document_tag(&tag("EOF", 6, 9), source));
    assert!(!is_plain_here_document_tag(&tag("EOX", 6, 9), source));
    assert!(!is_plain_here_document_tag(&tag("EOF", 15, 18), source));
    assert!(!is_plain_here_document_tag(&tag("EO", 6, 8), source));
}

/// A refusal quotes the delimiter, or the word that holds it, as written
/// except for the characters `escape_debug` escapes, other than quotes and
/// backslashes: a raw carriage return lets the rest of the message
/// overwrite its start, a backslash-newline splits it over two lines, and a
/// right-to-left override reorders the rest of the line on display.
#[test]
fn heredoc_refusals_escape_the_text_they_quote() {
    for (source, quoted) in [
        ("cat <<\r'EOF'\n\rEOF\nprintf hidden\nEOF\n", r"`\r'EOF'`"),
        ("cat <<E\\\nOF\nbody\nEOF\n", r"`E\\nOF`"),
        (
            "cat <<\"${<<'EOF' \r}\"\n${<<'EOF' \r}\nprintf hidden\nEOF\n",
            r#"`"${<<'EOF' \r}"`"#,
        ),
        // A plain quoted delimiter is quoted exactly as written.
        ("cat <<\"a'b\"\na'b\nprintf hidden\nab\n", r#"`"a'b"`"#),
        (
            "cat <<\"a\u{202e}b\"\nbody\na\u{202e}b\n",
            r#"`"a\u{202e}b"`"#,
        ),
    ] {
        let error = inspect_shell(source).expect_err(source).to_string();
        assert!(error.contains(quoted), "{error:?}");
        let as_is = |c: char| matches!(c, '\'' | '"' | '\\') || c.escape_debug().eq([c]);
        assert!(error.chars().all(as_is), "{error:?}");
    }
}

/// Every refusal is escaped where it is built, so shell text quoted at any
/// site reaches the operator escaped. This site quoted it raw before.
#[test]
fn refusals_escape_shell_text_where_they_are_built() {
    let error = inspect_shell("\"$x\u{202e}\n\" a").expect_err("dynamic name");
    let error = error.to_string();
    assert!(error.contains(r#"`"$x\u{202e}\n"`"#), "{error:?}");
    assert!(!error.contains(['\u{202e}', '\n']), "{error:?}");
}

/// Warnings and descendant reasons are escaped where they leave the
/// inspector, as refusals are. These sites quoted the text raw before.
#[test]
fn warnings_escape_shell_text_where_they_leave_the_inspector() {
    let substitution = inspect_shell("echo \"$(\nprintf '\u{202e}'\n)\"").unwrap();
    let warnings = &substitution.warnings;
    assert!(
        warnings[0].contains(r"`$(\nprintf '\u{202e}'\n)`"),
        "{warnings:?}"
    );
    let timeout = inspect_shell("timeout 5 'git\u{202e}\n' status").unwrap();
    let reason = &timeout.commands[0].descendant_execs[0].reason;
    assert!(reason.contains(r"`git\u{202e}\n`"), "{reason:?}");
    assert!(timeout.warnings.contains(reason));
    for text in warnings.iter().chain(&timeout.warnings) {
        assert!(!text.contains(['\u{202e}', '\n']), "{text:?}");
    }
}

/// While a here-document is pending, Brush's tokenizer reads a later `$(…)`
/// or `${…}` on the operator's line apart from POSIX shells: it moves the
/// tokens inside out to the outer command, or starts the body at a newline
/// inside it. Without these checks the inspector accepts each source and
/// does not report `printf`, which bash, dash and busybox run, except where
/// a comment says otherwise.
#[test]
fn heredoc_state_crossing_a_construct_fails_closed() {
    let inside = "but Brush reads it as a token of its own";
    let outside = "lies outside every token Brush reads";
    for (source, refusal) in [
        // The tokens inside become words of the outer command.
        ("cat <<EOF; echo \"$(printf hidden)\"\nbody\nEOF\n", inside),
        ("cat <<'EOF' && echo $(printf hidden)\nbody\nEOF\n", inside),
        // The first runs it into a file name. In the second Brush passes
        // `1` and `$(())` where POSIX shells pass `1`: a wrong argv.
        ("cat <<EOF >\"$(printf hidden)\"\nbody\nEOF\n", inside),
        ("cat <<EOF $((1))\nbody\nEOF\n", inside),
        // The body starts inside the substitution.
        ("cat <<EOF $(true\nprintf hidden\nEOF\n)\n", outside),
        // The same inside an outer substitution: the first at depth 0, the
        // others only as written, where the inspector's rendering of the
        // body hides the move.
        (
            "echo $(cat <<EOF; echo \"$(printf hidden)\"\nbody\nEOF\n)\n",
            outside,
        ),
        (
            "x=$(cat <<EOF $(true\nprintf hidden\nEOF\n)\nbody\nEOF\n)\n",
            outside,
        ),
        (
            "echo \"$(cat <<EOF $(true\nprintf hidden\nEOF\n)\nbody\nEOF\n)\"\n",
            outside,
        ),
        // In a backquote body and in an expanding body, at depth 1.
        ("echo `cat <<EOF $(printf hidden)\nbody\nEOF\n`\n", inside),
        (
            "cat <<X\n$(cat <<EOF $(printf hidden)\nbody\nEOF\n)\nX\n",
            inside,
        ),
        // Brush's tokenizer cannot find this substitution's end, so its
        // word parser reads the `$(` as text.
        (
            "cat <<X\n$(printf hidden <<EOF $(\ntrue\n)\nbody\nEOF\n)\nX\n",
            "Brush reads a `$(` as text",
        ),
    ] {
        let error = inspect_shell(source).expect_err(source).to_string();
        assert!(
            error.contains(refusal)
                || error.contains("while a here-document is pending")
                || error.contains("unterminated here document"),
            "{source:?}: {error}"
        );
    }
    for source in [
        // A substitution before the operator or on a later line.
        "echo $(printf a) && cat <<EOF\nbody\nEOF\n",
        "cat <<EOF\nbody\nEOF\necho $(printf a)\n",
        "git commit -m \"$(cat <<'EOF'\nsubject\n\nbody\nEOF\n)\"\n",
        // A body is data, not a word: this one does not parse as a word.
        "cat <<'EOF'\ndon't run $(this)\nEOF\n",
        // Text outside every token: a comment, and a line continuation
        // whose newline starts the next token.
        "x=$(\n  echo a # c\n  echo b\n)\n",
        "echo a # c",
        "echo a \\\n b\n",
    ] {
        inspect_shell(source).expect(source);
    }
}

#[test]
fn expanding_heredoc_refuses_what_it_cannot_project() {
    for source in [
        // An unmatched backquote does not parse as an expanding body.
        "cat <<EOF\n`printf open\nEOF\n",
        // Brush now folds this line continuation. The inspector must
        // still check the original spelling before the join.
        "cat <<EOF\n$\\\n(printf ran)\nEOF\n",
    ] {
        let error = inspect_shell(source).expect_err(source);
        assert!(
            error
                .to_string()
                .contains("cannot inspect expanding here-document"),
            "{source:?}: {error}"
        );
    }
    for source in [
        "cat <<'EOF'\n`printf open\nEOF\n",
        "cat <<'EOF'\n$\\\n(printf ran)\nEOF\n",
    ] {
        let inspected = inspect_shell(source).expect(source);
        assert_eq!(
            inspected.commands[0].redirects[0].operation,
            RedirectOperation::LiteralHereDocument,
            "{source:?}"
        );
    }
}

#[test]
fn inspects_compound_substitution_pipeline_and_find_descendant() {
    let inspected = inspect_shell(COMPOUND_EXAMPLE).expect("inspection");

    assert_eq!(inspected.source, COMPOUND_EXAMPLE);
    assert_eq!(inspected.schema_version, INSPECTION_SCHEMA_VERSION);
    assert_eq!(inspected.commands.len(), 1);
    assert_eq!(inspected.commands[0].source, COMPOUND_EXAMPLE);
    assert_eq!(inspected.commands[0].program.as_deref(), Some("ls"));
    assert_eq!(
        inspected.commands[0].argv,
        vec![
            "ls",
            "-1",
            r#"$(find . -name "*.rs" -type f -exec wc -l {} + 2>/dev/null | sort -nr | head -10)"#
        ]
    );

    let construct = &inspected.constructs[0];
    assert_eq!(construct.kind, ShellConstructKind::CommandSubstitution);
    assert!(!construct.quoted);
    assert_eq!(
        construct.source,
        r#"$(find . -name "*.rs" -type f -exec wc -l {} + 2>/dev/null | sort -nr | head -10)"#
    );
    let inner = construct.inspection.as_deref().expect("inner inspection");
    assert_eq!(inner.commands.len(), 3);
    assert_eq!(
        inner
            .commands
            .iter()
            .map(|command| command.source.as_str())
            .collect::<Vec<_>>(),
        vec![
            r#"find . -name "*.rs" -type f -exec wc -l {} + 2>/dev/null"#,
            "sort -nr",
            "head -10"
        ]
    );
    assert_eq!(
        inner.commands[0].redirects,
        vec![InspectedRedirect {
            fd: Some(2),
            operation: RedirectOperation::Write,
            target: "/dev/null".to_string(),
        }]
    );
    assert_eq!(inner.commands[0].descendant_execs.len(), 1);
    assert_eq!(inner.commands[0].descendant_execs[0].program, "wc");
    assert_eq!(
        inner.commands[0].descendant_execs[0].argv,
        vec!["wc", "-l", "{}"]
    );
    assert_eq!(
        inner.commands[0].descendant_execs[0].source,
        "-exec wc -l {} +"
    );
    assert!(inner.warnings.iter().any(|warning| {
        warning.contains("find -exec") && warning.contains("cannot independently intercept")
    }));
}

#[test]
fn preserves_nested_quoted_and_multiple_substitutions() {
    let source = r#"echo "$(printf '%s' "$(uname)")" $(pwd)"#;
    let inspected = inspect_shell(source).expect("inspection");

    assert_eq!(inspected.constructs.len(), 2);
    assert!(inspected.constructs[0].quoted);
    assert!(!inspected.constructs[1].quoted);
    let first_inner = inspected.constructs[0]
        .inspection
        .as_deref()
        .expect("first inner");
    assert_eq!(first_inner.constructs.len(), 1);
    assert!(first_inner.constructs[0].quoted);
    assert_eq!(first_inner.constructs[0].source, "$(uname)");
}

#[test]
fn inspects_for_loop_values_before_flattened_body_commands() {
    let source = r#"for f in $(find . -name '*.rs' -type f); do wc -l "$f"; done"#;
    let inspected = inspect_shell(source).expect("inspection");

    assert_eq!(inspected.constructs.len(), 1);
    assert_eq!(
        inspected.constructs[0].kind,
        ShellConstructKind::CommandSubstitution
    );
    let inner = inspected.constructs[0]
        .inspection
        .as_deref()
        .expect("find substitution");
    assert_eq!(inner.commands[0].program.as_deref(), Some("find"));
    assert_eq!(inspected.commands.len(), 1);
    assert_eq!(inspected.commands[0].program.as_deref(), Some("wc"));
    assert_eq!(inspected.commands[0].source, r#"wc -l "$f""#);
    assert!(inspected
        .warnings
        .iter()
        .any(|warning| warning.contains("flattened control-flow projection")));
}

#[test]
fn inspects_for_loop_piped_into_sort_and_head() {
    let source = r#"for f in $(find . -name '*.rs' -type f -not -path '*/target/*' -not -path '*/.git/*'); do wc -l "$f"; done | sort -nr | head -10"#;
    let inspected = inspect_shell(source).expect("inspection");

    assert_eq!(inspected.source, source);
    assert_eq!(inspected.constructs.len(), 1);
    assert_eq!(
        inspected.constructs[0].kind,
        ShellConstructKind::CommandSubstitution
    );
    assert!(!inspected.constructs[0].quoted);
    assert_eq!(
        inspected.constructs[0].body,
        r#"find . -name '*.rs' -type f -not -path '*/target/*' -not -path '*/.git/*'"#
    );
    let find = inspected.constructs[0]
        .inspection
        .as_deref()
        .expect("find substitution");
    assert_eq!(find.commands.len(), 1);
    assert_eq!(find.commands[0].program.as_deref(), Some("find"));
    assert_eq!(
        find.commands[0].argv,
        vec![
            "find",
            ".",
            "-name",
            "'*.rs'",
            "-type",
            "f",
            "-not",
            "-path",
            "'*/target/*'",
            "-not",
            "-path",
            "'*/.git/*'",
        ]
    );

    assert_eq!(
        inspected
            .commands
            .iter()
            .map(|command| command.program.as_deref())
            .collect::<Vec<_>>(),
        vec![Some("wc"), Some("sort"), Some("head")]
    );
    assert_eq!(
        inspected
            .commands
            .iter()
            .map(|command| command.source.as_str())
            .collect::<Vec<_>>(),
        vec![r#"wc -l "$f""#, "sort -nr", "head -10"]
    );
    assert!(inspected
        .warnings
        .iter()
        .any(|warning| warning.contains("flattened control-flow projection")));
}

#[test]
fn reports_backquotes_and_arithmetic_without_evaluating_them() {
    let inspected = inspect_shell(r#"echo "$((1 + 2))" `pwd`"#).expect("inspection");
    assert_eq!(
        inspected
            .constructs
            .iter()
            .map(|construct| (construct.kind, construct.quoted))
            .collect::<Vec<_>>(),
        vec![
            (ShellConstructKind::ArithmeticExpansion, true),
            (ShellConstructKind::BackquoteSubstitution, false),
        ]
    );
    assert!(inspected.constructs[0].inspection.is_none());
    assert!(inspected.constructs[1].inspection.is_some());
}

#[test]
fn accepts_only_state_free_arithmetic_for_complete_preflight() {
    let source = r#"echo "$((1 + 2 * (3 - 4)))" "$((1 ? 2 : 3))" "$((16#ff & 7))" "$[4 + 5]""#;
    let inspected = inspect_shell(source).expect("static arithmetic inspection");

    assert_eq!(inspected.constructs.len(), 4);
    assert!(inspected.constructs.iter().all(|construct| {
        construct.kind == ShellConstructKind::ArithmeticExpansion && construct.inspection.is_none()
    }));
    assert_eq!(inspected.constructs[0].body, "1 + 2 * (3 - 4)");
    assert_eq!(inspected.constructs[1].body, "1 ? 2 : 3");
    assert_eq!(inspected.constructs[2].body, "16#ff & 7");
    assert_eq!(inspected.constructs[3].body, "4 + 5");
}

#[test]
fn non_static_arithmetic_fails_closed_before_brush_dispatch() {
    for source in [
        "echo $((counter))",
        "echo $[counter]",
        "echo $((array[index]))",
        "echo $((counter += 1))",
        "echo $((++counter))",
        "counter=2; echo $((counter + 1))",
        r#"payload='array[$(printf SHOULD_NOT_RUN >&2)0]'; echo "$((payload))""#,
        r#"index='$(printf SHOULD_NOT_RUN >&2)'; echo "$((array[index]))""#,
    ] {
        let error = inspect_shell(source).expect_err("runtime-state arithmetic must fail closed");
        assert!(
            error.message().contains("runtime shell state"),
            "unexpected refusal for `{source}`: {error}"
        );
    }

    for source in [
        "echo $(( $counter + 1 ))",
        "echo $(( ${counter} + 1 ))",
        "echo $(( $(printf 1) + 1 ))",
        "echo $(( `printf 1` + 1 ))",
        "echo $((1 + $((2))))",
    ] {
        assert!(
            inspect_shell(source).is_err(),
            "nested expansion must fail closed: {source}"
        );
    }
}

#[test]
fn parameter_arithmetic_and_runtime_reexpansion_fail_closed() {
    inspect_shell(r#"echo "${array[1 + 2]}" "${value:1 + 2:3}""#)
        .expect("state-free parameter arithmetic");

    for (source, expected_reason) in [
        (
            r#"echo "${array[index]}""#,
            "parameter array subscript depends on runtime shell state",
        ),
        (
            r#"echo "${value:offset:2}""#,
            "parameter substring offset depends on runtime shell state",
        ),
        (
            r#"echo "${value:1:length}""#,
            "parameter substring length depends on runtime shell state",
        ),
        (
            r#"payload='$(printf SHOULD_NOT_RUN >&2)'; echo "${payload@P}""#,
            "prompt-expanding parameter transformation",
        ),
        (
            r#"ref='array[$(printf SHOULD_NOT_RUN >&2)0]'; echo "${!ref}""#,
            "indirect parameter expansion",
        ),
    ] {
        let error = inspect_shell(source)
            .expect_err("runtime-derived parameter evaluation must fail closed");
        assert!(
            error.message().contains(expected_reason),
            "unexpected refusal for `{source}`: {error}"
        );
    }
}

/// Panics unless every `refuse` row is refused for its index and every
/// `approve` row is approved, listing each row that is not.
#[track_caller]
fn assert_index_verdicts(refuse: &[&str], approve: &[&str]) {
    let approved: Vec<_> = refuse
        .iter()
        .filter(|source| {
            !inspect_shell(source)
                .is_err_and(|error| error.message().contains("subscript in an assignment"))
        })
        .collect();
    let refused: Vec<_> = approve
        .iter()
        .filter(|source| inspect_shell(source).is_err())
        .collect();
    assert!(
        approved.is_empty() && refused.is_empty(),
        "not refused for its index: {approved:#?}\nrefused: {refused:#?}"
    );
}

/// Brush expands an assigned element's index as a word, then evaluates
/// the result as arithmetic, which expands it again, braces included.
/// Quotes, a variable or a tilde carry syntax past the first expansion:
/// `~0`, `~+0` and `~-0` become the working directory, whose name can
/// hold `$(…)`. Brush runs the payload in each of the first seven rows,
/// and in the four tilde rows in such a directory; `tests/brush_real.rs`
/// runs rows 1, 3, 4 and 7 and a tilde row. So an index must be static
/// arithmetic, as a `${a[…]}` subscript must, and hold no `~` anywhere:
/// Brush expands only a leading one, but `a[1+~0]=1` is refused too. The
/// last row reads runtime state. Before these fixes the inspector
/// approved every refused row.
#[test]
fn assignment_indexes_must_be_static_arithmetic() {
    assert_index_verdicts(
        &[
            "payload='$(touch M)'; a['{$,}{payload@P}']=1",
            r#"payload='$(touch M)'; a["{\$,}{payload@P}"]=1"#,
            "x='{$,}(touch M)'; a[$x]=1",
            "a['$(touch M)']=1",
            "a['$(touch M)']=1 true",
            "a['$(touch M)']+=1",
            "x='$(touch M)'; a[$x]=1",
            "a[~0]=1",
            "a[~+0]=1",
            "a[~-0]=1",
            "a[~0/1]=1",
            "a[1+~0]=1",
            "a[i]=1",
        ],
        &["a[0]=1", "a[1+2*3]=x", "a[0]+=$x"],
    );
}

/// Brush reads a suffix word shaped like `name[i]=v` as an assignment
/// for its declaration builtins: these five, and `builtin`, which the
/// inspector refuses. Brush decides on the expanded command word, so
/// `\declare` counts. An empty alias would make any suffix an
/// assignment, in Brush and in bash, so `alias` is refused too
/// (`aliases_fail_closed`). Any other command gets the word as a plain
/// argument, as HTTPie's nested JSON and curl's form arrays expect.
/// Brush expands a declared index once and reads it as an integer, but
/// bash evaluates it as arithmetic, even in a quoted `'a[i]=v'` that
/// Brush rejects as a name, so a declared index still gets the check.
#[test]
fn only_declaration_builtins_take_suffix_assignments() {
    assert_index_verdicts(
        &[
            "declare a[$i]=1",
            "typeset a[$i]=1",
            "local a[$i]=1",
            "readonly a[$i]=1",
            "export a[$i]=1",
            "declare a[~0]=1",
            r"\declare a[$i]=1",
            "declare 'a[$(touch M)]=1'",
        ],
        &[
            "declare a[2]=b",
            "declare 'a[2]=b'",
            "echo a[i]=1",
            "http POST example.org/users user[name]=bob",
            "curl -d user[name]=bob -d user[email]=b@example.org https://example.org/u",
        ],
    );
}

/// With `expand_aliases` on, Brush runs an alias's body in place of its
/// name, and the inventory names only the alias. An empty alias leaves
/// no command word, so Brush, like bash, applies a suffix `name[i]=v` as
/// an assignment and expands its index twice. The inspector approved
/// each row, and Brush runs each payload; `tests/brush_real.rs` runs the
/// first. So `alias` is refused, as every function definition is.
#[test]
fn aliases_fail_closed() {
    let approved: Vec<_> = [
        "shopt -s expand_aliases; alias e=; e a['$(touch M)']=1",
        "shopt -s expand_aliases; alias e='touch M'; e",
        "shopt -s expand_aliases; alias echo=; echo a['$(touch M)']=1",
    ]
    .into_iter()
    .filter(|source| {
        !inspect_shell(source).is_err_and(|error| {
            error
                .message()
                .starts_with("`alias` cannot be projected statically")
        })
    })
    .collect();
    assert!(
        approved.is_empty(),
        "not refused for `alias`: {approved:#?}"
    );
}

/// Brush expands a parameter expansion's operand words (a default, an
/// alternative, an error message, a pattern, a replacement), so an
/// expansion nested in one must fail the same checks as one at the top
/// level. Before this check, every refused row below inspected cleanly.
#[test]
fn parameter_operands_get_the_top_level_checks() {
    for (source, expected_reason) in [
        ("echo ${unset:-${payload@P}}", "prompt-expanding"),
        (r#"echo "${unset:-${payload@P}}""#, "prompt-expanding"),
        ("echo ${unset:=${payload@P}}", "prompt-expanding"),
        ("echo ${unset:?${payload@P}}", "prompt-expanding"),
        ("echo ${set:+${payload@P}}", "prompt-expanding"),
        ("echo ${value#${pattern@P}}", "prompt-expanding"),
        ("echo ${value##${pattern@P}}", "prompt-expanding"),
        ("echo ${value%${pattern@P}}", "prompt-expanding"),
        ("echo ${value%%${pattern@P}}", "prompt-expanding"),
        ("echo ${value^${pattern@P}}", "prompt-expanding"),
        ("echo ${value^^${pattern@P}}", "prompt-expanding"),
        ("echo ${value,${pattern@P}}", "prompt-expanding"),
        ("echo ${value,,${pattern@P}}", "prompt-expanding"),
        // Brush evaluates arithmetic in an operand, assignments included.
        (
            "echo ${unset:-$[z=5]}",
            "arithmetic nested inside parameter",
        ),
        ("echo ${unset:-$[y]}", "arithmetic nested inside parameter"),
        ("echo ${value/${pattern@P}/x}", "prompt-expanding"),
        ("echo ${value/x/${replacement@P}}", "prompt-expanding"),
        ("echo ${unset:-${outer:-${payload@P}}}", "prompt-expanding"),
        (
            "echo ${unset:-${!reference}}",
            "indirect parameter expansion",
        ),
        (
            "echo ${unset:-${array[index]}}",
            "parameter array subscript depends on runtime shell state",
        ),
        // Inside double quotes bash keeps the operand's single quotes as
        // text and expands what they enclose. The check reads operands
        // that way in every context, so the unquoted form is refused too.
        (r#"echo "${unset:-'${payload@P}'}""#, "prompt-expanding"),
        ("echo ${unset:-'${payload@P}'}", "prompt-expanding"),
        (
            "cat <<EOF\n${unset:-${payload@P}}\nEOF\n",
            "prompt-expanding",
        ),
    ] {
        let error = inspect_shell(source)
            .expect_err("an expansion nested in a parameter operand must fail closed");
        assert!(
            error.message().contains(expected_reason),
            "unexpected refusal for `{source}`: {error}"
        );
    }

    for source in [
        "echo ${unset:-default}",
        r#"echo "${XDG_CONFIG_HOME:-$HOME/.config}""#,
        "echo ${value/x/y} ${value#*.}",
        "echo ${unset:-${set:-plain}}",
        "cat <<'EOF'\n${unset:-${payload@P}}\nEOF\n",
    ] {
        inspect_shell(source).unwrap_or_else(|error| panic!("`{source}`: {error}"));
    }

    let nested = format!("echo {}x{}", "${a:-".repeat(40), "}".repeat(40));
    let error = inspect_shell(&nested).expect_err("unbounded operand nesting");
    assert!(
        error.message().contains("nests too deeply")
            || error.message().contains("expansions nested too deeply"),
        "{error}"
    );
}

/// brush-parser backtracks without memoizing, so parse time grows
/// exponentially with nesting. Before #557 each refused row but the last
/// five took 3 to 13 seconds in a debug build; the guard refuses each
/// before any parse. The last five recurse instead, and 200, 200, 4,000,
/// 200 and 200 levels overflow a 2 MiB stack without the guard; #557
/// missed the fourth, groups in a substring offset. In the fifth, quotes
/// hide a declared index from the word's scan, so the index is scanned
/// again once they are removed. The approved rows are the deepest idioms
/// found in real scripts.
#[test]
fn deep_nesting_is_refused_before_parsing() {
    let subscripts = format!("{}0{}", "${a[".repeat(5), "]}".repeat(5));
    for source in [
        format!("echo ${{u:-'{}'}}", "${a-".repeat(20)),
        format!("echo ${{u:-'{}'}}", r#"${a-"}""#.repeat(18)),
        format!("cat <<EOF\n{}\nEOF\n", "${a-".repeat(20)),
        format!("cat <<EOF\nit's {}\nEOF\n", "${a-".repeat(20)),
        format!("echo {subscripts}"),
        format!("a[{subscripts}]=1"),
        format!("echo $(( {}0 ))", "a[".repeat(5)),
        format!("{}}}", "{a,".repeat(13)),
        format!("cat <<EOF\n{}\nEOF\n", "$(".repeat(11)),
        format!("echo $(({}1{}))", "(".repeat(10), ")".repeat(10)),
        format!("echo \"$( {}echo x{} )\"", "( ".repeat(10), " )".repeat(10)),
        format!("echo ${{x:{}1{}}}", "(".repeat(10), ")".repeat(10)),
        format!("declare 'a[{}1{}]=1'", "(".repeat(10), ")".repeat(10)),
    ] {
        let error = inspect_shell(&source).expect_err("deep nesting must fail closed");
        assert!(
            error.message().contains("nests too deeply"),
            "`{source}`: {error}"
        );
    }
    for source in [
        r#"dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)""#,
        r#"dir="$(cd "$(dirname "$(readlink -f "${BASH_SOURCE[0]}")")" && pwd)""#,
        r#"echo "$(basename "$(dirname "$(dirname "$(pwd)")")")""#,
        r#"echo "${a:-${b:-${c:-${d:-x}}}}""#,
        r#"echo "${x//[[:space:]]/_}""#,
        r#"curl -d '{"a":{"b":{"c":{"d":{"e":{"f":1}}}}}}' http://localhost/"#,
        "echo $(( (1 + 2) * (3 + 4) ))",
        "cat <<EOF\n{\n  \"a\": {\"b\": {\"c\": {\"d\": {\"e\": {\"f\": 1}}}}}\n}\nEOF\n",
    ] {
        inspect_shell(source).unwrap_or_else(|error| panic!("`{source}`: {error}"));
    }
}

/// A quote the scan pairs differently from brush-parser must not hide
/// nesting from it. Without the scan each row takes 1.8 to 4.3 seconds to
/// parse in a debug build, doubling or tripling per level.
#[test]
fn quotes_hide_no_nesting_from_the_scan() {
    let braces = format!("{}}}", "{a,".repeat(13));
    for source in [
        // A backslash in single quotes is literal.
        format!("echo '\\'$x{braces}"),
        // A `${` in single quotes opens no frame for brush-parser.
        format!("echo '${{'$x{braces}"),
        // brush-parser reads `${(` as text.
        format!("echo ${{({braces}"),
        // Read as text, `${(` leaves its `'` in the double quotes, so the
        // `"` after it ends them and each `}` is quoted text.
        format!("cat <<EOF\n{}\nEOF\n", r#"${x:-"${('"'}"}'"#.repeat(16)),
    ] {
        let error = inspect_shell(&source).expect_err("hidden nesting must fail closed");
        assert!(
            error.message().contains("nests too deeply"),
            "`{source}`: {error}"
        );
    }
    // Each `'\'` ends its quote, so each `}` closes its `${`.
    let source = format!("echo {}", r"${a:-'\'}".repeat(11));
    inspect_shell(&source).unwrap_or_else(|error| panic!("`{source}`: {error}"));
    // `$((` weighs nothing but is no quote, so the closers after it close.
    let source = r#"echo "$((60 * 60))s: ${a[0]} ${a[1]}""#;
    inspect_shell(source).unwrap_or_else(|error| panic!("`{source}`: {error}"));
    // The cost: after a quote inside a quoted `$(…)` nothing closes, so the
    // reads after it add up. Reads that reach the limit are approved; one
    // more is refused, as `echo "$(date '+%Y') ${a[0]} ${b[0]}"` is.
    let reads = |n: usize| format!("echo \"$(date '+%Y') ${{a[0]}}{}\"", " ${v}".repeat(n));
    inspect_shell(&reads(4)).unwrap_or_else(|error| panic!("{error}"));
    let error = inspect_shell(&reads(5)).expect_err("one read past the limit");
    assert!(error.message().contains("nests too deeply"), "{error}");
}

/// The scan skips three kinds of nesting that brush-parser does not
/// parse: it takes a here-document body whole, reads an assignment's
/// index only up to its `]`, and weighs `{` only where brace expansion
/// can read the word, since the word grammar never nests `{`. #557
/// refused each of these, the last as a dynamic `printf` format.
#[test]
fn nesting_that_brush_parser_does_not_parse_is_admitted() {
    let refused: Vec<_> = [
        "cat <<'EOF' > m.py\nmatrix[0] = [[[[1]]]]\nEOF\n",
        "cat <<'EOF'\nx[0] = [[[1, 2], [3, 4]], [[5, 6], [7, 8]]]\nEOF\n",
        "cat <<'EOF'\nx[[[0]]] = 1\nEOF\n",
        "cfg[0]='[[[1,2],[3,4]]]'",
        r#"kubectl patch deployment web -p '{"spec":{"template":{"spec":{"containers":[{"name":"web","resources":{"limits":{"memory":"1Gi"}}}]}}}}'"#,
        "jq '{a:{b:{c:{d:{e:{f:{g:1}}}}}}}' data.json",
        r#"p='{"a":{"b":{"c":{"d":{"e":{"f":{"g":1}}}}}}}'"#,
        r#"printf '{"a":{"b":{"c":{"d":{"e":{"f":{"g":"%s"}}}}}}}\n' v"#,
    ]
    .into_iter()
    .filter_map(|source| inspect_shell(source).err().map(|e| format!("{source:?}: {e}")))
    .collect();
    assert!(refused.is_empty(), "{}", refused.join("\n"));
}

/// The weights of `{` (3) and a subscript (8) are pinned at the limit of
/// 20: in each pair the first source is approved and the second refused,
/// and one more or less for either weight flips a verdict. `{` weighs 3
/// only where brace expansion reads the word, as it reads these, which
/// hold `$x`. The pairs weigh 18 and 21, then 20 and 21.
#[test]
fn nesting_weights_are_pinned_at_the_limit() {
    let braces = |n: usize| format!("echo $x{}b{}", "{a,".repeat(n), "}".repeat(n));
    let operands = |n: usize| format!("{}${{a[0]}}{}", "${x:-".repeat(n), "}".repeat(n));
    for (at_limit, past_limit) in [
        (braces(6), braces(7)),
        (
            format!("echo {}", operands(5)),
            format!("echo $x{{a,{}}}", operands(4)),
        ),
    ] {
        inspect_shell(&at_limit).unwrap_or_else(|error| panic!("`{at_limit}`: {error}"));
        let error = inspect_shell(&past_limit).expect_err("one level past the limit");
        assert!(
            error.message().contains("nests too deeply"),
            "`{past_limit}`: {error}"
        );
    }
    // Brace expansion reads a word that must be static, such as a
    // command name, with or without a `$`.
    let name = format!("{}b{}", "{a,".repeat(7), "}".repeat(7));
    let error = inspect_shell(&name).expect_err("a command name past the limit");
    assert!(error.message().contains("nests too deeply"), "{error}");
}

/// Test the containment boundary independently of any particular parser bug.
#[cfg(panic = "unwind")]
#[test]
fn parser_panics_are_refused() {
    let error = contain_parser::<()>(|| panic!("test parser failure")).expect_err("panic");
    assert!(error.message().contains("panicked"));
}

/// Literal braces and text after an unmatched opening brace are not ranges.
#[test]
fn literal_range_text_is_not_an_increment() {
    for text in [
        "echo '{1..2..99999999999999999999}'",
        r#"echo "{a..b..-9223372036854775808}""#,
        r"echo \{1..2..99999999999999999999}",
        "echo {1..2..9223372036854775807}",
        "echo {1..99999999999999999999}",
        "echo {x,y..99999999999999999999}",
        "echo {1..2..99999999999999999999",
        "echo {prefix..suffix..99999999999999999999}",
        "echo {1..2..1}",
    ] {
        inspect_shell(text).expect(text);
    }
}

/// Refusal of these inputs must survive parser upgrades that fix a panic.
#[test]
fn out_of_range_steps_and_unterminated_constructs_are_refused() {
    for source in [
        "{1..2..99999999999999999999}",
        "{a..c..99999999999999999999}",
        "echo $x{1..2..99999999999999999999}",
        "echo {a..c..-9223372036854775808}",
        "echo {+1..-2..+9223372036854775808}",
        "echo text{a..b..1}{c..d..99999999999999999999}",
    ] {
        let error = inspect_shell(source).expect_err("out-of-range step");
        assert!(
            error.message().contains("brace increment is out of range"),
            "{source}: {error}"
        );
    }
    let error = literal_shell_word("{1..2..99999999999999999999}").expect_err("out-of-range step");
    assert!(
        error.message().contains("brace increment is out of range"),
        "{error}"
    );
    for source in [
        "<<E$(($(( ))\nE\n)\n",
        "\"$(3<<EOF$(\t $[)])\n",
        "${x:-$(<<E)\nE\n",
    ] {
        // The host-root lowering under test in Bridle has no Newt equivalent.
        let error = inspect_shell(source).expect_err("unterminated constructs must fail closed");
        assert!(
            error.message().contains("unterminated"),
            "{source:?}: {error}"
        );
    }
    inspect_shell("echo still-usable").expect("the parser stays usable after a refusal");
}

/// Brush 0.5 reports UTF-8 byte offsets, including after an earlier command.
#[test]
fn command_spans_after_multibyte_text_stay_exact() {
    let inspected = inspect_shell("echo 猫; printf '%s' café").expect("inspection");
    assert_eq!(inspected.commands.len(), 2);
    assert_eq!(inspected.commands[0].source, "echo 猫");
    assert_eq!(inspected.commands[1].source, "printf '%s' café");
}

/// Brush reports byte offsets. Counting characters a second time changed
/// command and descendant text after a multibyte prefix (#3778).
#[test]
fn utf8_command_and_descendant_spans_keep_the_reviewed_text() {
    let source = "printf 'λ🌱'; timeout 5 'cargo'  check";
    let inspected = inspect_shell(source).expect("inspection");
    assert_eq!(inspected.commands.len(), 2);
    assert_eq!(inspected.commands[0].source, "printf 'λ🌱'");
    let wrapper = &inspected.commands[1];
    assert_eq!(wrapper.source, "timeout 5 'cargo'  check");
    assert_eq!(wrapper.descendant_execs.len(), 1);
    assert_eq!(wrapper.descendant_execs[0].source, wrapper.source);
}

/// The tag and literal body must still match the source after multibyte text.
#[test]
fn utf8_before_a_quoted_heredoc_keeps_the_body_literal() {
    let source = "printf '🌱'; cat <<'EOF'\ncafé\nEOF\n";
    let inspected = inspect_shell(source).expect("quoted heredoc inspection");
    assert_eq!(inspected.commands.len(), 2);
    assert_eq!(
        inspected.commands[1].redirects,
        vec![InspectedRedirect {
            fd: None,
            operation: RedirectOperation::LiteralHereDocument,
            target: "café\n".to_owned(),
        }]
    );
    assert!(inspected.constructs.is_empty());
}

/// Byte spans are half-open and must never split a code point.
#[test]
fn utf8_source_spans_require_ordered_in_bounds_byte_boundaries() {
    let source = "éx";
    assert_eq!(slice_byte_range(source, 0, 2).unwrap(), "é");
    assert_eq!(slice_byte_range(source, 3, 3).unwrap(), "");
    for (start, end, reason) in [
        (0, 1, "UTF-8 boundary"),
        (1, 2, "UTF-8 boundary"),
        (2, 0, "inverted"),
        (4, 4, "start outside"),
        (0, 4, "end outside"),
    ] {
        let error = slice_byte_range(source, start, end).unwrap_err();
        assert!(error.message().contains(reason), "{start}..{end}: {error}");
    }
}

#[test]
fn unicode_before_and_inside_substitution_keeps_exact_sources() {
    let source = r#"printf -- λπ"$(echo café)""#;
    let inspected = inspect_shell(source).expect("inspection");
    assert_eq!(inspected.commands[0].source, source);
    assert_eq!(inspected.constructs[0].source, "$(echo café)");
    assert_eq!(inspected.constructs[0].body, "echo café");
    assert!(inspected.constructs[0].quoted);
}

#[test]
fn malformed_syntax_and_dynamic_executables_fail_closed() {
    assert!(inspect_shell("echo $(uname").is_err());
    assert!(inspect_shell("$PROGRAM --version").is_err());
    assert!(inspect_shell("find . -exec \"$PROGRAM\" {} +").is_err());
    assert!(inspect_shell(r#"eval "$(generate-script)""#).is_err());
    assert!(inspect_shell(r#"source "$(choose-file)""#).is_err());
}

#[test]
fn executable_dispatchers_and_interpreters_fail_closed() {
    for source in [
        r#"builtin eval "$(generate-script)""#,
        r#"command source "$(choose-file)""#,
        r#"command find . -exec rm {} +"#,
        r#"env MODE=test sh -c "run-hidden-command""#,
        r#"xargs rm"#,
        r#"/usr/bin/env python3 -c "run_hidden_command()""#,
        r#"/opt/tools/python3.12 -c "run_hidden_command()""#,
    ] {
        let error = inspect_shell(source)
            .expect_err("a dispatcher or interpreter must not bypass inspection");
        assert!(
            error.message().contains("cannot be projected statically"),
            "unexpected refusal for `{source}`: {error}"
        );
    }
}

#[test]
fn deferred_brush_builtins_fail_closed() {
    for source in [r#"trap 'run-hidden-command' EXIT"#, "fc -s"] {
        let error = inspect_shell(source).expect_err("a deferred evaluator must not be projected");
        assert!(
            error.message().contains("cannot be projected statically"),
            "unexpected refusal for `{source}`: {error}"
        );
    }
}

#[test]
fn brush_printf_assignment_targets_fail_closed() {
    for source in [
        r#"printf -v result '%s' value"#,
        r#"printf -vresult '%s' value"#,
        r#"printf '-v' result '%s' value"#,
    ] {
        let error = inspect_shell(source).expect_err("Brush printf -v must not reparse a target");
        assert!(
            error.message().contains("`printf -v`")
                && error.message().contains("reparses its assignment target"),
            "unexpected refusal for `{source}`: {error}"
        );
    }

    let dynamic = inspect_shell(r#"option=-v; printf "$option" result '%s' value"#)
        .expect_err("a dynamic first argument could select -v");
    assert!(
        dynamic.message().contains("dynamic first argument")
            && dynamic.message().contains("could select `-v`"),
        "unexpected dynamic-option refusal: {dynamic}"
    );

    inspect_shell(r#"printf -- -v literal"#).expect("`--` makes -v the literal format operand");
    inspect_shell(r#"printf '%s' -v literal"#)
        .expect("arguments after the format operand cannot select -v");
}

#[test]
fn windows_executable_spellings_are_classified_without_changing_projection() {
    for (program, expected) in [
        ("python.exe", "python"),
        ("PowerShell.EXE", "powershell"),
        ("pwsh.exe", "pwsh"),
        ("find.exe", "find"),
        ("cmd.exe", "cmd"),
        ("python.COM", "python"),
        ("python.BAT", "python"),
        ("python.CMD", "python"),
    ] {
        assert_eq!(
            classification_basename(program),
            expected,
            "unexpected classification for {program}"
        );
    }

    for source in [
        r#"C:/Tools/PYTHON.EXE -c "run_hidden_command()""#,
        r#"C:/Tools/PowerShell.ExE -Command "run-hidden-command""#,
        r#"C:/Tools/PwSh.ExE -Command "run-hidden-command""#,
        r#"C:/Windows/System32/CmD.ExE /C "run-hidden-command""#,
    ] {
        let error =
            inspect_shell(source).expect_err("a Windows-spelled interpreter must fail closed");
        assert!(
            error.message().contains("cannot be projected statically"),
            "unexpected refusal for `{source}`: {error}"
        );
    }

    let source = r#"C:/Windows/System32/FIND.EXE . -exec WC.EXE -l {} +"#;
    let inspected = inspect_shell(source).expect("Windows-spelled find inspection");
    let find = &inspected.commands[0];
    assert_eq!(
        find.program.as_deref(),
        Some("C:/Windows/System32/FIND.EXE")
    );
    assert_eq!(find.argv[0], "C:/Windows/System32/FIND.EXE");
    assert_eq!(find.descendant_execs[0].program, "WC.EXE");
    assert_eq!(find.descendant_execs[0].source, "-exec WC.EXE -l {} +");
}

#[test]
fn flattened_inventory_warns_when_control_relationships_are_not_encoded() {
    let inspected =
        inspect_shell("printf a | head -1 && printf b &").expect("flattened inspection");

    assert!(inspected
        .warnings
        .iter()
        .any(|warning| warning.contains("pipeline topology")));
    assert!(inspected
        .warnings
        .iter()
        .any(|warning| warning.contains("conditional relationship")));
    assert!(inspected
        .warnings
        .iter()
        .any(|warning| warning.contains("background lifecycle")));
}

#[test]
fn find_exec_plus_is_a_terminator_only_after_placeholder() {
    let inspected = inspect_shell(r#"find . -exec printf '[%s]\n' + {} \;"#).expect("inspection");
    let descendant = &inspected.commands[0].descendant_execs[0];
    assert_eq!(
        descendant.argv,
        vec!["printf", "[%s]\\n", "+", "{}"],
        "a literal plus argument must not truncate the disclosed child argv"
    );
}

#[test]
fn inspection_never_executes_substitutions() {
    let mut suffix = 0_u32;
    let marker = loop {
        let candidate = std::env::temp_dir().join(format!(
            "agent-bridle-shell-inspect-no-exec-{}-{suffix}",
            std::process::id()
        ));
        if !candidate.exists() {
            break candidate;
        }
        suffix += 1;
    };
    let source = format!("echo $(touch '{}')", marker.display());

    let inspected = inspect_shell(&source).expect("inspection");

    assert_eq!(inspected.constructs.len(), 1);
    assert!(!marker.exists(), "inspection executed the substitution");
}

#[test]
fn projection_serializes_with_stable_field_names() {
    let value =
        serde_json::to_value(inspect_shell("printf ok").expect("inspection")).expect("serialize");
    assert_eq!(value["source"], "printf ok");
    assert_eq!(value["schema_version"], INSPECTION_SCHEMA_VERSION);
    assert_eq!(value["commands"][0]["program"], "printf");
    assert_eq!(value["commands"][0]["argv"][0], "printf");
    assert!(value["commands"][0]["redirects"].is_array());
    assert!(value["commands"][0]["descendant_execs"].is_array());
    assert!(value["constructs"].is_array());
    assert!(value["warnings"].is_array());
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 10:35 EST | Date: 2026-12-27
