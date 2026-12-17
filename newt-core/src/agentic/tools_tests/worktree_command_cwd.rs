//! #2780: task cwd routing through the actual dispatch boundary, portable to Windows.
use super::*;
use crate::agentic::tools::disable_ocap_tests::{env_lock, EnvVar};
use crate::worktree_adoption::{AdoptedWorktree, WorktreeSession};

#[derive(Default)]
struct Notices(Vec<String>);
impl ToolPresentation for Notices {
    fn preview(&mut self, text: &str, _: usize) {
        self.0.push(text.into());
    }
    fn document(&mut self, _: &str) {}
    fn override_result(&mut self, _: String) {}
}

/// #3268: metadata loss must not turn an adopted task into an original-checkout
/// command. The injected resolver models the reciprocal-link check without I/O.
#[tokio::test]
async fn task_cwd_3268_invalid_binding_refuses_default_commands() {
    use crate::worktree_adoption::tests::{policy_fixture, TASK_ROOT};
    let original = PathBuf::from("original");
    let task = PathBuf::from("task`[bound]");
    let session = WorktreeSession::default();
    session.record_task_worktree(&task, "task");
    session.adopt(policy_fixture(original.clone(), task.clone()));
    TASK_ROOT
        .scope(std::cell::RefCell::new(Some(task.clone())), async {
            for name in ["run_command", "bash", "build_exec", "lifecycle"] {
                let args = serde_json::json!({"command": "git log --oneline -1"});
                let project = || {
                    shell::command_args_with_default_cwd(
                        name,
                        &args,
                        original.to_str().unwrap(),
                        Some(Path::new("operator-default")),
                        Some(&session),
                    )
                };
                let key = shell::command_cwd_key(name).unwrap();
                assert_eq!(project().unwrap()[key], task.to_str().unwrap());
                TASK_ROOT.with(|root| *root.borrow_mut() = None);
                let error = project().expect_err("invalid binding must not fall back");
                assert!(error.contains(&task_path_literal(&task)), "{error}");
                assert!(error.contains("reciprocal Git metadata"), "{error}");
                TASK_ROOT.with(|root| *root.borrow_mut() = Some(task.clone()));
            }
            TASK_ROOT.with(|root| *root.borrow_mut() = None);
            let args = serde_json::json!({"command": "git log --oneline -1"});
            assert!(
                shell::command_args_with_default_cwd(
                    "run_command",
                    &args,
                    original.to_str().unwrap(),
                    None,
                    Some(&session)
                )
                .is_err(),
                "no operator default must not fall back to the original either"
            );
            assert!(crate::agentic::selected_target::root(
                original.to_str().unwrap(),
                Some(&session)
            )
            .is_err());
            assert!(crate::agentic::progress_workspace_state(
                "run_command",
                &serde_json::json!({"command": "echo changed > marker"}),
                original.to_str().unwrap(),
                &crate::Scope::none(),
                Some(&session),
            )
            .await
            .is_none());
            session.lift();
            assert_eq!(
                crate::agentic::selected_target::root(original.to_str().unwrap(), Some(&session))
                    .unwrap(),
                original
            );
        })
        .await;
}

