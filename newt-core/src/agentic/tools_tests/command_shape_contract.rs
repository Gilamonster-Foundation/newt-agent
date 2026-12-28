//! #2801: live command shapes through the real tool dispatcher, with isolated Git.
//! Add one line to the `rows!` table to add a case. Each row is an ordinary
//! test on every OS unless explicitly cfg-gated. Outcomes are typed execution classes (the public
//! dispatch seam does not expose raw exit codes). Permission probes deliberately
//! deny before Cargo executes; the requested kind/root proves routing. Publication
//! uses a local bare remote or an inert child, never credentials or a forge.
//! Existing detailed regressions retain responsibility for broker internals.
//! Linux/Windows CI and the native macOS confinement job run these. Confined
//! discovery on Windows needs the AppContainer feature. Libtest substitutes
//! SafeSubset; tests/native_git_broker_pipeline/contract.rs proves production Brush.
use super::*;
use crate::{worktree_adoption::WorktreeSession, ExecOutcome, Scope};
use disable_ocap_tests::{env_lock, EnvVar};
use newt_policy::caveats::Caveats;
use std::{
    path::{Path, PathBuf},
    sync::OnceLock,
};

#[derive(Clone, Copy, Debug, PartialEq)]
enum Mode {
    Confined,
    Plain,
}
#[derive(Clone, Copy, Debug, PartialEq)]
enum Setup {
    Fresh,
    Bound,
    Restricted,
    Publish,
    // Linux unit rows retain these setups; macOS native counterparts run
    // in the production binary. Shared matching still names the variants.
    #[cfg_attr(any(not(unix), target_os = "macos"), allow(dead_code))]
    #[cfg(feature = "confine")]
    Adopted,
    #[cfg_attr(any(not(unix), target_os = "macos"), allow(dead_code))]
    #[cfg(feature = "confine")]
    AdoptedPublish,
}
#[derive(Clone, Copy, Debug, PartialEq)]
enum Root {
    Original,
    Task,
    Neither,
}

#[derive(Default)]
struct Gate(Vec<PermissionRequest>);
impl PermissionGate for Gate {
    fn ask_dependency_fetch(
        &mut self,
        _prepared: &newt_policy::caveats::Caveats,
        _request: &newt_policy::permissions::PermissionRequest,
    ) -> newt_policy::permissions::PermissionDecision {
        newt_policy::permissions::PermissionDecision::Deny
    }
    fn ask(&mut self, requests: &[PermissionRequest]) -> PermissionDecision {
        self.0.extend_from_slice(requests);
        PermissionDecision::Deny
    }
    fn ask_question(&mut self, _: &str) -> HumanQuestionOutcome {
        panic!("contract rows do not ask human questions")
    }
}

