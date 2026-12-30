//! #3784: libtest's SafeSubset refuses native commits. Exercise the positive
//! paths and the typed publication failure in the real Brush worker.
#[path = "../support/worktree_approval.rs"]
mod approval;

use super::{chat, real_git, real_git_output, TrailerGitTool, WorktreeSession};
use crate::native::{init_worktree, session_caveats, TRAILER};
use newt_core::{Caveats, ExecOutcome, Scope};
use newt_policy::{DenialKind, PermissionGate};
use serde_json::{json, Value};
use std::{fs, path::Path};

pub(super) async fn run() {
    confined_task_commit().await;
    session_bound_commit().await;
    nested_checkout_commit().await;
    linked_worktree_commit().await;
    unrelated_commit_refuses_publication().await;
    packed_branch_commit().await;
    approved_sibling_commit().await;
    println!("GOVERNED_COMMIT_CASES_CONFIRMED");
}

/// The model receives text. The host must independently record the exact
/// outcome, including Failed when Git ran but its ref could not be published.
async fn command(
    session: &WorktreeSession,
    root: &Path,
    grants: &Caveats,
    args: Value,
    gate: Option<&mut dyn PermissionGate>,
    expected: ExecOutcome,
) -> String {
    let mut events = Vec::new();
    let text = chat::dispatch_recorded(
        session,
        root,
        grants,
        &args,
        Some(&TrailerGitTool(false)),
        gate,
        Some(&mut events),
    )
    .await;
    assert_eq!(events.len(), 1, "{args}: {text}");
    let event = &events[0];
    assert_eq!(event.tool, "run_command");
    assert!(!event.from_cache);
    assert_eq!(event.execution, Some(expected), "{args}: {text}");
    assert_eq!(event.ok, expected == ExecOutcome::Passed, "{args}: {text}");
    text
}

fn published(main: &Path, task: &Path, branch: &str, old: &str, subject: &str) {
    let tip = real_git_output(task, &["rev-parse", "HEAD"]);
    let reference = format!("refs/heads/{branch}");
    assert_ne!(tip, old);
    assert_eq!(real_git_output(task, &["symbolic-ref", "HEAD"]), reference);
    assert_eq!(real_git_output(main, &["rev-parse", &reference]), tip);
    assert_eq!(real_git_output(main, &["rev-parse", "HEAD"]), old);
    assert_eq!(real_git_output(task, &["rev-parse", "HEAD^"]), old);
    let message = real_git_output(task, &["log", "-1", "--format=%B"]);
    assert_eq!(message.lines().next(), Some(subject));
    assert!(message.lines().any(|line| line == TRAILER), "{message}");
}

/// #2801: a standalone command with no explicit cwd must use the adopted task.
async fn confined_task_commit() {
    let (_temp, main, task, mut grants) = super::fixture();
    grants.fs_read = grants.fs_write.clone();
    let old = real_git_output(&main, &["rev-parse", "HEAD"]);
    let session = WorktreeSession::default();
    super::adopt(&session, &main, &task, &grants, false).await;
    grants.fs_write = Scope::only([task.display().to_string()]);
    fs::write(task.join("marker"), "task commit\n").unwrap();
    for source in ["git add marker", "git commit -m contract"] {
        command(
            &session,
            &main,
            &grants,
            json!({"command":source}),
            None,
            ExecOutcome::Passed,
        )
        .await;
        assert_eq!(session.task_root(&main).unwrap().as_ref(), Some(&task));
    }
    published(&main, &task, "task", &old, "contract");
    assert_eq!(
        real_git_output(&task, &["show", "HEAD:marker"]),
        "task commit"
    );
    println!("PASS confined_task_commit");
}

fn linked_grants(task: &Path) -> Caveats {
    let mut grants = session_caveats(task);
    // #2682: only the task is writable at rest. The dispatcher must derive
    // the precise Git admin roots for this invocation.
    grants.fs_write = Scope::only([task.display().to_string()]);
    grants
}

