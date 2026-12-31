use super::*;
fn entries(names: &[&str]) -> Vec<String> {
    names.iter().map(|s| s.to_string()).collect()
}

#[test]
fn a_tests_directory_does_not_identify_python() {
    let checks = detect_checks(&entries(&["Cargo.toml", "tests"]), "");
    assert_eq!(checks.len(), 1);
    assert_eq!(checks[0].label, "`cargo test`");
}

#[test]
fn detects_a_python_test_file_once() {
    let c = detect_checks(
        &entries(&["solution.py", "test_outputs.py", "README.md"]),
        "",
    );
    assert_eq!(c.len(), 1);
    assert!(c[0].label.contains("Python tests"));
    // A second test file does not add a duplicate pytest check.
    let c2 = detect_checks(&entries(&["test_a.py", "b_test.py", "tests"]), "");
    assert_eq!(c2.len(), 1, "pytest detected once, not per file");
}

#[test]
fn detects_build_tool_test_entrypoints() {
    let labels: Vec<String> = detect_checks(
        &entries(&[
            "Makefile",
            "package.json",
            "Cargo.toml",
            "justfile",
            "go.mod",
        ]),
        "",
    )
    .into_iter()
    .map(|c| c.label)
    .collect();
    assert!(labels.iter().any(|l| l.contains("make test")));
    assert!(labels.iter().any(|l| l.contains("npm test")));
    assert!(labels.iter().any(|l| l.contains("cargo test")));
    assert!(labels.iter().any(|l| l.contains("just test")));
    assert!(labels.iter().any(|l| l.contains("go test")));
}

/// **#1942 — `cargo check` is not evidence that tests ran.** It is a
/// type-check: it compiles and runs nothing. Accepting it satisfies the
/// gate on a turn that never executed a single test, which is precisely
/// the "declares done on a broken solution" failure this module's own doc
/// calls the measured #1 capability lever.
///
/// Red before the fix by construction: `cargo check` was a run marker, so
/// this turn silenced the nudge.
#[test]
fn a_cargo_check_alone_does_not_satisfy_the_cargo_test_check() {
    let checks = detect_checks(&entries(&["Cargo.toml"]), "");
    for only in [
        "cargo check",
        "cargo check --workspace",
        "cargo check --all-targets",
        "cargo clippy --workspace -- -D warnings",
    ] {
        assert!(
            verify_gate_nudge(&checks, &[only.into()], &Default::default()).is_some(),
            "`{only}` runs no test, so the gate must still fire"
        );
    }
}

/// The anti-vacuous twin: the markers that DO mean tests ran still
/// satisfy the check, so the fix above is a narrowing and not a break.
///
/// Both families are here deliberately. `cargo test` is a substring
/// marker, so every flag-bearing form of it already counts — the fix does
/// not cost `-p`, `--workspace` or `--lib`. `cargo nextest` is a second
/// marker because it is a different binary running the same tests, and a
/// turn that ran it has verified exactly as much.
#[test]
fn real_test_runs_still_satisfy_the_cargo_check() {
    let checks = detect_checks(&entries(&["Cargo.toml"]), "");
    for ran in [
        "cargo test",
        "cargo test -p newt-core",
        "cargo test --workspace --all-targets",
        "cargo test --lib self_verify",
        "cargo nextest run",
        "cargo nextest run -p newt-core",
    ] {
        assert_eq!(
            verify_gate_nudge(&checks, &[ran.into()], &Default::default()),
            None,
            "`{ran}` ran the tests, so the gate must be silent"
        );
    }
}

#[test]
fn detects_an_instruction_verify_command() {
    let c = detect_checks(
        &entries(&["main.py"]),
        "Implement the parser. You can run `python check.py` to verify your work.",
    );
    assert!(
        c.iter().any(|c| c.label.contains("python check.py")),
        "{c:?}"
    );
}

/// #3577 live runs: the operator addressed the command to another pane, and the gate
/// made it a required check in the session's own workspace.
#[test]
fn a_command_addressed_elsewhere_is_not_a_check_here() {
    for elsewhere in [
        "In that shell, run `cat hello.txt` and tell me what it prints.",
        "Now run `ls -la` in scratch-shell",
        "Run `cargo test` in the other pane.",
        "run `make check` on the build host",
        "Run `uptime` in Bob's terminal.",
        "Ask the reviewer to run `cargo test`.",
        "I'll run `cargo test` when you are done.",
    ] {
        assert_eq!(detect_checks(&[], elsewhere), vec![], "{elsewhere}");
    }
}

