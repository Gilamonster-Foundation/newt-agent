//! #2748: real branch and commit writes through the adoption fence.
use super::*;
use crate::agentic::tools::git_fixture::read_caveats;
use crate::agentic::tools::tests::git_shell_grant::{hermetic_git, FixtureGitTool};
use crate::{worktree_adoption::WorktreeSession, ExecOutcome, Scope};

fn git(root: &Path, home: &Path, args: &[&str]) -> String {
    let output = hermetic_git(root, home).args(args).output().unwrap();
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

pub(super) async fn run(
    source: &str,
    cwd: &Path,
    original: &Path,
    caveats: &Caveats,
    session: &WorktreeSession,
) -> (String, Option<ExecOutcome>) {
    let outcome = std::sync::OnceLock::new();
    let mut display = crate::agentic::display::ToolDisplay::new(Vec::new(), false, 120, 40, false);
    let text = execute(
        &mut display,
        "run_command",
        &serde_json::json!({"command": source, "cwd": cwd}),
        original.to_str().unwrap(),
        false,
        40,
        caveats,
        &mut crate::agentic::NoMcp,
        ToolCollaborators {
            worktree_session: Some(session),
            git_tool: Some(&FixtureGitTool),
            execution: Some(&outcome),
            ..Default::default()
        },
        false,
        PromptDisposition::Act,
    )
    .await;
    (text, outcome.get().copied())
}

/// #2748 and #3784: branch creation and the original checkout's fence hold
/// when libtest refuses the commit. The native --governed-commits case checks
/// successful publication from this packed-ref setup.
#[cfg(feature = "confine")]
#[tokio::test]
async fn adoption_refs_checkout_and_broker_refusal_preserve_original() {
    let _env = crate::process_env::lock();
    let _engine =
        crate::agentic::tools::disable_ocap_tests::EnvVar::set("NEWT_SHELL_ENGINE", "brush");
    assert!(crate::confined_exec::kernel_fs_fence_available());
    let temp = tempfile::tempdir().unwrap();
    let original = temp.path().join("original");
    std::fs::create_dir(&original).unwrap();
    git(
        &original,
        temp.path(),
        &["init", "-q", "-b", "original-topic"],
    );
    git(&original, temp.path(), &["config", "user.name", "Fixture"]);
    git(
        &original,
        temp.path(),
        &["config", "user.email", "fixture@example.invalid"],
    );
    git(
        &original,
        temp.path(),
        &["config", "commit.gpgsign", "false"],
    );
    std::fs::write(original.join("seed"), "original content\n").unwrap();
    git(&original, temp.path(), &["add", "seed"]);
    git(&original, temp.path(), &["commit", "-qm", "initial"]);
    git(&original, temp.path(), &["branch", "existing"]);
    git(&original, temp.path(), &["pack-refs", "--all"]);
    let original_before = git(&original, temp.path(), &["rev-parse", "original-topic"]);
    let snapshots: Vec<_> = [
        "seed",
        ".git/HEAD",
        ".git/index",
        ".git/packed-refs",
        ".git/config",
    ]
    .iter()
    .map(|p| (original.join(p), std::fs::read(original.join(p)).unwrap()))
    .collect();
    let mut c = read_caveats(&[temp.path()]);
    c.net = Scope::none();
    c.fs_write = Scope::only([temp.path().to_string_lossy().into_owned()]);
    let session = WorktreeSession::default();
    let target = temp.path().join("task");
    let (text, outcome) = run(
        "git worktree add --detach ../task HEAD",
        &original,
        &original,
        &c,
        &session,
    )
    .await;
    assert_eq!(outcome, Some(ExecOutcome::Passed), "{text}");
    assert!(session.snapshot().is_some(), "{text}");
    // Regression: the exploration pipeline was misclassified as destructive
    // Git solely because xargs is opaque to static shell inspection. This real
    // dispatch grounds the administration predicate's non-Git runner controls.
    // This fixture does not grant /dev/null: the exact command must reach
    // that independent filesystem check rather than the Git accident guard.
    let (text, outcome) = run(
        "find crates -name '*.rs' | xargs wc -l 2>/dev/null | sort -n | tail -5",
        &target,
        &original,
        &c,
        &session,
    )
    .await;
    assert_eq!(outcome, Some(ExecOutcome::Denied), "{text}");
    assert!(text.contains("/dev/null"), "{text}");
    assert!(!text.contains("administration accident guard"), "{text}");
    for command in [
        "printf 'seed\\n' | xargs wc -l",
        "printf 'seed\\n' | xargs grep original",
    ] {
        let (text, outcome) = run(command, &target, &original, &c, &session).await;
        assert_eq!(outcome, Some(ExecOutcome::Passed), "{command}: {text}");
    }
    let (text, outcome) = run(
        "find crates -name '*.rs' | xargs git worktree remove ../task",
        &target,
        &original,
        &c,
        &session,
    )
    .await;
    assert_eq!(outcome, Some(ExecOutcome::Denied), "{text}");
    assert!(text.contains("administration accident guard"), "{text}");
    assert!(target.join(".git").exists());
    // PR #2853 round 3: non-creating wrappers must retain confined execution.
    for command in [
        "git branch --show-current | head",
        "git branch --list | head",
        "git branch -vv | head",
        "git branch -a | head",
        "git branch -r | head",
        "git rev-parse HEAD | head",
        "git checkout -- seed && git status --short",
        "git checkout seed && git status --short",
        "git switch existing && git status --short",
        "git checkout existing && git status --short",
        "git checkout --detach HEAD && git status --short",
    ] {
        let (text, outcome) = run(command, &target, &original, &c, &session).await;
        assert_eq!(outcome, Some(ExecOutcome::Passed), "{command}: {text}");
    }
    // Detached-adoption regression: unsupported presentation wrappers must
    // refuse before shell execution, with the exact supported broker retry.
    // On macOS the old fallthrough reached Seatbelt and failed on the shared
    // refs/heads lock; this portable real-Git case grounds the same dispatch seam.
    let detached_head = git(&target, temp.path(), &["rev-parse", "HEAD"]);
    for command in [
        "git branch -v blocked | head; touch sibling-ran",
        "git branch -vv blocked | head; touch sibling-ran",
        "git switch --create blocked | tail -3; touch sibling-ran",
        "git -C. checkout -b blocked | tail -3; touch sibling-ran",
        "git -C./ checkout -b blocked | tail -3; touch sibling-ran",
        "git branch --no-track blocked HEAD | tail -3; touch sibling-ran",
        "LANG=C git checkout -b blocked; touch sibling-ran",
        "env LANG=C git checkout -b blocked; touch sibling-ran",
        "git checkout -b blocked | head -3",
        "git checkout -b blocked; echo done",
        "git checkout -b blocked 2>&1 | tail -3",
        "git checkout -b blocked 2>&1 && git branch --show-current",
        "git checkout -b blocked 2>&1; echo \"rc=$?\"; git branch --show-current",
        "git switch -c blocked && touch sibling-ran",
        "git branch blocked; echo done",
        "git branch blocked > branch-output",
    ] {
        let (text, outcome) = run(command, &target, &original, &c, &session).await;
        assert_eq!(outcome, Some(ExecOutcome::Denied), "{command}: {text}");
        let retry = if command.starts_with("env ") {
            "run the same Git operation as a standalone command"
        } else {
            "git checkout -b blocked"
        };
        assert!(text.contains(retry), "{command}: {text}");
        assert!(text.contains("cwd"), "{text}");
        assert!(!original.join(".git/refs/heads/blocked").exists());
        assert!(!original.join(".git/logs/refs/heads/blocked").exists());
        assert!(!target.join("sibling-ran").exists());
        assert_eq!(
            git(&target, temp.path(), &["rev-parse", "HEAD"]),
            detached_head
        );
        assert_eq!(git(&target, temp.path(), &["branch", "--show-current"]), "");
    }
    // Creation variants keep their intent; unresolved commands get neutral
    // advice, never an instruction to create an existing or unknown branch.
    for (command, retry, creation) in [
        (
            "git checkout -B blocked | head; touch sibling-ran",
            "git checkout -B blocked",
            true,
        ),
        (
            "git switch -C blocked | head; touch sibling-ran",
            "git switch -C blocked",
            true,
        ),
        (
            "git switch --force-create blocked | head; touch sibling-ran",
            "git switch --force-create blocked",
            true,
        ),
        (
            "git checkout --orphan blocked | head; touch sibling-ran",
            "git checkout --orphan blocked",
            true,
        ),
        (
            "git switch --orphan blocked | head; touch sibling-ran",
            "git switch --orphan blocked",
            true,
        ),
        (
            "git switch missing && touch sibling-ran",
            "git switch missing",
            false,
        ),
        (
            "git switch --future-create-option blocked; touch sibling-ran",
            "git switch --future-create-option blocked",
            false,
        ),
    ] {
        let (text, outcome) = run(command, &target, &original, &c, &session).await;
        assert_eq!(outcome, Some(ExecOutcome::Denied), "{command}: {text}");
        assert!(
            text.contains(&format!("run `{retry}` as a standalone command")),
            "{text}"
        );
        assert_eq!(
            text.contains("unsupported branch-creation"),
            creation,
            "{text}"
        );
        assert!(!target.join("sibling-ran").exists());
        assert!(!original.join(".git/refs/heads/blocked").exists());
        assert!(!original.join(".git/logs/refs/heads/blocked").exists());
        assert_eq!(
            git(&target, temp.path(), &["rev-parse", "HEAD"]),
            detached_head
        );
    }
    let (text, outcome) = run("git checkout -b feat/x", &target, &original, &c, &session).await;
    assert_eq!(
        outcome,
        Some(ExecOutcome::Passed),
        "branch creation: {text}"
    );
    std::fs::write(target.join("seed"), "task content\n").unwrap();
    let (text, outcome) = run(
        "git add seed && git -c user.name=Fixture -c user.email=fixture@example.invalid commit -m change",
        &target,
        &original,
        &c,
        &session,
    )
    .await;
    assert_eq!(outcome, Some(ExecOutcome::Denied), "commit: {text}");
    assert!(
        text.contains("Git commit creation requires a native commit broker"),
        "{text}"
    );
    assert_eq!(
        git(&target, temp.path(), &["rev-parse", "HEAD"]),
        original_before
    );
    assert_eq!(
        git(&target, temp.path(), &["branch", "--show-current"]),
        "feat/x"
    );
    assert!(original.join(".git/logs/refs/heads/feat/x").is_file());
    for command in [
        "git branch -f original-topic HEAD",
        "git update-ref refs/heads/original-topic HEAD",
        "git config user.name Changed",
        "git checkout -b original-topic",
        "git switch -c existing",
    ] {
        let (text, outcome) = run(command, &target, &original, &c, &session).await;
        assert_ne!(outcome, Some(ExecOutcome::Passed), "{command}: {text}");
    }
    // Same-tip creation also works for a flat ref, without opening refs/heads.
    let (text, outcome) = run(
        "git switch -c second HEAD",
        &target,
        &original,
        &c,
        &session,
    )
    .await;
    assert_eq!(outcome, Some(ExecOutcome::Passed), "{text}");
    for relative in [
        "seed",
        ".git/HEAD",
        ".git/index",
        ".git/packed-refs",
        ".git/refs/heads/original-topic",
    ] {
        let source = format!("printf hostile > '{}'", original.join(relative).display());
        let (text, outcome) = run(&source, &target, &original, &c, &session).await;
        assert_ne!(outcome, Some(ExecOutcome::Passed), "{source}: {text}");
    }
    // Protect even a non-default original branch if the writable task HEAD
    // is redirected to it. This exercises the bounded commit publisher guard.
    let (text, outcome) = run(
        "git checkout --ignore-other-worktrees original-topic",
        &target,
        &original,
        &c,
        &session,
    )
    .await;
    assert_eq!(outcome, Some(ExecOutcome::Passed), "{text}");
    let (text, outcome) = run(
        "git commit --allow-empty -m forbidden",
        &target,
        &original,
        &c,
        &session,
    )
    .await;
    assert_eq!(outcome, Some(ExecOutcome::Denied), "{text}");
    assert!(text.contains("original checkout's branch"), "{text}");
    assert_eq!(
        git(&original, temp.path(), &["rev-parse", "original-topic"]),
        original_before
    );
    for (path, before) in snapshots {
        assert_eq!(std::fs::read(&path).unwrap(), before, "{}", path.display());
    }
}

/// #2748: a literal destination outside the current write grant must reach
/// the normal filesystem permission gate before Git can partially execute.
#[tokio::test]
async fn adoption_refs_external_destination_prompts_before_execution() {
    struct Deny(Vec<PermissionRequest>);
    impl PermissionGate for Deny {
        fn ask_dependency_fetch(
            &mut self,
            _prepared: &newt_policy::caveats::Caveats,
            _request: &newt_policy::permissions::PermissionRequest,
        ) -> newt_policy::permissions::PermissionDecision {
            newt_policy::permissions::PermissionDecision::Deny
        }
        fn ask_question(&mut self, _: &str) -> HumanQuestionOutcome {
            HumanQuestionOutcome::Unavailable
        }
        fn ask(&mut self, requests: &[PermissionRequest]) -> PermissionDecision {
            self.0.extend_from_slice(requests);
            PermissionDecision::Deny
        }
    }
    let _env = crate::process_env::lock();
    let _engine =
        crate::agentic::tools::disable_ocap_tests::EnvVar::set("NEWT_SHELL_ENGINE", "brush");
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("main");
    std::fs::create_dir(&root).unwrap();
    git(&root, temp.path(), &["init", "-q", "-b", "main"]);
    git(
        &root,
        temp.path(),
        &["commit", "--allow-empty", "-qm", "initial"],
    );
    let mut c = read_caveats(&[temp.path()]);
    c.net = Scope::none();
    c.fs_write = Scope::only([root.to_string_lossy().into_owned()]);
    let session = WorktreeSession::default();
    let mut gate = Deny(Vec::new());
    let target = temp.path().join("sibling");
    let (text, outcome) = super::round2_tests::dispatch(
        serde_json::json!({"command":"git worktree add --detach ../sibling HEAD"}),
        &root,
        &c,
        &session,
        Some(&mut gate),
    )
    .await;
    assert!(
        gate.0
            .iter()
            .any(|r| r.kind == DenialKind::FsWrite && Path::new(&r.target) == target),
        "missing destination prompt: {text}"
    );
    assert_eq!(outcome, Some(ExecOutcome::Denied), "{text}");
    assert!(!target.exists());
    assert!(session.snapshot().is_none());
}

/// #2757: permission approval adds only the exact prepared destination and lets
/// the same preflighted creation complete for sibling and separate temp roots.
#[tokio::test]
#[cfg(feature = "confine")]
async fn adoption_refs_approved_external_destination_is_adopted() {
    struct Allow(Vec<PermissionRequest>);
    impl PermissionGate for Allow {
        fn ask_dependency_fetch(
            &mut self,
            _prepared: &newt_policy::caveats::Caveats,
            _request: &newt_policy::permissions::PermissionRequest,
        ) -> newt_policy::permissions::PermissionDecision {
            newt_policy::permissions::PermissionDecision::Deny
        }
        fn ask(&mut self, _: &[PermissionRequest]) -> PermissionDecision {
            panic!("expected filesystem baseline");
        }
        fn ask_question(&mut self, _: &str) -> HumanQuestionOutcome {
            HumanQuestionOutcome::Unavailable
        }
        fn ask_with_caveats(
            &mut self,
            base: &Caveats,
            requests: &[PermissionRequest],
        ) -> PermissionDecision {
            self.0.extend_from_slice(requests);
            let Scope::Only(mut roots) = base.fs_write.clone() else {
                panic!("expected scoped writes")
            };
            for request in requests {
                assert_eq!(request.kind, DenialKind::FsWrite);
                roots.insert(request.target.clone());
            }
            PermissionDecision::Allow(Caveats {
                fs_write: Scope::Only(roots),
                ..base.clone()
            })
        }
    }
    let _env = crate::process_env::lock();
    let _engine =
        crate::agentic::tools::disable_ocap_tests::EnvVar::set("NEWT_SHELL_ENGINE", "brush");
    let temp = tempfile::tempdir().unwrap();
    let external = tempfile::tempdir().unwrap();
    let root = temp.path().join("main");
    std::fs::create_dir(&root).unwrap();
    git(&root, temp.path(), &["init", "-q", "-b", "main"]);
    git(
        &root,
        temp.path(),
        &["commit", "--allow-empty", "-qm", "initial"],
    );
    let mut c = read_caveats(&[temp.path(), external.path()]);
    c.net = Scope::none();
    c.fs_write = Scope::only([root.to_string_lossy().into_owned()]);
    for target in [
        temp.path().join("sibling"),
        external.path().join("separate"),
    ] {
        let session = WorktreeSession::default();
        let mut gate = Allow(Vec::new());
        let source = format!("git worktree add --detach '{}' HEAD", target.display());
        let (text, outcome) = super::round2_tests::dispatch(
            serde_json::json!({"command":source}),
            &root,
            &c,
            &session,
            Some(&mut gate),
        )
        .await;
        assert_eq!(outcome, Some(ExecOutcome::Passed), "{text}");
        assert_eq!(gate.0.len(), 1, "{text}");
        assert_eq!(Path::new(&gate.0[0].target), target);
        assert_eq!(
            session.snapshot().unwrap().worktree,
            target.canonicalize().unwrap()
        );
    }
}

/// #2753: refusing a compound must teach creation in the worktree, rather than
/// splitting checkout -b into a mutation of the original checkout first.
#[tokio::test]
async fn worktree_notice_compound_refusal_teaches_standalone_b_form() {
    let _env = crate::process_env::lock();
    let temp = tempfile::tempdir().unwrap();
    let session = WorktreeSession::default();
    let (text, outcome) = run(
        "git checkout -b step-x && git worktree add task step-x",
        temp.path(),
        temp.path(),
        &Caveats::top(),
        &session,
    )
    .await;
    assert_eq!(outcome, Some(ExecOutcome::Denied), "{text}");
    assert!(
        text.contains("git worktree add -b <new-branch> <path> [<start>]"),
        "{text}"
    );
    assert!(text.contains("standalone"), "{text}");
    assert!(
        text.contains("Do not create the branch in the original checkout first"),
        "{text}"
    );
    assert!(session.snapshot().is_none());
}

/// #2753: ground the recovery notice in Git's actual checked-out-branch error
/// through the same dispatch that would otherwise adopt a successful worktree.
#[cfg(feature = "confine")]
#[tokio::test]
async fn worktree_notice_already_used_branch_gets_recovery_hint() {
    let _env = crate::process_env::lock();
    let _engine =
        crate::agentic::tools::disable_ocap_tests::EnvVar::set("NEWT_SHELL_ENGINE", "brush");
    assert!(crate::confined_exec::kernel_fs_fence_available());
    let temp = tempfile::tempdir().unwrap();
    let original = temp.path().join("original");
    std::fs::create_dir(&original).unwrap();
    let root = original.as_path();
    git(root, root, &["init", "-q", "-b", "original"]);
    git(
        root,
        root,
        &[
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--allow-empty",
            "-qm",
            "seed",
        ],
    );
    git(root, root, &["checkout", "-b", "step-x"]);
    let head = std::fs::read(root.join(".git/HEAD")).unwrap();
    let session = WorktreeSession::default();
    let mut caveats = read_caveats(&[temp.path()]);
    caveats.net = Scope::none();
    caveats.fs_write = Scope::only([temp.path().to_string_lossy().into_owned()]);
    let (text, outcome) = run(
        "git worktree add ../task step-x",
        root,
        root,
        &caveats,
        &session,
    )
    .await;
    assert_eq!(outcome, Some(ExecOutcome::Failed), "{text}");
    assert!(
        text.contains("is already used by worktree at"),
        "expected real Git error: {text}"
    );
    assert!(
        text.contains("git switch -"),
        "missing recovery hint: {text}"
    );
    assert!(text.contains("new branch name"), "{text}");
    assert!(
        text.contains("git worktree add -b <new-branch> <path> [<start>]"),
        "{text}"
    );
    assert_eq!(std::fs::read(root.join(".git/HEAD")).unwrap(), head);
    assert!(session.snapshot().is_none());
    assert!(
        !temp.path().join("task").exists(),
        "failed creation left its empty leaf"
    );
    assert!(!text.contains("left empty directory"), "{text}");

    let (text, outcome) = run(
        "git worktree add -b fresh ../task missing-start",
        root,
        root,
        &caveats,
        &session,
    )
    .await;
    assert_eq!(outcome, Some(ExecOutcome::Failed), "{text}");
    assert!(
        !text.contains("git switch -"),
        "unrelated error must not get recovery advice: {text}"
    );
    assert!(session.snapshot().is_none());

    let (text, outcome) = run(
        "git worktree add -b fresh ../task HEAD",
        root,
        root,
        &caveats,
        &session,
    )
    .await;
    assert_eq!(outcome, Some(ExecOutcome::Passed), "{text}");
    assert!(
        !text.contains("git switch -"),
        "success must not get recovery advice: {text}"
    );
    assert!(
        text.contains("Any uncommitted changes in the original checkout are now read-only"),
        "clean original: {text}"
    );
    assert!(session.snapshot().is_some());
    assert_eq!(std::fs::read(root.join(".git/HEAD")).unwrap(), head);
}

/// #2753 addendum: adopting a throwaway check worktree must disclose the edits
/// it freezes without launching a status probe.
#[cfg(feature = "confine")]
#[tokio::test]
async fn worktree_notice_dirty_original_reports_changes_and_recovery() {
    let _env = crate::process_env::lock();
    let _engine =
        crate::agentic::tools::disable_ocap_tests::EnvVar::set("NEWT_SHELL_ENGINE", "brush");
    assert!(crate::confined_exec::kernel_fs_fence_available());
    let temp = tempfile::tempdir().unwrap();
    let original = temp.path().join("original");
    std::fs::create_dir(&original).unwrap();
    let root = original.as_path();
    git(root, root, &["init", "-q", "-b", "original"]);
    std::fs::write(root.join("tracked"), "seed").unwrap();
    git(root, root, &["add", "tracked"]);
    git(
        root,
        root,
        &["-c", "commit.gpgsign=false", "commit", "-qm", "seed"],
    );
    std::fs::write(root.join("tracked"), "unstaged work").unwrap();
    std::fs::write(root.join("staged"), "staged work").unwrap();
    git(root, root, &["add", "staged"]);
    std::fs::write(root.join("untracked\nfile"), "untracked work").unwrap();
    let snapshots: Vec<_> = [
        "tracked",
        "staged",
        "untracked\nfile",
        ".git/index",
        ".git/HEAD",
    ]
    .iter()
    .map(|p| (root.join(p), std::fs::read(root.join(p)).unwrap()))
    .collect();
    let session = WorktreeSession::default();
    let mut caveats = read_caveats(&[temp.path()]);
    caveats.exec = Scope::only(["git".to_owned()]);
    caveats.net = Scope::none();
    caveats.fs_write = Scope::only([temp.path().to_string_lossy().into_owned()]);
    let (text, outcome) = run(
        "git worktree add --detach ../main-check HEAD",
        root,
        root,
        &caveats,
        &session,
    )
    .await;
    assert_eq!(outcome, Some(ExecOutcome::Passed), "{text}");
    assert!(
        text.contains("Any uncommitted changes in the original checkout are now read-only"),
        "{text}"
    );
    assert!(text.contains("new worktree"), "{text}");
    assert!(text.contains("/permissions worktree-lift"), "{text}");
    let policy = session.snapshot().expect("adoption still arms");
    for (path, contents) in snapshots {
        assert_eq!(std::fs::read(&path).unwrap(), contents);
        assert!(policy.blocked(&path));
    }
}

/// #2753: echoed text is not evidence of Git's already-used branch failure.
#[cfg(feature = "confine")]
#[tokio::test]
async fn worktree_notice_echo_does_not_forge_git_error() {
    worktree_notice_unrelated_failure(
        "echo 'is already used by worktree at'; git worktree add -b fresh ../task missing-start",
    )
    .await;
}

/// #2753: a quoted invalid start operand is not an already-used branch error.
#[cfg(feature = "confine")]
#[tokio::test]
async fn worktree_notice_quoted_operand_does_not_forge_git_error() {
    worktree_notice_unrelated_failure(
        "git worktree add -b fresh ../task 'is already used by worktree at'",
    )
    .await;
}

#[cfg(feature = "confine")]
async fn worktree_notice_unrelated_failure(source: &str) {
    let _env = crate::process_env::lock();
    let _engine =
        crate::agentic::tools::disable_ocap_tests::EnvVar::set("NEWT_SHELL_ENGINE", "brush");
    assert!(crate::confined_exec::kernel_fs_fence_available());
    let temp = tempfile::tempdir().unwrap();
    let original = temp.path().join("original");
    std::fs::create_dir(&original).unwrap();
    let root = original.as_path();
    git(root, root, &["init", "-q", "-b", "original"]);
    git(
        root,
        root,
        &[
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--allow-empty",
            "-qm",
            "seed",
        ],
    );
    let session = WorktreeSession::default();
    let mut caveats = read_caveats(&[temp.path()]);
    caveats.net = Scope::none();
    caveats.fs_write = Scope::only([temp.path().to_string_lossy().into_owned()]);
    let (text, outcome) = run(source, root, root, &caveats, &session).await;
    assert_eq!(outcome, Some(ExecOutcome::Failed), "{text}");
    assert!(
        !text.contains("Worktree hint:"),
        "forged failure hint: {text}"
    );
    assert!(session.snapshot().is_none());
}

/// #2753: error-specific advice uses only an exact branch-bound stderr line
/// for a standalone command, never echoed stdout, operands, or compound output.
#[test]
fn worktree_notice_hint_requires_standalone_branch_stderr() {
    let source = "git worktree add task step-x";
    let fatal = "fatal: 'step-x' is already used by worktree at '/original'";
    let failed = |stdout: &str, stderr: &str| serde_json::json!({"exit_code":128,"stdout":stdout,"stderr":stderr});
    assert!(creation_failure_hint(
        source,
        &failed("", fatal),
        "original",
        &crate::Scope::none()
    )
    .is_some());
    for (command, envelope) in [
        (source, failed(fatal, "fatal: invalid reference: other")),
        (
            source,
            failed(
                "",
                "fatal: 'other' is already used by worktree at '/original'",
            ),
        ),
        (
            source,
            failed("", &format!("fatal: invalid reference: {fatal}")),
        ),
        ("echo fake; git worktree add task step-x", failed("", fatal)),
        ("git worktree add task step-x 2>&1", failed("", fatal)),
        (
            "git worktree add task step-x && echo done",
            failed("", fatal),
        ),
        (source, serde_json::json!({"exit_code":0,"stderr":fatal})),
        (
            source,
            serde_json::json!({"exit_code":128,"stderr":fatal,"denied":true}),
        ),
    ] {
        assert!(
            creation_failure_hint(command, &envelope, "original", &crate::Scope::none()).is_none(),
            "{command}: {envelope}"
        );
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 15:50 EST | Date: 2026-12-27
