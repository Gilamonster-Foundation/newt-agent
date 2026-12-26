//! #3754. Ordinary checkout with a staged rebase, and a separate detached
//! linked worktree. Exercise real Git, the operator gate and the Brush worker.
//! Neither trial shares a checkout, home or configuration with the operator.
use super::{
    dispatch_with_operator, fixture, real_git, real_git_output, Operator, Scope, WorktreeSession,
};
use std::fs;

pub(super) async fn run() {
    let (_temp, main, _, _) = fixture();
    let file = main.join("part.txt");
    let change = |s: &str| {
        fs::write(&file, s).unwrap();
        real_git(&main, &["add", "part.txt"]);
        real_git(&main, &["commit", "-qm", s]);
    };
    change("initial");
    real_git(&main, &["switch", "-qc", "topic"]);
    change("topic");
    real_git(&main, &["switch", "-q", "main"]);
    change("main");
    real_git(&main, &["switch", "-q", "topic"]);
    let conflict = std::process::Command::new("git")
        .current_dir(&main)
        .args(["rebase", "main"])
        .output()
        .unwrap();
    assert!(!conflict.status.success());
    assert!(main.join(".git/rebase-merge").is_dir(), "{conflict:?}");
    fs::write(&file, "resolved").unwrap();
    real_git(&main, &["add", "part.txt"]);
    let mut caveats =
        newt_core::config::ToolPermissions::default().to_caveats(main.to_str().unwrap());
    newt_core::git_hardening::apply_cli_fs_grants(&mut caveats, main.to_str().unwrap());
    let session = WorktreeSession::default();
    let mut operator = Operator::new(true);
    let before = real_git_output(&main, &["rev-parse", "HEAD"]);
    let result = dispatch_with_operator(
        &session,
        &main,
        &caveats,
        "git commit -m resolved",
        &mut operator,
    )
    .await;
    let after = real_git_output(&main, &["rev-parse", "HEAD"]);
    eprintln!("staged rebase, operator {:?}: {result}", operator.asked);
    let committed = after != before
        && real_git_output(&main, &["log", "-1", "--format=%B"])
            .contains("native-git-broker-pipeline-fixture");
    fs::write(&file, "other").unwrap();
    let stash = dispatch_with_operator(&session, &main, &caveats, "git stash", &mut operator).await;
    eprintln!("stash, operator {:?}: {stash}", operator.asked);
    let stashed = !real_git_output(&main, &["stash", "list"]).is_empty();

    let (_temp, main, task, mut caveats) = fixture();
    fs::write(main.join("tracked"), "original").unwrap();
    real_git(&main, &["add", "tracked"]);
    real_git(&main, &["commit", "-qm", "tracked"]);
    let session = WorktreeSession::default();
    let mut operator = Operator::new(true);
    let out = dispatch_with_operator(
        &session,
        &main,
        &caveats,
        "git worktree add --detach ../task HEAD",
        &mut operator,
    )
    .await;
    assert!(out.contains("Adopted task worktree:"), "{out}");
    caveats.fs_write = Scope::only([task.to_string_lossy().into_owned()]);
    fs::write(task.join("tracked"), "dirty").unwrap();
    let admin = main
        .join(".git/worktrees/task")
        .to_string_lossy()
        .into_owned();
    let mut deny = Operator::new(false);
    let refused = dispatch_with_operator(
        &session,
        &main,
        &caveats,
        "git restore --worktree tracked",
        &mut deny,
    )
    .await;
    assert_eq!(
        deny.asked.as_slice(),
        std::slice::from_ref(&admin),
        "{refused}"
    );
    assert_eq!(fs::read_to_string(task.join("tracked")).unwrap(), "dirty");
    let mut operator = Operator::new(true);
    let out = dispatch_with_operator(
        &session,
        &main,
        &caveats,
        "git restore --worktree tracked",
        &mut operator,
    )
    .await;
    assert_eq!(operator.asked, deny.asked, "{out}");
    eprintln!("restore, operator {:?}: {out}", operator.asked);
    assert_eq!(
        fs::read_to_string(main.join("tracked")).unwrap(),
        "original"
    );
    assert_eq!(
        fs::read_to_string(task.join("tracked")).unwrap(),
        "original",
        "{out}"
    );
    let original = real_git_output(&main, &["rev-parse", "HEAD"]);
    fs::write(task.join("tracked"), "updated").unwrap();
    real_git(&task, &["add", "tracked"]);
    let mut operator = Operator::new(true);
    let out = dispatch_with_operator(
        &session,
        &main,
        &caveats,
        "git commit -m detached",
        &mut operator,
    )
    .await;
    assert_eq!(
        operator.asked,
        [
            admin,
            main.join(".git/objects").to_string_lossy().into_owned()
        ],
        "{out}"
    );
    assert_ne!(
        real_git_output(&task, &["rev-parse", "HEAD"]),
        original,
        "{out}"
    );
    assert!(
        real_git_output(&task, &["log", "-1", "--format=%B"])
            .contains("native-git-broker-pipeline-fixture"),
        "{out}"
    );
    assert_eq!(real_git_output(&main, &["rev-parse", "HEAD"]), original);
    assert!(committed, "{result}");
    assert!(stashed, "{stash}");
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:30 EST | Date: 2026-12-25