#[test]
fn a_command_for_this_workspace_stays_a_check() {
    let mut dropped = Vec::new();
    for (here, command) in [
        ("Run `make test` in your shell.", "make test"),
        ("run `make test` in a terminal", "make test"),
        ("Run `make test` in this session.", "make test"),
        ("Run `pytest` in the tests directory.", "pytest"),
        ("Fix the server, then run `pytest` on it.", "pytest"),
        // Review of #3982: code is named with these words too. A dropped check is
        // the unsafe direction, so only a pane, a shell or a terminal is a place.
        (
            "Run `cargo test` in newt-mcp-server to verify.",
            "cargo test",
        ),
        (
            "Run `pytest` to verify the fix in the MCP server.",
            "pytest",
        ),
        (
            "Run `pytest` to check the bug in the login session code.",
            "pytest",
        ),
        (
            "Run `pytest` to test the change in the state machine.",
            "pytest",
        ),
        (
            "Run `pytest` to verify the fix in the settings window.",
            "pytest",
        ),
        ("Run `pytest` to verify the fix in the tab bar.", "pytest"),
        (
            "Run `pytest` to verify the lookup in the remote host table.",
            "pytest",
        ),
        ("Tell me what `pytest` prints when you run it.", "pytest"),
        ("Tell me the cause. Run `pytest` to verify.", "pytest"),
        (
            "In scratch-shell run `ls -la`. Then run `pytest` to verify.",
            "pytest",
        ),
    ] {
        if detect_checks(&[], here) != vec![named_check(command)] {
            dropped.push(here);
        }
    }
    assert!(dropped.is_empty(), "{dropped:#?}");
}

#[test]
fn no_checks_when_nothing_verifiable() {
    assert!(detect_checks(&entries(&["notes.txt", "data.csv"]), "Write a poem.").is_empty());
}

#[test]
fn nudge_fires_when_tests_present_but_never_run() {
    let checks = detect_checks(&entries(&["test_outputs.py"]), "");
    // The model only edited + catted, never ran the tests.
    let commands = vec!["cat solution.py".into(), "ls -la".into()];
    let nudge = verify_gate_nudge(&checks, &commands, &Default::default());
    assert!(nudge.is_some());
    assert!(nudge.unwrap().contains("Python tests"));
}

#[test]
fn nudge_silent_once_the_tests_were_run() {
    let checks = detect_checks(&entries(&["test_outputs.py"]), "");
    // A pytest invocation satisfies the check → no nudge.
    let commands = vec!["python -m pytest test_outputs.py -q".into()];
    assert_eq!(
        verify_gate_nudge(&checks, &commands, &Default::default()),
        None
    );
}

#[test]
fn nudge_silent_when_the_instruction_command_was_run() {
    let checks = detect_checks(&entries(&["m.py"]), "Run `python check.py` to verify.");
    assert!(verify_gate_nudge(&checks, &["python check.py".into()], &Default::default()).is_none());
    // But if it ran something else, the nudge still fires.
    assert!(verify_gate_nudge(&checks, &["python m.py".into()], &Default::default()).is_some());
}

#[test]
fn nudge_silent_when_no_checks_detected() {
    assert_eq!(
        verify_gate_nudge(&[], &["anything".into()], &Default::default()),
        None
    );
    assert_eq!(
        verify_gate_nudge(
            &detect_checks(&entries(&["a.txt"]), ""),
            &[],
            &Default::default()
        ),
        None
    );
}

#[test]
fn run_marker_match_is_case_insensitive() {
    let checks = detect_checks(&entries(&["Makefile"]), "");
    assert_eq!(
        verify_gate_nudge(&checks, &["MAKE TEST".into()], &Default::default()),
        None
    );
}

// ---------------------------------------------------------------
// #1945 — the scanner has to be able to SEE
// ---------------------------------------------------------------

/// An in-memory workspace tree for the pure walk: relative dir path →
/// `(name, is_dir)` pairs. No `tempfile`, no real fs — the unit-tier rule.
fn tree(spec: &[(&str, &[(&str, bool)])]) -> impl Fn(&std::path::Path) -> Vec<(String, bool)> {
    let map: std::collections::BTreeMap<String, Vec<(String, bool)>> = spec
        .iter()
        .map(|(dir, kids)| {
            (
                (*dir).to_string(),
                kids.iter().map(|(n, d)| ((*n).to_string(), *d)).collect(),
            )
        })
        .collect();
    move |p: &std::path::Path| {
        map.get(&p.to_string_lossy().replace('\\', "/"))
            .cloned()
            .unwrap_or_default()
    }
}