/// Ground the session clock's worker handoff in the real Brush broker.
/// A live interactive grant must reach the commit hooks and expire on revocation.
async fn session_bound_commit() {
    use newt_policy::{generation::SessionGeneration, CaveatsExt};
    let temp = tempfile::tempdir().unwrap();
    let (main, task) = init_worktree(&temp.path().canonicalize().unwrap());
    let old = real_git_output(&task, &["rev-parse", "HEAD"]);
    let session = WorktreeSession::default();
    let mut lifetime = SessionGeneration::default();
    let grants = linked_grants(&task).for_generation(lifetime.current());
    let mut operator = super::Operator::new(false);
    operator.clock = Some(lifetime.clock());
    // A plain subdirectory must still use the linked checkout's branch.
    fs::create_dir(task.join("src")).unwrap();
    let args = json!({"command":"git commit --allow-empty -m interactive","cwd":"src"});
    command(
        &session,
        &task,
        &grants,
        args.clone(),
        Some(&mut operator),
        ExecOutcome::Passed,
    )
    .await;
    published(&main, &task, "task", &old, "interactive");
    lifetime.advance();
    let refusal = command(
        &session,
        &task,
        &grants,
        args,
        Some(&mut operator),
        ExecOutcome::Denied,
    )
    .await;
    assert!(refusal.contains("expired session generation"), "{refusal}");
    published(&main, &task, "task", &old, "interactive");
    assert!(operator.asked.is_empty());
}

/// Ground cwd selection in real Git. The inner branch advances once and the
/// parent stays attached, with no false request to retry a successful commit.
async fn nested_checkout_commit() {
    let temp = tempfile::tempdir().unwrap();
    let (parent, _) = init_worktree(&temp.path().canonicalize().unwrap());
    real_git(&parent, &["checkout", "-qb", "parent-topic"]);
    let outer = real_git_output(&parent, &["rev-parse", "HEAD"]);
    let (child, sibling) = init_worktree(&parent);
    real_git(&child, &["checkout", "-qb", "inner"]);
    let old = real_git_output(&child, &["rev-parse", "HEAD"]);
    let mut grants = session_caveats(&parent);
    grants.fs_write = Scope::only([child.display().to_string()]);
    command(
        &WorktreeSession::default(),
        &parent,
        &grants,
        json!({"command":"git commit --allow-empty -m nested","cwd":child}),
        None,
        ExecOutcome::Passed,
    )
    .await;
    published(&sibling, &child, "inner", &old, "nested");
    assert_eq!(real_git_output(&parent, &["rev-parse", "HEAD"]), outer);
    assert_eq!(
        real_git_output(&parent, &["symbolic-ref", "--short", "HEAD"]),
        "parent-topic"
    );
}

async fn linked_worktree_commit() {
    let temp = tempfile::tempdir().unwrap();
    let (main, task) = init_worktree(&temp.path().canonicalize().unwrap());
    let old = real_git_output(&task, &["rev-parse", "HEAD"]);
    fs::write(task.join("f.txt"), "hi\n").unwrap();
    command(
        &WorktreeSession::default(),
        &task,
        &linked_grants(&task),
        json!({"command":"git add f.txt && git commit -q -m update"}),
        None,
        ExecOutcome::Passed,
    )
    .await;
    published(&main, &task, "task", &old, "update");
    assert_eq!(real_git_output(&task, &["show", "HEAD:f.txt"]), "hi");
    println!(
        "PASS confined_shell_git_commit_succeeds_in_a_linked_worktree_on_a_non_default_branch"
    );
}

/// #2686: keep the deterministic orphan fixture and require the typed failure
/// after the commit, with the task ref and checkout restored to the old tip.
async fn unrelated_commit_refuses_publication() {
    let temp = tempfile::tempdir().unwrap();
    let (main, task) = init_worktree(&temp.path().canonicalize().unwrap());
    let old = real_git_output(&main, &["rev-parse", "refs/heads/task"]);
    let tree = real_git_output(&main, &["rev-parse", "HEAD^{tree}"]);
    let unrelated_oid = real_git_output(&main, &["commit-tree", "-m", "unrelated", &tree]);
    let text = command(
        &WorktreeSession::default(),
        &task,
        &linked_grants(&task),
        json!({"command":format!("git checkout -q --detach {unrelated_oid} && git commit -q --allow-empty -m forged")}),
        None,
        ExecOutcome::Failed,
    ).await;
    assert!(text.contains("refused publication"), "{text}");
    assert_eq!(
        real_git_output(&main, &["rev-parse", "refs/heads/task"]),
        old
    );
    assert_eq!(
        real_git_output(&task, &["symbolic-ref", "HEAD"]),
        "refs/heads/task"
    );
    assert_eq!(real_git_output(&task, &["rev-parse", "HEAD"]), old);
    println!("PASS an_orphan_detached_commit_through_the_full_dispatch_reports_a_typed_failure_not_passed");
}