/// #3268: dispatch reports unavailable before any tool or permission prompt.
/// Metadata and adoption are in memory; deny-all scopes require no filesystem I/O.
#[tokio::test]
async fn task_cwd_3268_dispatch_stops_on_invalid_binding() {
    use crate::worktree_adoption::tests::{policy_fixture, TASK_ROOT};
    let _lock = env_lock().await;
    let _ocap = EnvVar::unset("NEWT_DISABLE_OCAP");
    let original = PathBuf::from("original");
    let task = PathBuf::from("task`[bound]");
    let session = WorktreeSession::default();
    session.adopt(policy_fixture(original.clone(), task.clone()));
    TASK_ROOT
        .scope(std::cell::RefCell::new(None), async {
            for name in [
                "run_command",
                "bash",
                "build_exec",
                "lifecycle",
                "read_file",
                "write_file",
            ] {
                let mut notices = Notices::default();
                let outcome = std::sync::OnceLock::new();
                let directory = std::sync::OnceLock::new();
                let result = execute(
                    &mut notices,
                    name,
                    &serde_json::json!({"command": "git log --oneline -1", "path": "marker"}),
                    original.to_str().unwrap(),
                    false,
                    40,
                    &Caveats {
                        fs_read: crate::Scope::none(),
                        fs_write: crate::Scope::none(),
                        exec: crate::Scope::none(),
                        ..Caveats::top()
                    },
                    &mut crate::agentic::NoMcp,
                    ToolCollaborators {
                        worktree_session: Some(&session),
                        execution: Some(&outcome),
                        command_directory: Some(&directory),
                        ..Default::default()
                    },
                    false,
                    PromptDisposition::Act,
                )
                .await;
                assert!(
                    result.contains(&task_path_literal(&task)),
                    "{name}: {result}"
                );
                assert!(
                    result.contains("reciprocal Git metadata"),
                    "{name}: {result}"
                );
                assert!(result.contains("no command was run"), "{name}: {result}");
                assert_eq!(
                    outcome.get(),
                    Some(&crate::ExecOutcome::Unavailable),
                    "{name}: {result}"
                );
                assert!(directory.get().is_none() && notices.0.is_empty());
            }
        })
        .await;
}

/// #3268: verified detached creation has a task root even without a branch hint.
#[tokio::test]
async fn task_cwd_3268_detached_creation_uses_adopted_root() {
    use crate::worktree_adoption::tests::{policy_fixture, TASK_ROOT};
    let original = PathBuf::from("original");
    let task = PathBuf::from("detached-task");
    let mut policy = policy_fixture(original.clone(), task.clone());
    policy.task_branch = None;
    let session = WorktreeSession::default();
    record_verified_creation(&session, policy, false);
    TASK_ROOT
        .scope(std::cell::RefCell::new(Some(task.clone())), async {
            let args = serde_json::json!({"command": "git log --oneline -1"});
            let projected = shell::command_args_with_default_cwd(
                "run_command",
                &args,
                original.to_str().unwrap(),
                None,
                Some(&session),
            )
            .unwrap();
            assert_eq!(projected["cwd"], task.to_str().unwrap());
        })
        .await;
}

/// #3254: replay redundant creation at the dispatch boundary with in-memory
/// adoption state. No child, filesystem fixture, or presentation notice is needed.
#[tokio::test]
async fn worktree_creation_3254_bound_task_is_a_quiet_result() {
    let _lock = env_lock().await;
    let _ocap = EnvVar::unset("NEWT_DISABLE_OCAP");
    let original = PathBuf::from("original");
    let policy = crate::worktree_adoption::tests::policy_fixture(
        original.clone(),
        PathBuf::from("task`[bound]"),
    );
    let session = WorktreeSession::default();
    session.adopt(policy.clone());
    for command in [
        "git worktree add ../dir branch",
        "git worktree add -b branch repo/dir 2>&1 || echo \"Trying alternative approach\"",
        "git worktree add repo/dir branch",
        "git worktree add --detach repo/dir branch 2>&1",
        "git worktree add repo/dir branch 2>&1; echo \"exit: $?\"",
        "git worktree add -b branch ../dir main",
    ] {
        let mut notices = Notices::default();
        let outcome = std::sync::OnceLock::new();
        let directory = std::sync::OnceLock::new();
        let result = execute(
            &mut notices,
            "run_command",
            &serde_json::json!({"command": command}),
            original.to_str().unwrap(),
            false,
            40,
            &Caveats {
                fs_read: crate::Scope::none(),
                fs_write: crate::Scope::none(),
                exec: crate::Scope::none(),
                ..Caveats::top()
            },
            &mut crate::agentic::NoMcp,
            ToolCollaborators {
                worktree_session: Some(&session),
                execution: Some(&outcome),
                command_directory: Some(&directory),
                ..Default::default()
            },
            false,
            PromptDisposition::Act,
        )
        .await;
        assert!(
            result.contains(&super::task_path_literal(&policy.worktree)),
            "{command}: {result}"
        );
        assert!(
            result.contains("Commands default there and stop if the binding is unavailable"),
            "{result}"
        );
        assert!(result.contains("No command was run"), "{result}");
        assert!(!result.contains("git worktree add"), "{result}");
        assert!(!result.contains("capability denied"), "{result}");
        assert_eq!(outcome.get(), None, "no execution to classify: {result}");
        assert!(directory.get().is_none() && notices.0.is_empty());
        assert_eq!(session.snapshot().unwrap().worktree, policy.worktree);
    }
}