/// A monorepo: the manifests are one and two levels down, and `target/`
/// holds a dependency's manifest that is not the task's.
const MONOREPO: &[(&str, &[(&str, bool)])] = &[
    (
        ".",
        &[
            ("README.md", false),
            ("backend", true),
            ("crates", true),
            ("target", true),
        ],
    ),
    ("./backend", &[("package.json", false), ("app.js", false)]),
    ("./crates", &[("tuner", true)]),
    ("./crates/tuner", &[("Cargo.toml", false), ("src", true)]),
    ("./target", &[("Cargo.toml", false), ("debug", true)]),
];

/// **The bug (#1945).** At one level — what this scanned before — the root
/// holds no manifest at all, so `detect_checks` registers NOTHING and the
/// gate is silent on a repository that ships two test suites. This pins
/// the old behaviour as the defect rather than describing it in prose.
#[test]
fn a_one_level_scan_cannot_see_the_manifests_and_detects_nothing() {
    let names = collect_entry_names(std::path::Path::new("."), 0, MAX_ENTRIES, &tree(MONOREPO));
    assert!(
        detect_checks(&names, "").is_empty(),
        "one level sees only {names:?}"
    );
}

/// The fix: at [`MAX_DEPTH`] both manifests are found, one and two levels
/// down, and each registers its check.
#[test]
fn a_manifest_below_the_root_is_detected() {
    let names = collect_entry_names(
        std::path::Path::new("."),
        MAX_DEPTH,
        MAX_ENTRIES,
        &tree(MONOREPO),
    );
    let labels: Vec<String> = detect_checks(&names, "")
        .into_iter()
        .map(|c| c.label)
        .collect();
    assert!(
        labels.iter().any(|l| l.contains("npm test")),
        "backend/package.json (one level down): {labels:?}"
    );
    assert!(
        labels.iter().any(|l| l.contains("cargo test")),
        "crates/tuner/Cargo.toml (two levels down): {labels:?}"
    );
}

/// **The walk must not descend into `target/`.** Its `Cargo.toml` is a
/// build tree's, not the task's — and `debug/` beneath it is where a scan
/// that ignored the ignore-set would spend the rest of its life.
///
/// The directory NAME is still collected (it is one of the root's
/// entries); what must not appear is anything from INSIDE it.
#[test]
fn the_walk_does_not_descend_into_ignored_directories() {
    let names = collect_entry_names(
        std::path::Path::new("."),
        MAX_DEPTH,
        MAX_ENTRIES,
        &tree(&[
            (
                ".",
                &[("target", true), ("node_modules", true), (".git", true)],
            ),
            ("./target", &[("Cargo.toml", false)]),
            ("./node_modules", &[("package.json", false)]),
            ("./.git", &[("Makefile", false)]),
        ]),
    );
    assert!(
        detect_checks(&names, "").is_empty(),
        "nothing inside an ignored dir may register a check: {names:?}"
    );
    assert!(
        names.iter().any(|n| n == "target"),
        "the dir NAME is still an entry: {names:?}"
    );
}

/// A name found in five places is ONE check. Without the dedup a monorepo
/// with four manifests nudges four times for the same command — a
/// duplicate one-level scanning could not produce, so recursion is what
/// introduces it. Case-insensitive, because matching is.
#[test]
fn a_name_found_repeatedly_registers_exactly_one_check() {
    let names = collect_entry_names(
        std::path::Path::new("."),
        MAX_DEPTH,
        MAX_ENTRIES,
        &tree(&[
            (".", &[("a", true), ("b", true), ("Cargo.toml", false)]),
            ("./a", &[("Cargo.toml", false)]),
            ("./b", &[("cargo.toml", false)]),
        ]),
    );
    assert_eq!(
        names
            .iter()
            .filter(|n| n.eq_ignore_ascii_case("cargo.toml"))
            .count(),
        1,
        "{names:?}"
    );
    assert_eq!(detect_checks(&names, "").len(), 1);
}

