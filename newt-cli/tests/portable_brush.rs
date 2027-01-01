//! Step 65.4. Ground the portable shell's argument and stream handling in the
//! installed interpreter. No host shell or utility directory is on PATH.
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

const BIN: &str = env!("CARGO_BIN_EXE_newt-ambient-brush");

fn brush(executable: &Path, cwd: &Path) -> Command {
    let mut cmd = Command::new(executable);
    cmd.current_dir(cwd)
        .env_clear()
        .env("PATH", "")
        .env("HOME", cwd);
    #[cfg(windows)]
    for key in [
        "SystemRoot",
        "SystemDrive",
        "windir",
        "TEMP",
        "TMP",
        "USERPROFILE",
    ] {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
    cmd
}

fn check(output: Output, code: i32, stdout: &str) {
    assert_eq!(output.status.code(), Some(code), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).replace('\r', ""),
        stdout,
        "{output:?}"
    );
}

fn with_input(command: &mut Command, input: &[u8]) -> Output {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    child.wait_with_output().unwrap()
}

/// The former helper rejected every direct invocation outside Windows and
/// always read stdin as JSON on Windows, consuming the script's input.
#[test]
fn command_receives_argv_and_ordinary_stdin() {
    let dir = tempfile::tempdir().unwrap();
    let mut cmd = brush(Path::new(BIN), dir.path());
    cmd.args([
        "-c",
        r#"read -r line; printf '%s|%s|%s\n' "$0" "$1" "$line"; exit 7"#,
        "caller",
        "two words",
    ]);
    check(
        with_input(&mut cmd, "café\n".as_bytes()),
        7,
        "caller|two words|café\n",
    );
}

/// The supervised Windows protocol accepts exactly one JSON string through
/// EOF. A valid first line cannot start a command if the rest is malformed.
#[cfg(windows)]
#[test]
fn supervised_helper_reads_to_eof_and_keeps_the_supplied_path() {
    let root = tempfile::tempdir().unwrap();
    let mut cmd = brush(Path::new(BIN), root.path());
    cmd.env("PATH", "unchanged");
    let input = serde_json::to_vec(r#"printf '%s' "$PATH""#).unwrap();
    check(with_input(&mut cmd, &input), 0, "unchanged");
    let malformed = b"\"echo partial > marker\"\ntrailing";
    let out = with_input(&mut cmd, malformed);
    assert!(!out.status.success());
    assert!(!root.path().join("marker").exists());
}

/// A script path is a file operand. Its arguments and redirects must reach
/// the interpreter unchanged, including a leading dash and Unicode.
#[test]
fn script_operand_and_nested_bash_keep_their_arguments() {
    let dir = tempfile::tempdir().unwrap();
    let script = "-données test.sh";
    std::fs::write(
        dir.path().join(script),
        r#"printf '%s|%s|%s\n' "$0" "$1" "$2"; exit 5"#,
    )
    .unwrap();
    let out = brush(Path::new(BIN), dir.path())
        .args(["--", script, "one", "two words"])
        .output()
        .unwrap();
    check(out, 5, "-données test.sh|one|two words\n");
    let out = brush(Path::new(BIN), dir.path())
        .args([
            "-c",
            r#"bash -- '-données test.sh' one 'two words' > 'résultat.txt'; echo $?"#,
        ])
        .output()
        .unwrap();
    check(out, 0, "5\n");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("résultat.txt"))
            .unwrap()
            .trim(),
        "-données test.sh|one|two words"
    );
}

/// The nested command must be Brush itself, with exported state, independent
/// local variables, its own exit status and the caller's pipe endpoints.
#[test]
fn nested_commands_have_fresh_shell_state_and_pipeline_io() {
    let dir = tempfile::tempdir().unwrap();
    let script = r#"
        local_only=outer
        export shared=ok
        bash -c 'printf "%s|%s|%s|%s\n" "$0" "$1" "$shared" "${local_only-unset}"; shared=inner; exit 6' name 'two words'
        printf '%s|%s\n' "$?" "$shared"
        printf 'alpha\n' | bash -c 'read value; echo "$value"'
        bash -c 'echo diagnostic >&2' 2>&1
        echo "$(bash -c 'echo nested')"
    "#;
    let out = brush(Path::new(BIN), dir.path())
        .args(["-c", script])
        .output()
        .unwrap();
    check(
        out,
        0,
        "name|two words|ok|unset\n6|ok\nalpha\ndiagnostic\nnested\n",
    );
}

/// A missing operand or invalid switch must never start another shell.
#[test]
fn rejects_incomplete_and_unsupported_invocations() {
    let dir = tempfile::tempdir().unwrap();
    for args in [
        vec!["-c"],
        vec!["--"],
        vec!["-lc"],
        vec!["-ic", "echo unexpected"],
        vec!["-o", "nonsense", "-c", "echo unexpected"],
        vec!["-c", "-o"],
        vec!["--rcfile", "x", "-c", "echo unexpected"],
        vec!["-"],
        vec!["-c", "bash -c"],
        vec!["-c", "bash -ic 'echo unexpected'"],
    ] {
        let out = brush(Path::new(BIN), dir.path())
            .args(args)
            .output()
            .unwrap();
        assert!(!out.stderr.is_empty());
        check(out, 2, "");
    }
}