/// #3254: unavailable session state cannot be repaired by changing command
/// syntax; an unverifiable batch in an available session still gets that advice.
#[tokio::test]
async fn worktree_creation_3254_unavailable_and_unverifiable_are_distinct() {
    let _lock = env_lock().await;
    let _ocap = EnvVar::unset("NEWT_DISABLE_OCAP");
    let session = WorktreeSession::default();
    for active in [None, Some(&session)] {
        let mut notices = Notices::default();
        let outcome = std::sync::OnceLock::new();
        let directory = std::sync::OnceLock::new();
        let result = execute(
            &mut notices,
            "run_command",
            &serde_json::json!({"command": "git worktree add -b task ../task && touch source.rs"}),
            "original",
            false,
            40,
            &Caveats::top(),
            &mut crate::agentic::NoMcp,
            ToolCollaborators {
                worktree_session: active,
                execution: Some(&outcome),
                command_directory: Some(&directory),
                ..Default::default()
            },
            false,
            PromptDisposition::Act,
        )
        .await;
        assert!(result.contains("capability denied"), "{result}");
        assert_eq!(outcome.get(), Some(&crate::ExecOutcome::Denied));
        assert!(directory.get().is_none() && notices.0.is_empty());
        if active.is_none() {
            assert!(
                result.contains("no worktree session is available"),
                "{result}"
            );
            assert!(!result.contains("git worktree add"), "{result}");
        } else {
            assert!(
                result.contains("cannot verify this worktree creation"),
                "{result}"
            );
            assert!(result.contains("standalone literal command"), "{result}");
        }
    }
}

fn fixture() -> (tempfile::TempDir, AdoptedWorktree) {
    let (temp, policy, _) = crate::worktree_adoption::tests::fixture(false);
    crate::worktree_adoption::tests::link(&policy);
    // Git metadata uses repository-relative locators, not Rust's Windows
    // canonical/verbatim API spelling (which Git treats as non-local).
    std::fs::write(
        policy.worktree.join(".git"),
        "gitdir: ../main/.git/worktrees/task\n",
    )
    .unwrap();
    std::fs::write(
        temp.path().join("main/.git/worktrees/task/gitdir"),
        "../../../../task/.git\n",
    )
    .unwrap();
    std::fs::create_dir_all(temp.path().join("main/.git/refs/heads")).unwrap();
    std::fs::write(
        temp.path().join("main/.git/worktrees/task/HEAD"),
        "ref: refs/heads/task\n",
    )
    .unwrap();
    (temp, policy)
}

async fn call(
    session: &WorktreeSession,
    root: &Path,
    name: &str,
    args: serde_json::Value,
    caveats: &Caveats,
) -> (String, Option<PathBuf>, Vec<String>) {
    let directory = std::sync::OnceLock::new();
    let mut notices = Notices::default();
    let result = execute(
        &mut notices,
        name,
        &args,
        root.to_str().unwrap(),
        false,
        40,
        caveats,
        &mut crate::agentic::NoMcp,
        ToolCollaborators {
            worktree_session: Some(session),
            command_directory: Some(&directory),
            ..Default::default()
        },
        false,
        PromptDisposition::Act,
    )
    .await;
    (result, directory.into_inner(), notices.0)
}