/// The budget stops a pathological tree instead of the turn, and what was
/// already collected is still used — a weaker gate, never a slow one.
#[test]
fn a_pathological_tree_stops_at_the_budget_and_keeps_what_it_found() {
    let wide: Vec<(String, bool)> = (0..500).map(|i| (format!("d{i}"), true)).collect();
    let list = move |p: &std::path::Path| {
        if p.to_string_lossy().matches('/').count() > 6 {
            Vec::new()
        } else {
            wide.clone()
        }
    };
    let names = collect_entry_names(std::path::Path::new("."), 8, 1_200, &list);
    assert!(
        names.len() <= 500,
        "the walk stopped rather than enumerating the tree: {}",
        names.len()
    );
}

// ---------------------------------------------------------------
// #1943 — the gate is armed by default
// ---------------------------------------------------------------

/// RAII restore, so an env-mutating test cannot leak into a sibling even
/// if its body panics. Same shape as `flight_recorder`'s.
struct EnvRestore {
    saved: Option<std::ffi::OsString>,
}

impl EnvRestore {
    fn take() -> Self {
        Self {
            saved: std::env::var_os("NEWT_SELF_VERIFY"),
        }
    }
}

impl Drop for EnvRestore {
    fn drop(&mut self) {
        match &self.saved {
            Some(v) => std::env::set_var("NEWT_SELF_VERIFY", v),
            None => std::env::remove_var("NEWT_SELF_VERIFY"),
        }
    }
}

/// **The flip.** With no variable set the gate evaluates — which is the
/// whole of #1943: the evidence session consulted it on 294 tool calls and
/// evaluated it zero times, because nothing sets the variable.
#[serial_test::serial(newt_self_verify_env)]
#[test]
fn the_gate_is_armed_with_no_environment_variable_set() {
    let _restore = EnvRestore::take();
    std::env::remove_var("NEWT_SELF_VERIFY");
    assert!(
        enabled(),
        "unset must mean ON — a guard dark by default preserves the \
             failure it was written to catch"
    );
}

/// The anti-vacuous twin: the opt-out is real. Without this, `enabled()`
/// could be `true` unconditionally and the test above would still pass.
#[serial_test::serial(newt_self_verify_env)]
#[test]
fn an_explicit_off_still_disables_the_gate() {
    let _restore = EnvRestore::take();
    for off in ["0", "off", "false", "OFF", " 0 ", "False"] {
        std::env::set_var("NEWT_SELF_VERIFY", off);
        assert!(!enabled(), "NEWT_SELF_VERIFY={off:?} must disable");
    }
}

/// The existing opt-IN keeps working, so the headless bench lane that
/// already sets `NEWT_SELF_VERIFY=1` needs no change — and an
/// unrecognised value leaves the gate ON, because a typo'd opt-out must
/// not silently restore the dark state this change exists to end.
#[serial_test::serial(newt_self_verify_env)]
#[test]
fn the_old_opt_in_still_enables_and_a_typo_does_not_disable() {
    let _restore = EnvRestore::take();
    for on in ["1", "on", "true", "banana", ""] {
        std::env::set_var("NEWT_SELF_VERIFY", on);
        assert!(enabled(), "NEWT_SELF_VERIFY={on:?} must leave the gate on");
    }
}

/// **The gate is satisfied by the ATTEMPT, not by the result** — which is
/// what stops it spinning where verification cannot succeed.
///
/// It reads the commands the model ISSUED, from the assistant `tool_calls`;
/// it never reads a tool result and has no notion of pass or fail. So in an
/// environment where the check cannot run — no toolchain, no network, a
/// sandbox that refuses exec — the model attempts it once, the attempt
/// satisfies the check, and the turn concludes. The cost of an impossible
/// verification is ONE extra round, not a nudge every round forever.
///
/// The deliberate consequence is that this gate measures "did you try?",
/// never "did it pass?". Judging the result would need the tool output and
/// a per-tool notion of success, and a gate that guessed at that would be
/// the false-confidence failure its own module doc is about.
#[test]
fn an_attempt_that_fails_still_satisfies_the_check() {
    let checks = detect_checks(&entries(&["Cargo.toml"]), "");
    let messages = vec![
        serde_json::json!({
            "role": "assistant",
            "tool_calls": [{
                "function": {
                    "name": "run_command",
                    "arguments": "{\"command\": \"cargo test --workspace\"}"
                }
            }]
        }),
        // The attempt blew up. The gate never looks here, and that is the
        // property being pinned.
        serde_json::json!({
            "role": "tool",
            "content": "error: no such command: `test`\ncargo: command not found"
        }),
    ];
    let cmds = commands_from_messages(&messages);
    assert_eq!(
        verify_gate_nudge(&checks, &cmds, &Default::default()),
        None,
        "an attempted check satisfies the gate — otherwise a workspace \
             where the check CANNOT run pays a nudge every round"
    );
}