/// The ways programs and models usually call bash. Each option must take effect,
/// standalone and nested, because a script that asked for `-e` relies on it.
#[test]
fn common_bash_options_take_effect() {
    let dir = tempfile::tempdir().unwrap();
    for file in [".bash_profile", ".bashrc", ".profile"] {
        std::fs::write(dir.path().join(file), "echo unexpected").unwrap();
    }
    std::fs::write(dir.path().join("fails.sh"), "false\necho \"$1\"").unwrap();
    for (args, code, stdout) in [
        (vec!["-lc", "echo login"], 0, "login\n"),
        (vec!["--login", "--norc", "-c", "echo long"], 0, "long\n"),
        (vec!["-c", "false; echo on"], 0, "on\n"),
        (vec!["-ec", "false; echo on"], 1, ""),
        (vec!["-e", "-c", "false; echo on"], 1, ""),
        (vec!["-c", "-e", "false; echo on"], 1, ""),
        (vec!["-c", "false | true; echo $?"], 0, "0\n"),
        (
            vec!["-o", "pipefail", "-c", "false | true; echo $?"],
            0,
            "1\n",
        ),
        (
            vec!["-euo", "pipefail", "-c", "false | true; echo on"],
            1,
            "",
        ),
        (vec!["-fc", "echo *.sh"], 0, "*.sh\n"),
        (vec!["fails.sh", "on"], 0, "on\n"),
        (vec!["-e", "fails.sh", "on"], 1, ""),
        (vec!["-c", "bash -lc 'echo nested'"], 0, "nested\n"),
        (vec!["-c", "bash -ec 'false; echo on'; echo $?"], 0, "1\n"),
        // The options of a nested bash stay inside it.
        (vec!["-c", "bash -ec true; false; echo on"], 0, "on\n"),
    ] {
        eprintln!("{args:?}");
        let out = brush(Path::new(BIN), dir.path())
            .args(args)
            .output()
            .unwrap();
        check(out, code, stdout);
    }
    for args in [vec!["--version"], vec!["-c", "bash --version"]] {
        let out = brush(Path::new(BIN), dir.path())
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(text.starts_with("brush ") && text.contains("not GNU Bash"));
    }
    let out = brush(Path::new(BIN), dir.path())
        .args(["-xc", "echo traced"])
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&out.stderr).contains("echo traced"));
    check(out, 0, "traced\n");
    let out = brush(Path::new(BIN), dir.path())
        .args(["-uc", "echo \"$missing\"; echo on"])
        .output()
        .unwrap();
    assert!(!out.status.success(), "{out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
}

/// Ground ordinary command lookup in a real installation layout. A new copy
/// of this test executable has a distinctive --list response on every OS.
#[test]
fn staged_tools_and_explicit_bash_paths_are_external_commands() {
    let root = tempfile::tempdir().unwrap();
    let tools = root.path().join("tools");
    std::fs::create_dir(&tools).unwrap();
    let suffix = std::env::consts::EXE_SUFFIX;
    let public = tools.join(format!("brush{suffix}"));
    std::fs::copy(BIN, &public).unwrap();
    for name in ["probe", "bash"] {
        std::fs::copy(
            std::env::current_exe().unwrap(),
            tools.join(format!("{name}{suffix}")),
        )
        .unwrap();
    }
    let invoke = || brush(&public, root.path());
    check(invoke().output().unwrap(), 2, "");
    for script in [
        "probe --list".to_owned(),
        format!("./tools/bash{suffix} --list"),
    ] {
        let out = invoke().args(["-c", &script]).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        assert!(
            String::from_utf8_lossy(&out.stdout)
                .contains("command_receives_argv_and_ordinary_stdin"),
            "{out:?}"
        );
    }
    // Bare bash belongs to the interpreter even when PATH has another one.
    check(
        invoke().args(["-c", "bash --list"]).output().unwrap(),
        2,
        "",
    );
    check(
        invoke()
            .args(["-c", r#"bash -c 'echo "$0"'"#])
            .output()
            .unwrap(),
        0,
        "bash\n",
    );
}

/// Exercise both forms with no startup files, then bound recursion inside the
/// interpreter. Each nested script must resolve from the caller's current dir.
#[test]
fn script_inherits_cwd_but_never_loads_profiles_or_recurses_forever() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("space dir");
    std::fs::create_dir(&workspace).unwrap();
    let startup = root.path().join(".bashrc");
    std::fs::write(&startup, "echo unexpected").unwrap();
    std::fs::write(
        root.path().join("launch.sh"),
        "cd 'space dir'; bash inner.sh hello",
    )
    .unwrap();
    std::fs::write(workspace.join("inner.sh"), r#"echo "$1"; exit 4"#).unwrap();
    let out = brush(Path::new(BIN), root.path())
        .env("BASH_ENV", startup)
        .arg("launch.sh")
        .output()
        .unwrap();
    check(out, 4, "hello\n");

    std::fs::write(workspace.join("recursive.sh"), "bash recursive.sh").unwrap();
    let out = brush(Path::new(BIN), &workspace)
        .arg("recursive.sh")
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("nesting limit"),
        "{out:?}"
    );
    check(out, 2, "");
}

/// A truncated -c command must be rejected before evaluating its prefix.
#[test]
fn truncated_command_is_not_partially_executed() {
    let root = tempfile::tempdir().unwrap();
    let out = brush(Path::new(BIN), root.path())
        .args(["-c", "echo partial > marker; echo 'unfinished"])
        .output()
        .unwrap();
    assert!(!root.path().join("marker").exists());
    assert!(!out.stderr.is_empty());
    check(out, 2, "");
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 14:43 EST | Date: 2026-12-28