/// Real directories and a symlink ground the wrapped route's cwd checks at dispatch.
#[cfg(all(unix, feature = "confine"))]
#[tokio::test]
async fn issue_3675_wrapped_build_requires_an_existing_authorized_cwd() {
    let _lock = env_lock().await;
    let _ocap = EnvVar::unset("NEWT_DISABLE_OCAP");
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    let outside = temp.path().join("outside");
    std::fs::create_dir(&workspace).unwrap();
    std::fs::create_dir(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, workspace.join("link")).unwrap();
    let session = WorktreeSession::default();
    let caveats = Caveats {
        fs_write: crate::Scope::only([workspace.to_string_lossy().into_owned()]),
        exec: crate::Scope::none(),
        ..Caveats::top()
    };
    for (dir, reason) in [
        ("../outside", "build authority requires the directory"),
        ("/", "build authority requires the directory"),
        ("link", "build authority requires the directory"),
        ("missing", "does not exist"),
    ] {
        let args = serde_json::json!({"command": format!("cd {dir} && cargo test")});
        let (out, _, _) = call(&session, &workspace, "run_command", args, &caveats).await;
        assert!(
            out.contains(reason) && out.contains("no command ran"),
            "{dir}: {out}"
        );
    }
}

/// #2780: plain Git runs in the bound task checkout; explicit selection wins,
/// lift restores the original, and both operator/model see exactly one notice.
#[tokio::test]
async fn shell_task_cwd_2780_actual_git_and_lift() {
    let _lock = env_lock().await;
    let _bypass = EnvVar::set("NEWT_DISABLE_OCAP", "1");
    let _venv = EnvVar::unset("NEWT_VENV");
    let _virtual = EnvVar::unset("VIRTUAL_ENV");
    let _git_env: Vec<_> = [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_CONFIG",
        "GIT_CONFIG_COUNT",
        "GIT_CONFIG_PARAMETERS",
        "GIT_NAMESPACE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_CEILING_DIRECTORIES",
    ]
    .iter()
    .map(|name| EnvVar::unset(name))
    .collect();
    let _system = EnvVar::set("GIT_CONFIG_NOSYSTEM", "1");
    let (temp, policy) = fixture();
    let original = temp.path().join("main").canonicalize().unwrap();
    let empty = temp.path().join("empty-config");
    std::fs::write(&empty, "").unwrap();
    let _global = EnvVar::set("GIT_CONFIG_GLOBAL", empty.to_str().unwrap());
    let session = WorktreeSession::default();
    let args = || serde_json::json!({"command":"git branch --show-current"});
    let (out, cwd, notices) =
        call(&session, &original, "run_command", args(), &Caveats::top()).await;
    assert_eq!(out.trim(), "main", "{out}");
    assert_eq!(cwd, Some(original.clone()));
    assert!(notices.is_empty());
    session.record_task_worktree(&policy.worktree, "task");
    let hint = format!(
        "Commands now run in the task worktree `{}`",
        dunce::simplified(&policy.worktree).display()
    );
    // Explicit selection must neither emit nor consume the default notice.
    let (out, _, notices) = call(
        &session,
        &original,
        "run_command",
        serde_json::json!({"command":"git branch --show-current", "cwd":"."}),
        &Caveats::top(),
    )
    .await;
    assert_eq!(out.trim(), "main", "{out}");
    assert!(notices.is_empty());
    for first in [true, false] {
        let (out, cwd, notices) =
            call(&session, &original, "run_command", args(), &Caveats::top()).await;
        assert_eq!(out.lines().next(), Some("task"), "{out}");
        assert_eq!(
            cwd.as_ref().map(|path| path.canonicalize().unwrap()),
            Some(policy.worktree.clone())
        );
        assert_eq!(out.contains(&hint), first, "{out}");
        assert_eq!(notices.iter().any(|text| text.contains(&hint)), first);
    }
    let (out, cwd, notices) = call(&session, &original, "run_command",
        serde_json::json!({"command":"git branch --show-current", "cwd":policy.worktree.join("missing")}), &Caveats::top()).await;
    assert!(
        out.contains(&format!(
            "default working directory remains `{}`",
            dunce::simplified(&policy.worktree).display()
        )),
        "{out}"
    );
    assert!(cwd.is_none() && notices.is_empty());
    for explicit in [
        serde_json::json!({"command":"git branch --show-current", "cwd":"."}),
        serde_json::json!({"command":format!("cd \"{}\" && git branch --show-current", original.display())}),
    ] {
        let (out, cwd, _) = call(
            &session,
            &original,
            "run_command",
            explicit,
            &Caveats::top(),
        )
        .await;
        assert_eq!(out.trim(), "main", "{out}");
        assert_eq!(cwd, Some(original.clone()));
    }
    session.lift();
    let (out, cwd, _) = call(&session, &original, "run_command", args(), &Caveats::top()).await;
    assert_eq!(out.trim(), "main", "{out}");
    assert_eq!(cwd, Some(original.clone()));
    session.record_task_worktree(&policy.worktree, "task");
    let (out, _, notices) = call(&session, &original, "run_command", args(), &Caveats::top()).await;
    assert!(out.contains(&hint) && notices.iter().any(|text| text.contains(&hint)));
    std::fs::remove_file(original.join(".git/worktrees/task/gitdir")).unwrap();
    let (out, cwd, _) = call(&session, &original, "run_command", args(), &Caveats::top()).await;
    assert_eq!(out.trim(), "main", "unbound task: {out}");
    assert_eq!(cwd, Some(original));
}