#[test]
fn commands_from_messages_reads_run_command_args_both_wire_shapes() {
    let messages = vec![
        // OpenAI wire: arguments is a JSON string.
        serde_json::json!({
            "role": "assistant",
            "tool_calls": [{
                "function": { "name": "run_command", "arguments": "{\"command\": \"pytest -q\"}" }
            }]
        }),
        // Object-args shape + a non-run_command call (ignored).
        serde_json::json!({
            "role": "assistant",
            "tool_calls": [
                { "function": { "name": "run_command", "arguments": { "command": "make test" } } },
                { "function": { "name": "read_file", "arguments": { "path": "x" } } }
            ]
        }),
        serde_json::json!({ "role": "user", "content": "hi" }),
    ];
    let cmds = commands_from_messages(&messages);
    assert_eq!(cmds, vec!["pytest -q".to_string(), "make test".to_string()]);
}

/// #2315: the Responses wire carries a requested call as a top-level
/// `function_call` item, not an assistant `tool_calls` entry. Reading only
/// `tool_calls` made every run on that wire look unattempted, so the gate
/// nudged a turn whose check had already run.
#[test]
fn commands_from_messages_reads_responses_function_call_items() {
    let messages = vec![
        serde_json::json!({"role": "user", "content": "fix it"}),
        serde_json::json!({"type": "function_call", "call_id": "c1", "name": "run_command",
                "arguments": "{\"command\": \"pytest -q\"}"}),
        serde_json::json!({"type": "function_call", "call_id": "c2", "name": "read_file",
                "arguments": "{\"path\": \"x\"}"}),
        serde_json::json!({"type": "function_call_output", "call_id": "c1", "output": "ok"}),
    ];
    assert_eq!(
        commands_from_messages(&messages),
        vec!["pytest -q".to_string()]
    );
}

#[test]
fn end_to_end_from_messages_gate_stays_silent_after_tests_run() {
    // tests present, and the model's messages show it ran pytest → no nudge.
    let checks = detect_checks(&entries(&["test_outputs.py"]), "");
    let messages = vec![serde_json::json!({
        "role": "assistant",
        "tool_calls": [{ "function": { "name": "run_command", "arguments": "{\"command\": \"python -m pytest\"}" }}]
    })];
    let cmds = commands_from_messages(&messages);
    assert_eq!(verify_gate_nudge(&checks, &cmds, &Default::default()), None);
}

/// #3409 2a (Codex review): a check handed to a member is that exact
/// command, prefixes included, and is satisfied by running it.
#[test]
fn a_handed_check_is_satisfied_by_running_it() {
    let check = named_check("RUSTFLAGS=-Dwarnings cargo check -p api");
    assert!(check
        .invocation("RUSTFLAGS=-Dwarnings cargo check -p api")
        .is_some());
    assert!(check.invocation("cargo fmt --check").is_none());
}

/// #3570 live run: the task said "run `ls -la` in scratch-shell"; the operator
/// denied the execute in that pane, and the gate still demanded the command in
/// the model's own workspace. An execute sent to another pane is an attempt at
/// the check, exactly like a requested run_command, so the gate stands down
/// whether the operator allowed it or denied it. Other herdr_panes calls (a
/// write that does not run, a read) are not attempts.
#[test]
fn a_herdr_panes_execute_of_the_check_satisfies_the_gate_like_a_run_command() {
    let checks = vec![named_check("ls -la")];
    let call = |args: serde_json::Value| {
        vec![serde_json::json!({
            "role": "assistant",
            "tool_calls": [{"function": {"name": "herdr_panes", "arguments": args.to_string()}}]
        })]
    };
    let execute =
        call(serde_json::json!({"action":"execute","pane":"scratch-shell","text":"ls -la"}));
    assert_eq!(
        verify_gate_nudge(
            &checks,
            &commands_from_messages(&execute),
            &Default::default()
        ),
        None
    );
    for not_a_run in [
        serde_json::json!({"action":"write","pane":"scratch-shell","text":"ls -la"}),
        serde_json::json!({"action":"read","pane":"scratch-shell"}),
    ] {
        let messages = call(not_a_run);
        assert!(verify_gate_nudge(
            &checks,
            &commands_from_messages(&messages),
            &Default::default()
        )
        .is_some());
    }
}