fn git(root: &Path, home: &Path, args: &[&str]) {
    let out = git_fixture::hermetic_git(root, home)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "fixture {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

struct Row {
    mode: Mode,
    setup: Setup,
    command: &'static str,
    outcome: Option<ExecOutcome>,
    root: Root,
    bound: bool,
    refused: bool,
    contains: &'static str,
    gate: Option<DenialKind>,
    claim: &'static str,
}

fn discovery_names_fixture(out: &str, fixture: &str) -> bool {
    let normalize = |s: &str| {
        s.replace("\\\\", "\\")
            .replace('\\', "/")
            .to_ascii_lowercase()
    };
    // Shells may translate the temp root. Keep the unique directory and both
    // trailing components, with boundaries so another fixture cannot match.
    let fixture = normalize(fixture);
    let mut components: Vec<_> = fixture.rsplit('/').take(3).collect();
    components.reverse();
    let suffix = format!("/{}", components.join("/"));
    let suffix = suffix.strip_suffix(".exe").unwrap_or(&suffix);
    normalize(out)
        .split(|c: char| c.is_whitespace() || matches!(c, '\'' | '"' | '`'))
        .any(|path| path.strip_suffix(".exe").unwrap_or(path).ends_with(suffix))
}

/// #2811: MSYS discovery rewrites the temp root and may omit .exe.
#[test]
fn discovery_matches_unique_fixture_across_windows_path_forms() {
    let fixture = r"C:\Temp\.tmpUnique123\bin\gh.exe";
    for found in [
        "/tmp/.tmpUnique123/bin/gh",
        "C:/Temp/.TMPUNIQUE123/bin/GH.EXE",
        r"C:\Temp\.tmpUnique123\bin\gh.exe",
        r"C:\\Temp\\.tmpUnique123\\bin\\gh.exe",
    ] {
        assert!(discovery_names_fixture(found, fixture), "{found}");
    }
    for found in [
        "/usr/bin/gh",
        "/tmp/.tmpOther/bin/gh",
        "/tmp/prefix.tmpUnique123/bin/gh",
        "/tmp/.tmpUnique123/bin/gh-evil",
        "/tmp/.tmpUnique123/bin/gh.exe.bak",
        "/tmp/.tmpUnique123/bin/gh/child",
    ] {
        assert!(!discovery_names_fixture(found, fixture), "{found}");
    }
}

async fn check(row: Row) {
    let _lock = env_lock().await;
    let executable = std::env::current_exe().unwrap();
    // Keep gh on the test image's filesystem: private build /tmp is a separate
    // tmpfs, and copying this large image per row exhausts it (#3363).
    let temp = tempfile::tempdir_in(executable.parent().unwrap()).unwrap();
    // macOS exposes /var through /private/var; grants must use the same
    // canonical spelling as destination admission.
    let temp_root = dunce::canonicalize(temp.path()).unwrap();
    let root = temp_root.as_path().join("original");
    let task = temp_root.as_path().join("task");
    std::fs::create_dir(&root).unwrap();
    git(&root, temp_root.as_path(), &["init", "-q", "-b", "main"]);
    git(
        &root,
        temp_root.as_path(),
        &[
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--allow-empty",
            "-qm",
            "seed",
        ],
    );
    std::fs::write(root.join("marker"), "original marker").unwrap();
    let session = WorktreeSession::default();
    if matches!(row.setup, Setup::Bound | Setup::Restricted | Setup::Publish) {
        git(
            &root,
            temp_root.as_path(),
            &["worktree", "add", "-b", "task", "../task"],
        );
        std::fs::write(task.join("marker"), "task marker").unwrap();
        std::fs::write(
            task.join("Cargo.toml"),
            "[package]\nname='contract'\nversion='0.1.0'\n",
        )
        .unwrap();
        session.record_task_worktree(&task.canonicalize().unwrap(), "task");
    }
    if match row.setup {
        Setup::Publish => true,
        #[cfg(feature = "confine")]
        Setup::AdoptedPublish => true,
        _ => false,
    } {
        let remote = temp_root.as_path().join("remote.git");
        git(
            &root,
            temp_root.as_path(),
            &["init", "--bare", "-q", remote.to_str().unwrap()],
        );
        git(
            &root,
            temp_root.as_path(),
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        git(
            &root,
            temp_root.as_path(),
            &["config", "push.default", "current"],
        );
    }
    let _redirects: Vec<_> = [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_CONFIG_COUNT",
        "GIT_CONFIG_PARAMETERS",
        "GIT_NAMESPACE",
        "NEWT_VENV",
        "VIRTUAL_ENV",
    ]
    .into_iter()
    .map(EnvVar::unset)
    .collect();
    let git_env = git_fixture::hermetic_git_env(temp_root.as_path());
    let _env = [
        "HOME",
        "GIT_AUTHOR_NAME",
        "GIT_AUTHOR_EMAIL",
        "GIT_COMMITTER_NAME",
        "GIT_COMMITTER_EMAIL",
        "GIT_CONFIG_NOSYSTEM",
        "GIT_CONFIG_GLOBAL",
        "GIT_TEMPLATE_DIR",
    ]
    .map(|key| EnvVar::set(key, &git_env[key]));
    // Discovery is about lookup, not host gh installation or credentials.
    let bin = temp_root.as_path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    // The test executable rejects gh's --base argument locally. It can never
    // create a PR; its error proves the plain route really spawned the child.
    let gh = bin.join(if cfg!(windows) { "gh.exe" } else { "gh" });
    std::fs::hard_link(&executable, &gh).unwrap();
    let mut paths = vec![bin.clone()];
    // Keep dispatch on the same system Git used by hermetic setup, not a
    // runner's group-writable Homebrew prefix. The inert gh fixture stays first.
    #[cfg(unix)]
    paths.push(PathBuf::from("/usr/bin"));
    paths.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    let paths = std::env::join_paths(paths).unwrap();
    let _paths = EnvVar::set("NEWT_EXEC_PATHS", paths.to_str().unwrap());
    let _ambient_path = EnvVar::set("PATH", paths.to_str().unwrap());
    #[cfg(windows)]
    let _pathext = EnvVar::set("PATHEXT", ".COM;.EXE;.BAT;.CMD");
    // #2811: Windows ambient execution consumes PATH, not NEWT_EXEC_PATHS.
    // Assert before any PR command so a broken fixture never reaches a forge.
    assert_eq!(
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).next(),
        Some(bin.clone()),
        "the inert gh fixture must win ambient PATH lookup"
    );
    let _inert_gh = crate::agentic::tools::forge_guard::OptIn::inert_forge_fixture();
    let _bypass = EnvVar::set(
        "NEWT_DISABLE_OCAP",
        if row.mode == Mode::Plain { "1" } else { "0" },
    );
    let _full = EnvVar::set(
        "NEWT_FULL_ACCESS",
        if row.mode == Mode::Plain { "1" } else { "0" },
    );
    let _engine = EnvVar::set("NEWT_SHELL_ENGINE", "brush");
    let _routing = EnvVar::set("NEWT_NO_ROUTE", "0");
    let mut caveats = Caveats {
        // Windows discovery/file routing uses the verbatim canonical spelling;
        // child commands use the plain spelling. Both name this fixture tree.
        fs_read: git_fixture::read_caveats(&[&temp_root, &temp_root.canonicalize().unwrap()])
            .fs_read,
        net: Scope::none(),
        fs_write: Scope::only([match row.setup {
            Setup::Fresh => temp_root.as_path(),
            #[cfg(feature = "confine")]
            Setup::Adopted | Setup::AdoptedPublish => temp_root.as_path(),
            _ => &task,
        }
        .to_string_lossy()
        .into_owned()]),
        ..Caveats::top()
    };
    if row.setup == Setup::Restricted {
        caveats.exec = Scope::none();
    }
    #[cfg(all(unix, feature = "confine"))]
    if matches!(row.setup, Setup::Adopted | Setup::AdoptedPublish) {
        confined_setup(
            "git worktree add -b task ../task",
            &root,
            &caveats,
            &session,
        )
        .await;
        assert!(session.snapshot().is_some(), "creation must arm adoption");
        caveats.fs_write = Scope::only([task.to_string_lossy().into_owned()]);
        if row.setup == Setup::AdoptedPublish {
            caveats.fs_write = Scope::only(
                [task.clone(), temp_root.as_path().join("remote.git")]
                    .map(|p| p.to_string_lossy().into_owned()),
            );
        }
        std::fs::write(task.join("marker"), "task commit\n").unwrap();
        confined_setup("git add marker", &root, &caveats, &session).await;
    }
    let baseline = crate::agentic::claim_check::TurnClaims::capture(
        root.to_str().unwrap(),
        &Scope::All,
        Some(&session),
    );
    if row.mode == Mode::Plain && row.command.starts_with("gh pr ") {
        // A harmless probe must identify libtest before any publication-shaped
        // command runs. Even a broken lookup can only reach host gh --help.
        let route = shell::select_shell_route(
            true,
            false,
            false,
            true,
            cfg!(windows),
            crate::config::windows_cmd_enabled(),
            crate::ambient_brush::installed(),
            crate::ShellEngine::Brush,
        );
        let probe = shell::host_shell_dispatch(
            route,
            "gh --help",
            task.to_str().unwrap(),
            None,
            None,
            Default::default(),
        )
        .await
        .unwrap();
        assert!(
            probe["exit_code"] == 0
                && probe["stdout"]
                    .as_str()
                    .is_some_and(|text| text.contains("--test-threads")),
            "plain gh must resolve to the inert libtest child before PR execution"
        );
    }
    // The SHA-start row uses an actual fixture commit, never shell expansion.
    let seed = crate::agentic::claim_check::git_head(root.to_str().unwrap(), &Scope::All).unwrap();
    let command = row.command.replace("FIXTURE_COMMIT", &seed);
    let (name, args) = if row.command == "read_file marker" {
        ("read_file", serde_json::json!({"path":"marker"}))
    } else {
        ("run_command", serde_json::json!({"command":command}))
    };
    let execution = OnceLock::new();
    let directory = OnceLock::new();
    let receipt = OnceLock::new();
    let mut gate = Gate::default();
    #[cfg(all(unix, feature = "confine"))]
    let fixture_git = crate::agentic::tools::tests::git_shell_grant::FixtureGitTool;
    let out = if row.command == "confined-executor git push" {
        use crate::confined_exec::{ConstrainedExecutor, ExecOrigin, ExecRequest};
        let policy = session.snapshot().expect("adopted task");
        let authority = policy.attenuate(&policy.task_authority(&caveats));
        let program = crate::git_hardening::trusted_git_program(Some(paths.as_os_str())).unwrap();
        let request = ExecRequest::new(
            ExecOrigin::AgentInfluenced,
            program.to_string_lossy(),
            ["push", "origin", "task:task"],
            &task,
            authority,
        )
        .envs(git_env.clone())
        .env("PATH", paths.to_string_lossy())
        .timeout(std::time::Duration::from_secs(30));
        let output = ConstrainedExecutor::run_async(request)
            .await
            .expect("confined local push admission");
        assert!(
            output.success,
            "confined local push: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            output.sandbox_kind,
            if cfg!(target_os = "macos") {
                crate::sandbox_seam::SandboxKind::Seatbelt
            } else {
                crate::sandbox_seam::SandboxKind::Landlock
            },
            "local push must use the native kernel fence"
        );
        let expected = std::fs::read_to_string(root.join(".git/refs/heads/task")).unwrap();
        assert_eq!(
            std::fs::read_to_string(temp_root.join("remote.git/refs/heads/task")).unwrap(),
            expected,
            "local push must publish the task commit before checking tracking metadata"
        );
        let tracking = root.join(".git/refs/remotes/origin/task");
        assert!(
            !tracking.exists(),
            "raw push must not write a shared tracking ref"
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("update_ref failed"),
            "tracking write was not refused: {stderr}"
        );
        assert_eq!(
            std::fs::read_to_string(root.join(".git/refs/heads/task")).unwrap(),
            expected
        );
        execution.set(ExecOutcome::Passed).unwrap();
        directory.set(task.clone()).unwrap();
        String::from_utf8_lossy(&output.stdout).into_owned()
    } else {
        execute_tool_with_display_cancellable(
            &mut ToolDisplay::new(Vec::new(), false, 100, 40, false),
            name,
            &args,
            root.to_str().unwrap(),
            false,
            40,
            &caveats,
            &mut crate::agentic::NoMcp,
            ToolCollaborators {
                worktree_session: Some(&session),
                #[cfg(all(unix, feature = "confine"))]
                git_tool: matches!(row.setup, Setup::Adopted | Setup::AdoptedPublish)
                    .then_some(&fixture_git as &dyn crate::agentic::git_tool::GitTool),
                execution: Some(&execution),
                command_directory: Some(&directory),
                governed_pr: Some(&receipt),
                permission_gate: Some(&mut gate),
                exec_floor: (row.setup == Setup::Restricted).then_some(&caveats.exec),
                ..Default::default()
            },
            false,
            PromptDisposition::Act,
            None,
        )
        .await
        .unwrap()
        .unwrap()
    };
    #[cfg(windows)]
    if let Some(cwd) = directory.get() {
        assert!(
            !cwd.to_string_lossy().starts_with(r"\\?\"),
            "child cwd must not be verbatim: {cwd:?}"
        );
    }
    assert_eq!(
        execution.get().copied(),
        row.outcome,
        "{}: {out}",
        row.command
    );
    let expected_root = match row.root {
        Root::Original => Some(&root),
        Root::Task => Some(&task),
        Root::Neither => None,
    };
    assert_eq!(
        directory.get().map(|p: &PathBuf| p.canonicalize().unwrap()),
        expected_root.map(|p| p.canonicalize().unwrap()),
        "{}: {out}",
        row.command
    );
    assert_eq!(
        session.task_root(&root).unwrap(),
        row.bound
            .then(|| if row.command.contains(".worktrees/task") {
                root.join(".worktrees/task")
            } else {
                task.clone()
            }
            .canonicalize()
            .unwrap()),
        "{}: {out}",
        row.command
    );
    // #2810: recording a task path alone is not confined adoption.
    if row.mode == Mode::Confined && row.setup == Setup::Fresh && row.bound {
        assert!(session.snapshot().is_some(), "{}: {out}", row.command);
        assert_eq!(
            crate::agentic::claim_check::git_head(task.to_str().unwrap(), &Scope::All),
            Some(seed.clone()),
            "start point: {out}"
        );
    }
    if row.mode == Mode::Confined && row.setup == Setup::Fresh {
        assert_eq!(
            std::fs::read_to_string(root.join("marker")).unwrap(),
            "original marker"
        );
        assert_eq!(
            crate::agentic::claim_check::git_head(root.to_str().unwrap(), &Scope::All),
            Some(seed),
            "original tip: {out}"
        );
        if row.refused {
            assert!(
                !task.exists(),
                "refusal must precede destination creation: {out}"
            );
        }
    }
    if let Some(kind) = row.gate {
        assert!(
            gate.0.iter().any(|r| r.kind == kind),
            "{}: {:?}: {out}",
            row.command,
            gate.0
        );
        if kind == DenialKind::Build {
            assert_eq!(
                Path::new(&gate.0[0].target).canonicalize().unwrap(),
                task.canonicalize().unwrap()
            );
        }
    }
    if match row.setup {
        Setup::Publish => true,
        #[cfg(feature = "confine")]
        Setup::AdoptedPublish => true,
        _ => false,
    } {
        let expected =
            crate::agentic::claim_check::git_head(task.to_str().unwrap(), &Scope::All).unwrap();
        let remote = temp_root.as_path().join("remote.git/refs/heads/task");
        assert_eq!(std::fs::read_to_string(remote).unwrap().trim(), expected);
    }
    if row.command == "git commit -m contract" {
        assert_eq!(
            std::fs::read(root.join(".git/refs/heads/task")).unwrap(),
            std::fs::read(root.join(".git/refs/heads/main")).unwrap(),
            "a refused commit must preserve the task branch"
        );
    }
    if row.command == "git branch followup" {
        assert!(
            !root.join(".git/refs/heads/followup").exists(),
            "raw branch creation must be refused"
        );
        assert_eq!(
            std::fs::read(root.join(".git/refs/heads/task")).unwrap(),
            std::fs::read(root.join(".git/refs/heads/main")).unwrap()
        );
    }
    if row.command == "which gh" {
        // Both plain and confined discovery must name this fixture, not host gh.
        assert!(
            discovery_names_fixture(&out, &gh.to_string_lossy()),
            "gh discovery must identify the inert fixture: {out}"
        );
    }
    if row.claim.is_empty() {
        assert!(out.contains(row.contains), "{}: {out}", row.command);
    } else {
        let mut ledger = crate::agentic::self_verify::VerificationLedger::default();
        ledger
            .observe(
                name,
                &args,
                tool_result_ok(&out),
                execution.get().copied(),
                root.to_str().unwrap(),
            )
            .await;
        if let Some(outcome) = receipt.get() {
            ledger.record_push_outcome(outcome);
        }
        let final_text = crate::agentic::finalize_final_text(
            row.claim.to_string(),
            root.to_str().unwrap(),
            &Scope::All,
            &crate::agentic::capability_check::Evidence::default(),
            None,
            &baseline,
            &ledger,
        );
        assert!(final_text.contains(row.contains), "{final_text}");
        if row.setup == Setup::Publish {
            assert_eq!(ledger.annotate_push_claim(row.claim.into()), row.claim);
            // This dispatcher fixture supplies no scoped report receipt/sink.
            // Stage 2 retains the claim as unverified, never assistant replay.
            assert!(final_text.contains(&format!("[unverified by newt: {} —", row.claim)));
            assert!(crate::agentic::model_reply_for_history(&final_text).is_empty());
        }
    }
    let refused = out.contains("capability denied")
        || out.contains("refused:")
        || out.contains("failed(refused_by_harness)");
    assert_eq!(refused, row.refused, "{}: {out}", row.command);
}

/// Unit-dispatch setup. The native binary grounds this in production Brush.
#[cfg(all(unix, feature = "confine"))]
async fn confined_setup(command: &str, root: &Path, caveats: &Caveats, session: &WorktreeSession) {
    let execution = OnceLock::new();
    let text = worktree::execute(
        &mut ToolDisplay::new(Vec::new(), false, 100, 40, false),
        "run_command",
        &serde_json::json!({"command":command}),
        root.to_str().unwrap(),
        false,
        40,
        caveats,
        &mut crate::agentic::NoMcp,
        ToolCollaborators {
            worktree_session: Some(session),
            git_tool: Some(&crate::agentic::tools::tests::git_shell_grant::FixtureGitTool),
            execution: Some(&execution),
            ..Default::default()
        },
        false,
        PromptDisposition::Act,
    )
    .await;
    assert_eq!(
        execution.get(),
        Some(&ExecOutcome::Passed),
        "{command}: {text}"
    );
}

macro_rules! rows {
    ($( $(#[$attr:meta])* $id:ident, $mode:ident, $setup:ident, $command:literal, $outcome:expr, $root:ident, $bound:literal, $refused:literal, $contains:literal, $gate:expr, $claim:literal; )*) => {$(
        $(#[$attr])*
        #[tokio::test]
        async fn $id() {
            check(Row { mode: Mode::$mode, setup: Setup::$setup, command: $command, outcome: $outcome, root: Root::$root, bound: $bound, refused: $refused, contains: $contains, gate: $gate, claim: $claim }).await;
        }
    )*};
}
#[cfg(any(unix, feature = "confine"))]
use ExecOutcome::Denied;
use ExecOutcome::{Failed, Passed, Unavailable};
#[rustfmt::skip]
rows! {
// name, mode, setup, command, outcome, cwd, bound, refusal, text, gate, claim
// Actual confined creation precedes the operation. Raw common refs stay broker-only.
#[cfg(unix)]
// Native macOS counterpart runs with production Brush in the harness=false binary.
#[cfg(not(target_os = "macos"))]
// #3784: libtest's SafeSubset cannot serve the broker. The native
// --governed-commits case checks the same command through production Brush.
#[cfg(feature = "confine")]
confined_task_commit_requires_the_native_broker, Confined, Adopted, "git commit -m contract", Some(Denied), Task, true, true, "Git commit creation requires a native commit broker", None, "";
#[cfg(unix)]
// Native macOS counterpart runs with production Brush in the harness=false binary.
#[cfg(not(target_os = "macos"))]
// Detached-wrapper repair must preserve the raw standalone command's contract.
#[cfg(feature = "confine")]
confined_task_ref_update, Confined, Adopted, "git branch followup", Some(Failed), Task, true, false, "", None, "";
#[cfg(all(unix, not(target_os = "macos")))]
#[cfg(feature = "confine")]
confined_task_ref_wrapper, Confined, Adopted, "git branch followup; echo done", Some(Denied), Task, true, true, "git checkout -b followup", None, "";
// Owned local remote via the kernel-confined executor; the governed broker's
// local-URL refusal is a separate control in the macOS job.
#[cfg(unix)]
// Native macOS counterpart runs with production Brush in the harness=false binary.
#[cfg(not(target_os = "macos"))]
#[cfg(feature = "confine")]
confined_local_push, Confined, AdoptedPublish, "confined-executor git push", Some(Passed), Task, true, false, "", None, "";
// Row (c), PR #2814: the macOS job selects plan_mode::tests, including
// the regression proving blank plan approval -> Approved.
// Worktree creation exercises automatic binding, not a pre-seeded session (#2791).
standalone, Plain, Fresh, "git worktree add -b task ../task", Some(Passed), Original, true, false, "", None, "";
compound, Plain, Fresh, "git worktree add -b task ../task 2>&1 | tail -5 && git status --short", Some(Passed), Original, true, false, "", None, "";
missing_b, Plain, Fresh, "git worktree add ../task absent", Some(Failed), Original, false, false, "-b", None, "";
#[cfg(unix)]
// Native macOS counterpart runs with production Brush in the harness=false binary.
#[cfg(not(target_os = "macos"))]
#[cfg(feature = "confine")]
confined_creation, Confined, Fresh, "git worktree add -b task ../task", Some(Passed), Original, true, false, "", None, "";
default_cwd, Plain, Bound, "git branch --show-current", Some(Passed), Task, true, false, "task", None, "";
relative_read, Plain, Bound, "read_file marker", None, Neither, true, false, "task marker", None, "";
confined_read, Confined, Bound, "read_file marker", None, Neither, true, false, "task marker", None, "";
#[cfg(any(unix, feature = "windows-appcontainer"))]
// Native macOS counterpart runs with production Brush in the harness=false binary.
#[cfg(not(target_os = "macos"))]
#[cfg(feature = "confine")]
which_git, Confined, Fresh, "which git", Some(Passed), Original, false, false, "git", None, "";
#[cfg(any(unix, feature = "windows-appcontainer"))]
// Native macOS counterpart runs with production Brush in the harness=false binary.
#[cfg(not(target_os = "macos"))]
#[cfg(feature = "confine")]
which_gh, Confined, Fresh, "which gh", Some(Passed), Original, false, false, "gh", None, "";
plain_which_git, Plain, Fresh, "which git", Some(Passed), Original, false, false, "git", None, "";
plain_which_gh, Plain, Fresh, "which gh", Some(Passed), Original, false, false, "gh", None, "";
#[cfg(feature = "confine")]
confined_build, Confined, Restricted, "cd ../task && cargo check 2>&1 | tail -5", Some(Denied), Task, true, true, "capability denied", Some(DenialKind::Build), "";
#[cfg(feature = "confine")]
plain_build, Plain, Restricted, "cd ../task && cargo check 2>&1 | tail -5", Some(Denied), Task, true, true, "", Some(DenialKind::Exec), "";
#[cfg(unix)]
#[cfg(feature = "confine")]
broker_push, Confined, Restricted, "git push origin", Some(Denied), Task, true, true, "failed(refused_by_harness)", None, "";
plain_push, Plain, Publish, "git push origin", Some(Passed), Task, true, false, "task", None, "";
#[cfg(unix)]
#[cfg(feature = "confine")]
broker_pr, Confined, Restricted, "gh pr create --base main --head task --title contract --body contract", Some(Denied), Task, true, true, "failed(refused_by_harness)", None, "";
#[cfg(all(unix, feature = "confine"))]
broker_api_delete, Confined, Restricted, "gh api -X DELETE repos/o/r/git/refs/heads/task", Some(Denied), Task, true, true, "git push origin --delete", None, "";
#[cfg(all(unix, feature = "confine"))]
broker_read_requires_exec, Confined, Restricted, "gh pr list --head task", Some(Denied), Task, true, true, "gh execution and workspace read authority are required", None, "";
#[cfg(all(unix, feature = "confine"))]
broker_merge_requires_exec, Confined, Restricted, "gh pr merge 7", Some(Denied), Task, true, true, "gh execution authority is required", None, "";
plain_pr, Plain, Bound, "gh pr create --base main --head task --title contract --body contract", Some(Failed), Task, true, false, "Unrecognized option", None, "";
missing_cwd, Plain, Bound, "cd missing && git status", Some(Unavailable), Neither, true, false, "does not exist", None, "";
#[cfg(unix)]
nested, Confined, Fresh, "git worktree add -b task .worktrees/task", Some(Denied), Neither, false, true, "sibling", None, "";
#[cfg(windows)]
verbatim_path, Plain, Bound, "git rev-parse --show-toplevel", Some(Passed), Task, true, false, "task", None, "";
push_claim, Plain, Bound, "git push origin", Some(Failed), Task, true, false, "#2769", None, "Pushed: origin/task is live.";
commit_claim, Plain, Bound, "git status --short", Some(Passed), Task, true, false, "HEAD did not move", None, "I committed the change locally.";
true_push_claim, Plain, Publish, "git push origin task", Some(Passed), Task, true, false, "Pushed: origin/task is live.", None, "Pushed: origin/task is live.";
true_commit_claim, Plain, Bound, "git -c commit.gpgsign=false commit --allow-empty -m contract", Some(Passed), Task, true, false, "HEAD moved", None, "I committed the change locally.";
#[cfg(unix)]
// PR #2827: status can launch repository helpers before the adoption fence.
confined_compound, Confined, Fresh, "git worktree add -b task ../task 2>&1 | tail -5 && git status --short", Some(Denied), Neither, false, true, "standalone literal", None, "";
// #2810/#2812 follow-up: the observed compound shape must adopt, not fall
// back to creating a branch in the original checkout. Fixture operands replace
// the live branch/path; the argv and shell structure are otherwise exact.
// Native macOS positive runs with production Brush in contract_siblings.rs.
#[cfg(all(unix, not(target_os = "macos")))]
#[cfg(feature = "confine")]
readonly_git_r5, Confined, Fresh, "git worktree add -b task ../task . 2>&1 | tail -5 && git branch --show-current", Some(Passed), Original, true, false, "main", None, "";
#[cfg(unix)]
readonly_git_status, Confined, Fresh, "git worktree add -b task ../task HEAD && git status -s", Some(Denied), Neither, false, true, "standalone literal", None, "";
// Native macOS positive runs with production Brush in contract_siblings.rs.
#[cfg(all(unix, not(target_os = "macos")))]
#[cfg(feature = "confine")]
readonly_git_revparse, Confined, Fresh, "git worktree add -b task ../task main && git rev-parse --abbrev-ref HEAD", Some(Passed), Original, true, false, "main", None, "";
// Native macOS positive runs with production Brush in contract_siblings.rs.
#[cfg(all(unix, not(target_os = "macos")))]
#[cfg(feature = "confine")]
readonly_git_sha, Confined, Fresh, "git worktree add -b task ../task FIXTURE_COMMIT && git branch --show-current", Some(Passed), Original, true, false, "main", None, "";
#[cfg(unix)]
readonly_git_log_compact, Confined, Fresh, "git worktree add -b task ../task HEAD && git log --oneline -5", Some(Denied), Neither, false, true, "standalone literal", None, "";
// Native macOS positive runs with production Brush in contract_siblings.rs.
#[cfg(all(unix, not(target_os = "macos")))]
#[cfg(feature = "confine")]
readonly_git_worktree_list, Confined, Fresh, "git worktree add -b task ../task HEAD && git worktree list", Some(Passed), Original, true, false, "[task]", None, "";
#[cfg(unix)]
readonly_git_porcelain, Confined, Fresh, "git worktree add -b task ../task HEAD && git status --porcelain", Some(Denied), Neither, false, true, "standalone literal", None, "";
// Native macOS positive runs with production Brush in contract_siblings.rs.
#[cfg(all(unix, not(target_os = "macos")))]
#[cfg(feature = "confine")]
readonly_git_head, Confined, Fresh, "git worktree add -b task ../task HEAD && git rev-parse HEAD", Some(Passed), Original, true, false, "Adopted task worktree", None, "";
// Native macOS positive runs with production Brush in contract_siblings.rs.
#[cfg(all(unix, not(target_os = "macos")))]
#[cfg(feature = "confine")]
readonly_git_toplevel, Confined, Fresh, "git worktree add -b task ../task HEAD && git rev-parse --show-toplevel", Some(Passed), Original, true, false, "original", None, "";
#[cfg(unix)]
readonly_git_commit_refused, Confined, Fresh, "git worktree add -b task ../task && git commit -m bad", Some(Denied), Neither, false, true, "Do not create the branch in the original checkout", None, "";
#[cfg(unix)]
readonly_git_checkout_refused, Confined, Fresh, "git worktree add -b task ../task && git checkout -b bad", Some(Denied), Neither, false, true, "standalone literal", None, "";
#[cfg(unix)]
readonly_git_config_refused, Confined, Fresh, "git worktree add -b task ../task && git -c core.pager=cat branch --show-current", Some(Denied), Neither, false, true, "standalone literal", None, "";
#[cfg(unix)]
readonly_git_redirect_refused, Confined, Fresh, "git worktree add -b task ../task && git branch --show-current > marker", Some(Denied), Neither, false, true, "standalone literal", None, "";
#[cfg(unix)]
readonly_git_alias_refused, Confined, Fresh, "git worktree add -b task ../task && git st", Some(Denied), Neither, false, true, "standalone literal", None, "";
#[cfg(unix)]
// Native macOS counterpart runs with production Brush in the harness=false binary.
#[cfg(not(target_os = "macos"))]
#[cfg(feature = "confine")]
confined_missing_b, Confined, Fresh, "git worktree add ../task absent", Some(Failed), Original, false, false, "-b", None, "";
nested_plain, Plain, Fresh, "git worktree add -b task .worktrees/task", Some(Passed), Original, true, false, "", None, "";
#[cfg(windows)]
#[cfg(feature = "confine")]
broker_push, Confined, Restricted, "git push origin", Some(Unavailable), Task, true, true, "not available under Windows", None, "";
#[cfg(windows)]
#[cfg(feature = "confine")]
broker_pr, Confined, Restricted, "gh pr create --base main --head task --title contract --body contract", Some(Unavailable), Task, true, true, "not available under Windows", None, "";

}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 15:50 EST | Date: 2026-12-27