/// #2780: lifecycle detection shares the bound default and preserves explicit dir.
#[tokio::test]
async fn shell_task_cwd_2780_lifecycle_default() {
    let _lock = env_lock().await;
    let _bypass = EnvVar::set("NEWT_DISABLE_OCAP", "1");
    let (temp, policy) = fixture();
    let original = temp.path().join("main").canonicalize().unwrap();
    std::fs::write(
        policy.worktree.join("Cargo.toml"),
        "[package]\nname='task'\nversion='0.1.0'\n",
    )
    .unwrap();
    let session = WorktreeSession::default();
    session.record_task_worktree(&policy.worktree, "task");
    let (out, _, _) = call(
        &session,
        &original,
        "lifecycle",
        serde_json::json!({"phase":"test","action":"list"}),
        &Caveats::top(),
    )
    .await;
    assert!(out.contains("cargo test"), "{out}");
    let (out, _, _) = call(
        &session,
        &original,
        "lifecycle",
        serde_json::json!({"phase":"test","action":"list","dir":"."}),
        &Caveats::top(),
    )
    .await;
    assert!(out.contains("no command configured"), "{out}");
}

/// #2780/#2784: builds use the task directory in both modes. Confined/direct
/// builds require build approval; an explicit exec floor keeps even an
/// OCAP-disabled shell from running. A recording denial prevents any child run.
#[cfg(feature = "confine")]
#[tokio::test]
async fn shell_task_cwd_2780_build_routes_keep_authority() {
    #[derive(Default)]
    struct Gate(Vec<(Caveats, DenialKind, String)>);
    impl PermissionGate for Gate {
        fn ask_dependency_fetch(
            &mut self,
            _prepared: &newt_policy::caveats::Caveats,
            _request: &newt_policy::permissions::PermissionRequest,
        ) -> newt_policy::permissions::PermissionDecision {
            newt_policy::permissions::PermissionDecision::Deny
        }
        fn ask(&mut self, _: &[PermissionRequest]) -> PermissionDecision {
            PermissionDecision::Deny
        }
        fn ask_with_caveats(
            &mut self,
            baseline: &Caveats,
            requests: &[PermissionRequest],
        ) -> PermissionDecision {
            self.0.extend(
                requests
                    .iter()
                    .map(|request| (baseline.clone(), request.kind, request.target.clone())),
            );
            PermissionDecision::Deny
        }
        fn ask_question(&mut self, _: &str) -> newt_policy::permissions::HumanQuestionOutcome {
            newt_policy::permissions::HumanQuestionOutcome::Unavailable
        }
    }
    let _lock = env_lock().await;
    for bypass in ["0", "1"] {
        let _bypass = EnvVar::set("NEWT_DISABLE_OCAP", bypass);
        let (temp, policy) = fixture();
        let original = temp.path().join("main").canonicalize().unwrap();
        std::fs::write(
            policy.worktree.join("Cargo.toml"),
            "[package]\nname='task'\nversion='0.1.0'\n",
        )
        .unwrap();
        let session = WorktreeSession::default();
        session.record_task_worktree(&policy.worktree, "task");
        // Adoption's held-handle verifier is Unix-only; Windows still tests
        // confined routing from the same portable, reciprocally bound record.
        if bypass == "0" && cfg!(unix) {
            session.adopt(policy.clone());
        }
        let mut caveats = Caveats {
            exec: crate::Scope::none(),
            fs_write: crate::Scope::only([policy.worktree.to_string_lossy().into_owned()]),
            ..Caveats::top()
        };
        // Exercise session setup with the temp directory as supplied, including
        // an 8.3 name on Windows hosts that use one.
        newt_policy::caveats::lock_fs_to_workspace(
            &mut caveats,
            temp.path().to_str().unwrap(),
            &[],
            &[],
        );
        let bindings = crate::launch_authority::LaunchFsBindings::bind(&caveats);
        for (name, args) in [
            ("run_command", serde_json::json!({"command":"cargo check"})),
            (
                "run_command",
                serde_json::json!({"command":"cargo check && echo done"}),
            ),
            (
                "build_exec",
                serde_json::json!({"program":"cargo","argv":["check"]}),
            ),
            (
                "lifecycle",
                serde_json::json!({"phase":"test","action":"build"}),
            ),
        ]
        .into_iter()
        .chain((bypass == "0").then(|| {
            (
                "run_command",
                serde_json::json!({"command":"cd . && env -u RUSTC_WRAPPER CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=3 cargo test"}),
            )
        })) {
            let mut gate = Gate::default();
            let execution = std::sync::OnceLock::new();
            let directory = std::sync::OnceLock::new();
            let result = bindings
                .scope(execute(
                    &mut Notices::default(),
                    name,
                    &args,
                    original.to_str().unwrap(),
                    false,
                    40,
                    &caveats,
                    &mut crate::agentic::NoMcp,
                    ToolCollaborators {
                        worktree_session: Some(&session),
                        command_directory: Some(&directory),
                        exec_floor: Some(&caveats.exec),
                        permission_gate: Some(&mut gate),
                        execution: Some(&execution),
                        ..Default::default()
                    },
                    false,
                    PromptDisposition::Act,
                ))
                .await;
            assert_eq!(
                execution.get(),
                Some(&crate::ExecOutcome::Denied),
                "{bypass} {name}: {result}"
            );
            assert_eq!(gate.0.len(), 1, "{bypass} {name}: {result}");
            let (requested, kind, target) = &gate.0[0];
            if bypass == "1" && name == "run_command" {
                // Ordinary shell admission asks for exec, not a build fence.
                assert_eq!(*kind, DenialKind::Exec, "{bypass} {name}: {result}");
                assert_eq!(target, "cargo", "{result}");
                assert_eq!(
                    directory.get().and_then(|cwd| cwd.canonicalize().ok()),
                    Some(policy.worktree.clone()),
                    "host-mode commands retain the bound task cwd"
                );
            } else {
                assert_eq!(*kind, DenialKind::Build, "{bypass} {name}: {result}");
                assert_eq!(
                    Path::new(target),
                    policy.worktree,
                    "{bypass} {name}: {result}"
                );
            }
            assert!(!newt_policy::permits_path(
                &requested.fs_write,
                original.to_str().unwrap()
            ));
        }
    }
}