/// #2748: the task ref and its reflog must advance without changing any
/// tracked file, packed branch or administrative state in the original.
async fn packed_branch_commit() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let main = root.join("original");
    let task = root.join("task");
    fs::create_dir(&main).unwrap();
    real_git(&main, &["init", "-q", "-b", "original-topic"]);
    fs::write(main.join("seed"), "original content\n").unwrap();
    real_git(&main, &["add", "seed"]);
    real_git(&main, &["commit", "-qm", "initial"]);
    real_git(&main, &["branch", "existing"]);
    real_git(&main, &["pack-refs", "--all"]);
    let old = real_git_output(&main, &["rev-parse", "original-topic"]);
    let before = [
        "seed",
        ".git/HEAD",
        ".git/index",
        ".git/packed-refs",
        ".git/config",
    ]
    .map(|path| (path, fs::read(main.join(path)).unwrap()));
    let grants = newt_core::confined_exec::workspace_confined_caveats(&root);
    let session = WorktreeSession::default();
    for (source, cwd) in [
        ("git worktree add --detach ../task HEAD", &main),
        ("git checkout -b feat/x", &task),
    ] {
        command(
            &session,
            &main,
            &grants,
            json!({"command":source,"cwd":cwd}),
            None,
            ExecOutcome::Passed,
        )
        .await;
        assert_eq!(session.task_root(&main).unwrap().as_ref(), Some(&task));
    }
    fs::write(task.join("seed"), "task content\n").unwrap();
    command(
        &session,
        &main,
        &grants,
        json!({"command":"git add seed && git -c user.name=Fixture -c user.email=fixture@example.invalid commit -m change", "cwd":task}),
        None,
        ExecOutcome::Passed,
    ).await;
    published(&main, &task, "feat/x", &old, "change");
    assert_eq!(
        real_git_output(&task, &["show", "HEAD:seed"]),
        "task content"
    );
    assert!(main.join(".git/logs/refs/heads/feat/x").is_file());
    for (path, bytes) in before {
        assert_eq!(fs::read(main.join(path)).unwrap(), bytes, "{path}");
    }
    println!("PASS adoption_refs_real_checkout_and_commit_preserve_original");
}

/// #2757: an approved sibling keeps precisely the authority projected at
/// adoption. The library fixture also checks plan entry, release and lift.
async fn approved_sibling_commit() {
    let (_temp, main, task, _) = super::fixture();
    fs::write(main.join("seed"), "original contents").unwrap();
    real_git(&main, &["add", "seed"]);
    real_git(&main, &["commit", "-qm", "seed content"]);
    let old = real_git_output(&main, &["rev-parse", "HEAD"]);
    let before = ["seed", ".git/index", ".git/config"]
        .map(|path| (path, fs::read(main.join(path)).unwrap()));
    let mut base = Caveats {
        net: Scope::none(),
        ..Caveats::top()
    };
    newt_policy::caveats::lock_fs_to_workspace(&mut base, main.to_str().unwrap(), &[], &[]);
    let mut gate = approval::AllowOnce::default();
    let session = WorktreeSession::default();
    command(
        &session,
        &main,
        &base,
        json!({"command":"git worktree add -b task ../task"}),
        Some(&mut gate),
        ExecOutcome::Passed,
    )
    .await;
    assert_eq!(session.task_root(&main).unwrap().as_ref(), Some(&task));
    assert_eq!(gate.0.len(), 2);
    assert!(gate
        .0
        .iter()
        .all(|request| request.harness_bound && Path::new(&request.target) == task));
    for kind in [DenialKind::FsRead, DenialKind::FsWrite] {
        assert!(gate.0.iter().any(|r| r.kind == kind));
        assert!(gate.1.contains(&(kind, task.display().to_string())));
    }
    assert_eq!(gate.1.len(), 2);
    assert!(gate.2.is_empty());

    for source in [
        "printf changed > seed",
        "git add seed",
        "git -c user.name=Fixture -c user.email=fixture@example.invalid commit -m changed",
    ] {
        command(
            &session,
            &main,
            &base,
            json!({"command":source,"cwd":task}),
            None,
            ExecOutcome::Passed,
        )
        .await;
    }
    published(&main, &task, "task", &old, "changed");
    assert_eq!(real_git_output(&task, &["show", "HEAD:seed"]), "changed");
    for (path, bytes) in before {
        assert_eq!(fs::read(main.join(path)).unwrap(), bytes, "{path}");
    }
    println!("PASS plan_release_preserves_worktree_adoption governed commit");
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 15:50 EST | Date: 2026-12-27
