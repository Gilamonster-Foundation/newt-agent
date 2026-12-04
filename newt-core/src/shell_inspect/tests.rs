
use super::*;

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
        assert_eq!(inspected.commands[0].descendant_execs[0].program, "git");
    }
    for options in [
        "-s",
        "-s '' 1 git",
        "--signal= 1 git",
        "--signal=TERM! 1 git",
        "-k",
        "--kill-after= 1 git",
        "-k -1 1 git",
        "--kill-after=inf 1 git",
        "NaN git",
        "inf git",
        "1e999 git",
        "-0.1 git",
        "1ms git",
        "1d2h git",
        "0x1p0 git",
        "1_0 git",
        "'' git",
        "2 ''",
    ] {
        let source = format!("timeout {options}");
        assert!(inspect_shell(&source).is_err(), "{source}");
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
            operation: RedirectOperation::HereDocument,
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