/// #2780 round 2: all task cwd projections must use child-compatible spellings.
/// Windows canonicalization supplies the verbatim prefix; Unix is unchanged.
#[test]
fn shell_task_cwd_2780_projected_paths_are_child_compatible() {
    let (temp, policy) = fixture();
    let original = temp.path().join("main").canonicalize().unwrap();
    let session = WorktreeSession::default();
    session.record_task_worktree(&policy.worktree, "task");
    #[cfg(windows)]
    assert!(policy.worktree.to_str().unwrap().starts_with(r"\\?\"));
    for name in ["run_command", "bash", "build_exec", "lifecycle"] {
        let args = serde_json::json!({"command":"git branch --show-current"});
        let projected = shell::command_args_with_default_cwd(
            name,
            &args,
            original.to_str().unwrap(),
            None,
            Some(&session),
        )
        .unwrap();
        let key = shell::command_cwd_key(name).unwrap();
        let cwd = projected[key].as_str().unwrap();
        assert!(!cwd.starts_with(r"\\?\"), "{name}: {cwd}");
        assert_eq!(Path::new(cwd).canonicalize().unwrap(), policy.worktree);
    }
}

/// #2783: bound-task error paths survive the production Markdown renderer.
#[cfg(feature = "markdown")]
async fn bound_task_error_rendering(tool: &str) {
    use crate::agentic::markdown::{render_markdown, RenderOpts};
    let _lock = env_lock().await;
    let _bypass = EnvVar::set("NEWT_DISABLE_OCAP", "1");
    let (temp, mut policy) = fixture();
    let task = temp.path().join(r"task\.worktrees\[bound]");
    std::fs::create_dir_all(&task).unwrap();
    policy.worktree = task.canonicalize().unwrap();
    crate::worktree_adoption::tests::link(&policy);
    let original = temp.path().join("main").canonicalize().unwrap();
    let session = WorktreeSession::default();
    session.record_task_worktree(&policy.worktree, "task");
    assert_eq!(
        session.task_root(&original).unwrap(),
        Some(policy.worktree.clone())
    );
    let missing = policy.worktree.join("missing");
    let task_text = dunce::simplified(&policy.worktree).display().to_string();
    let missing_text = dunce::simplified(&missing).display().to_string();
    let missing_file = dunce::simplified(&policy.worktree.join("missing.txt"))
        .display()
        .to_string();
    for (name, args, phrases) in [
        (
            "run_command",
            serde_json::json!({"command":"echo should-not-run", "cwd":missing}),
            vec![
                ("working directory", missing_text),
                ("default working directory remains", task_text),
            ],
        ),
        (
            "read_file",
            serde_json::json!({"path":"missing.txt"}),
            vec![("resolved to", missing_file)],
        ),
    ] {
        if name != tool {
            continue;
        }
        let (out, cwd, _) = call(&session, &original, name, args, &Caveats::top()).await;
        assert!(cwd.is_none());
        let rendered = crate::tty::width::strip_ansi(&render_markdown(
            &out,
            RenderOpts {
                color: true,
                cols: 4096,
            },
        ));
        for (prefix, path) in phrases {
            assert!(rendered.contains(&format!("{prefix} {path}")), "{rendered}");
            assert!(out.contains(&format!("{prefix} `{path}`")), "{out}");
        }
    }
}

/// #2783: the missing cwd and retained task cwd must remain literal paths.
#[cfg(feature = "markdown")]
#[tokio::test]
async fn handoff_2783_bound_task_cwd_error_rendering() {
    bound_task_error_rendering("run_command").await;
}

/// #2783: a relative-file failure names the bound task root literally.
#[cfg(feature = "markdown")]
#[tokio::test]
async fn handoff_2783_bound_task_file_error_rendering() {
    bound_task_error_rendering("read_file").await;
}
