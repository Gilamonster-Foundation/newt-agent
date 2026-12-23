use super::*;

#[test]
fn worktree_read_is_confined_to_the_worktree() {
    // #521: a flock read is fenced to the worktree — an absolute / `..` path
    // can't escape to the host, while a legitimate relative read still works.
    let repo = git_repo();
    let ws = WorktreeWorkspace::create(repo.path(), &worktree_id(), "HEAD", "true".into()).unwrap();
    assert_eq!(
        ws.read(&Scope::All, "hello.txt").as_deref(),
        Some("world\n")
    );
    assert!(
        ws.read(&Scope::All, "/etc/hostname").is_none(),
        "absolute read refused"
    );
    assert!(
        ws.read(&Scope::All, "../../../../etc/hostname").is_none(),
        ".. read refused"
    );
}

/// Grounds the scheduler's workspace mock: reads and edits use the directory
/// acquired when the flock starts, even if its name subsequently moves.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
#[ignore = "real git worktree and held directory"]
fn flock_file_io_uses_the_held_worktree() {
    let repo = git_repo();
    let mut ws = WorktreeWorkspace::create(repo.path(), "held", "HEAD", "true".into()).unwrap();
    let moved = repo.path().join("moved");
    std::fs::rename(ws.path(), &moved).unwrap();
    let read = ws.read(&Scope::All, "hello.txt");
    let written = ws.apply(
        &Scope::All,
        &[Edit {
            path: "note".into(),
            new_content: "updated".into(),
        }],
    );
    assert_eq!(read.as_deref().map(str::trim_end), Some("world"));
    assert_eq!(written, ["note"]);
    assert_eq!(
        std::fs::read_to_string(moved.join("note")).unwrap(),
        "updated"
    );
}

/// Grounds the scheduler's read and edit filters against an existing file
/// outside the worktree, including creation through a linked parent.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
#[ignore = "real git worktree and symlinks"]
fn flock_files_refuse_a_link_outside_the_worktree() {
    let repo = git_repo();
    let mut ws = WorktreeWorkspace::create(repo.path(), "links", "HEAD", "true".into()).unwrap();
    std::os::unix::fs::symlink(repo.path(), ws.path().join("link")).unwrap();
    let path = "link/hello.txt";
    let read = ws.read(&Scope::All, path);
    let edits = [path, "link/new/file"].map(|path| Edit {
        path: path.into(),
        new_content: "changed".into(),
    });
    let written = ws.apply(&Scope::All, &edits);
    assert_eq!((read, written), (None, vec![]));
    assert_eq!(
        std::fs::read_to_string(repo.path().join("hello.txt")).unwrap(),
        "world\n"
    );
    assert!(!repo.path().join("new").exists());
}

/// Grounds the scheduler's read filter when the grant itself is an in-tree link.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "real git worktree and symlink"]
fn flock_files_refuse_a_symlink_as_the_grant_directory() {
    let repo = git_repo();
    let ws = WorktreeWorkspace::create(repo.path(), "grant", "HEAD", "true".into()).unwrap();
    std::os::unix::fs::symlink(".", ws.path().join("docs")).unwrap();
    let path = "docs/hello.txt";
    assert_eq!(ws.read(&Scope::All, path).as_deref(), Some("world\n"));
    assert!(ws.read(&Scope::only(["docs".to_owned()]), path).is_none());
}

/// Grounds the scheduler's read/edit partitions in the real flock workspace.
/// Even a sibling inside the worktree is outside the directory grant.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
#[ignore = "real git worktree and symlinks"]
fn flock_files_use_the_directory_grant_for_each_open() {
    let repo = git_repo();
    let mut ws = WorktreeWorkspace::create(repo.path(), "docs", "HEAD", "true".into()).unwrap();
    let docs = ws.path().join("docs");
    std::fs::create_dir(&docs).unwrap();
    let scope = Scope::only(["./docs".to_owned()]);
    let path = "./docs/a/b.rs";
    let edit = |path: &str| Edit {
        path: path.into(),
        new_content: "hello".into(),
    };
    assert_eq!(ws.apply(&scope, &[edit(path)]), [path]);
    assert_eq!(ws.read(&scope, path).as_deref(), Some("hello"));
    let file = Scope::only([path.to_owned()]);
    assert_eq!(ws.read(&file, path).as_deref(), Some("hello"));
    assert!(ws.apply(&file, &[edit("./docs/a/b.rs/child")]).is_empty());
    assert!(ws.read(&file, "./docs/a/b.rs/child").is_none());
    assert!(ws.read(&scope, "hello.txt").is_none());

    std::os::unix::fs::symlink("..", docs.join("link")).unwrap();
    for grant in [&scope, &Scope::only(["docs/link".to_owned()])] {
        assert!(ws.read(grant, "docs/link/hello.txt").is_none());
        assert!(ws.apply(grant, &[edit("docs/link/new/file")]).is_empty());
    }
    assert!(!ws.path().join("new").exists());

    std::os::unix::fs::symlink("../hello.txt", docs.join("sibling")).unwrap();
    assert!(ws.read(&scope, "docs/sibling").is_none());
    assert!(ws.apply(&scope, &[edit("docs/sibling")]).is_empty());
    assert_eq!(
        ws.read(&Scope::All, "hello.txt")
            .as_deref()
            .map(str::trim_end),
        Some("world")
    );
}

#[test]
fn flock_shared_target_is_a_single_absolute_per_root_dir() {
    // #697: every leaf derives the SAME absolute target under the flock root, so
    // sequential leaves share it (incremental builds) and a leaf's own cwd
    // can't relativize it. The root must be platform-absolute — a bare
    // `/tmp/...` is NOT absolute on Windows (paths need a drive prefix), which
    // failed the Windows CI job.
    #[cfg(windows)]
    let root = Path::new(r"C:\tmp\throw");
    #[cfg(not(windows))]
    let root = Path::new("/tmp/throw");
    let a = flock_shared_target_dir(root);
    assert!(a.ends_with(".scratch/flock-target"), "{a:?}");
    assert!(a.is_absolute(), "must be absolute: {a:?}");
    assert_eq!(flock_shared_target_dir(root), a);
}

#[test]
fn git_failure_retains_the_process_exit_status() {
    let dir = tempfile::tempdir().unwrap();
    let error = git(dir.path(), &["newt-invalid-test-operation"])
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("status="),
        "stderr alone cannot explain an unsuccessful Git subprocess: {error}"
    );
}

/// #3370: a search of a tree is read back to the file and line, a path with
/// a colon or a space included, and output from another tree is not.
#[test]
fn a_search_of_a_tree_is_read_back_to_its_files_and_lines() {
    let tree = "1748db3c25825bf654e572df0616ad2c12d5c820";
    let out = format!(
        "{tree}:a:b/odd name.rs\u{0}1\u{0}    let total = compute_the_total(x);\n\
         {tree}:src.rs\u{0}2\u{0}    let total = compute_the_total(x);\n\
         0000:other.rs\u{0}3\u{0}not this tree\n\
         {tree}:broken.rs\u{0}not a number\u{0}text"
    );
    assert_eq!(
        grep_found(tree, &out),
        [
            (
                "a:b/odd name.rs".to_string(),
                1,
                "    let total = compute_the_total(x);".to_string()
            ),
            (
                "src.rs".to_string(),
                2,
                "    let total = compute_the_total(x);".to_string()
            ),
        ]
    );
}

/// Real-git tier: grounds `a_search_of_a_tree_is_read_back_…` and the
/// shepherd's mocked copy tests, which assume what `git grep` prints for a
/// staged tree. A copy is found where it still stands, and a line nothing
/// holds is not found.
#[test]
#[ignore = "real-git tier: run with --include-ignored"]
fn a_copy_left_where_it_was_is_found_in_the_staged_tree() {
    let repo = git_repo();
    std::fs::write(
        repo.path().join("big.rs"),
        "fn a() {}\n    let total = compute_the_total(x);\n",
    )
    .unwrap();
    git(repo.path(), &["add", "-A"]).unwrap();
    git(repo.path(), &["commit", "-qm", "big"]).unwrap();
    let ws = WorktreeWorkspace::create(repo.path(), "copy", "HEAD", "true".into()).unwrap();
    std::fs::write(
        ws.path().join("new.rs"),
        "let total = compute_the_total(x);\n",
    )
    .unwrap();
    let (tree, _) = ws.snapshot().unwrap();
    let found = ws.find_lines(
        &tree,
        &[
            "let total = compute_the_total(x);".to_string(),
            "nothing holds this line".to_string(),
        ],
    );
    let mut paths: Vec<(&str, usize)> = found.iter().map(|(p, n, _)| (p.as_str(), *n)).collect();
    paths.sort_unstable();
    assert_eq!(paths, [("big.rs", 2), ("new.rs", 1)]);
}

pub(crate) fn git_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    for args in [
        vec!["init", "-q"],
        vec!["config", "user.email", "t@t"],
        vec!["config", "user.name", "t"],
        // Keep line endings verbatim so checked-out content matches on
        // Windows runners (default autocrlf would turn "\n" into "\r\n").
        vec!["config", "core.autocrlf", "false"],
    ] {
        git(p, &args).unwrap();
    }
    std::fs::write(p.join("hello.txt"), "world\n").unwrap();
    git(p, &["add", "-A"]).unwrap();
    git(p, &["commit", "-qm", "init"]).unwrap();
    dir
}

#[test]
fn infer_test_command_priority() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(infer_test_command(dir.path()), None, "no markers → None");
    std::fs::write(dir.path().join("pyproject.toml"), "").unwrap();
    assert_eq!(infer_test_command(dir.path()).as_deref(), Some("pytest -x"));
    std::fs::write(dir.path().join("Cargo.toml"), "").unwrap();
    assert_eq!(
        infer_test_command(dir.path()).as_deref(),
        Some("cargo test")
    );
    std::fs::write(dir.path().join("justfile"), "").unwrap();
    assert_eq!(
        infer_test_command(dir.path()).as_deref(),
        Some("just check")
    );
}

#[test]
fn flock_normalize_commands_come_from_tooling_packs() {
    // #880: the toolchain→formatter mapping is DATA (newt_core::tooling), so
    // a Cargo repo resolves `cargo fmt` and an unmarked dir resolves nothing.
    // (The pack detection/merge/multiple-toolchain logic is tested in
    // newt_core::tooling; here we confirm the flock wires through to it.)
    let dir = tempfile::tempdir().unwrap();
    assert!(flock_normalize_commands(dir.path()).is_empty());
    std::fs::write(dir.path().join("Cargo.toml"), "").unwrap();
    assert!(flock_normalize_commands(dir.path()).contains(&"cargo fmt".to_string()));
}

#[test]
fn commit_to_branch_lands_work_visible_to_base() {
    let repo = git_repo();
    let mut ws = WorktreeWorkspace::create(repo.path(), "land1", "HEAD", "true".into()).unwrap();
    ws.apply(
        &Scope::All,
        &[Edit {
            path: "added.rs".into(),
            new_content: "pub fn f() {}\n".into(),
        }],
    );
    let (branch, sha) = ws
        .commit_to_branch("flock/land1", "newt", "newt@bot", "land it")
        .unwrap();
    assert_eq!(branch, "flock/land1");
    assert!(!sha.is_empty());
    // The branch lives in the SHARED object store → the base repo sees it and
    // it carries the work, even after the worktree is dropped.
    drop(ws);
    let files = git(
        repo.path(),
        &["ls-tree", "-r", "--name-only", "flock/land1"],
    )
    .unwrap();
    assert!(
        files.lines().any(|l| l == "added.rs"),
        "branch carries the work: {files}"
    );
    // Base working tree is untouched until a human merges the branch.
    assert!(
        !repo.path().join("added.rs").exists(),
        "base tree untouched until merge"
    );
}

#[test]
fn leaf_chains_off_prior_landed_tip() {
    // Leaf composition (#646): leaf B forks off leaf A's LANDED tip, so it
    // SEES A's work and its branch consolidates both — the property that
    // makes a multi-leaf one-shot run produce one coherent change instead of
    // N scattered single-step branches. (Real-fs tier; migrate per #514.)
    let repo = git_repo();

    // Leaf A: edit a.txt off HEAD, land flock/a.
    let mut wsa = WorktreeWorkspace::create(repo.path(), "a", "HEAD", "true".into()).unwrap();
    wsa.apply(
        &Scope::All,
        &[Edit {
            path: "a.txt".into(),
            new_content: "A\n".into(),
        }],
    );
    let (_a, sha_a) = wsa.commit_to_branch("flock/a", "n", "n@b", "a").unwrap();
    drop(wsa);

    // Leaf B forks off A's landed sha — it MUST see a.txt (the chain).
    let mut wsb = WorktreeWorkspace::create(repo.path(), "b", &sha_a, "true".into()).unwrap();
    assert!(
        wsb.read(&Scope::All, "a.txt").is_some(),
        "leaf B forked off A's tip sees A's file"
    );
    wsb.apply(
        &Scope::All,
        &[Edit {
            path: "b.txt".into(),
            new_content: "B\n".into(),
        }],
    );
    wsb.commit_to_branch("flock/b", "n", "n@b", "b").unwrap();
    drop(wsb);

    // flock/b is the single CONSOLIDATED tip — it carries BOTH leaves' work.
    let files = git(repo.path(), &["ls-tree", "-r", "--name-only", "flock/b"]).unwrap();
    assert!(
        files.lines().any(|l| l == "a.txt"),
        "consolidated tip has a.txt: {files}"
    );
    assert!(
        files.lines().any(|l| l == "b.txt"),
        "consolidated tip has b.txt: {files}"
    );
}

#[test]
fn same_head_siblings_consolidate_into_one_tip_containing_both() {
    let repo = git_repo();
    let mut a = WorktreeWorkspace::create(repo.path(), "sibling-a", "HEAD", "true".into()).unwrap();
    a.apply(
        &Scope::All,
        &[Edit {
            path: "a.txt".into(),
            new_content: "A\n".into(),
        }],
    );
    let (branch_a, _) = a
        .commit_to_branch("flock/sibling-a", "n", "n@b", "a")
        .unwrap();
    drop(a);

    let mut b = WorktreeWorkspace::create(repo.path(), "sibling-b", "HEAD", "true".into()).unwrap();
    b.apply(
        &Scope::All,
        &[Edit {
            path: "b.txt".into(),
            new_content: "B\n".into(),
        }],
    );
    let (branch_b, _) = b
        .commit_to_branch("flock/sibling-b", "n", "n@b", "b")
        .unwrap();
    drop(b);

    let (consolidated, _) = WorktreeWorkspace::consolidate_branches(
        repo.path(),
        "sibling-result",
        "HEAD",
        &[branch_a, branch_b],
        "n",
        "n@b",
    )
    .unwrap();
    let files = git(
        repo.path(),
        &["ls-tree", "-r", "--name-only", &consolidated],
    )
    .unwrap();
    assert!(files.lines().any(|line| line == "a.txt"), "{files}");
    assert!(files.lines().any(|line| line == "b.txt"), "{files}");
}

#[test]
fn commit_to_branch_errs_with_no_changes() {
    let repo = git_repo();
    let ws = WorktreeWorkspace::create(repo.path(), "land2", "HEAD", "true".into()).unwrap();
    assert!(
        ws.commit_to_branch("flock/land2", "n", "n@b", "noop")
            .is_err(),
        "no changes → nothing to land"
    );
}

/// Grounds the mocked rule a shepherd round relies on (`FakeHost::land` in
/// newt-core's `shepherd_tests.rs`: a landing is handed a tree and commits
/// exactly that tree). Real git, because "the commit holds this tree" is a
/// property of git's object store.
#[test]
fn a_snapshot_lands_as_its_own_tree_whatever_is_written_afterwards() {
    let repo = git_repo();
    let mut ws = WorktreeWorkspace::create(repo.path(), "pin1", "HEAD", "true".into()).unwrap();
    ws.apply(
        &Scope::All,
        &[Edit {
            path: "judged.rs".into(),
            new_content: "pub fn judged() {}\n".into(),
        }],
    );
    let (tree, diff) = ws.snapshot().unwrap();
    // After the snapshot: the judged file is rewritten and a file nobody
    // judged appears. Neither may reach the commit.
    ws.apply(
        &Scope::All,
        &[
            Edit {
                path: "judged.rs".into(),
                new_content: "pub fn rewritten() {}\n".into(),
            },
            Edit {
                path: "late.rs".into(),
                new_content: "pub fn late() {}\n".into(),
            },
        ],
    );

    let (branch, _) = ws
        .commit_tree(&tree, "flock/pin1", "n", "n@b", "land the judged tree")
        .unwrap();

    let landed = git(repo.path(), &["rev-parse", &format!("{branch}^{{tree}}")]).unwrap();
    assert_eq!(landed, tree);
    let files = git(repo.path(), &["ls-tree", "-r", "--name-only", &branch]).unwrap();
    assert!(!files.lines().any(|l| l == "late.rs"), "{files}");
    let against_base = git(
        repo.path(),
        &["diff", "--no-ext-diff", "--no-textconv", "HEAD", &branch],
    )
    .unwrap();
    assert_eq!(against_base, diff, "the commit is the diff that was judged");
}

/// A stage that fails is an error. It used to be ignored, and the diff of the
/// index as it was before then read as "nothing changed since". Real git,
/// because the fixture is something git itself refuses to stage: a nested
/// repository with no commit. Only the stage fails, so a `snapshot` that
/// ignored it would answer with the first change's tree and diff.
#[test]
fn a_snapshot_fails_when_staging_fails_and_does_not_answer_from_the_old_index() {
    let repo = git_repo();
    let mut ws = WorktreeWorkspace::create(repo.path(), "pin2", "HEAD", "true".into()).unwrap();
    ws.apply(
        &Scope::All,
        &[Edit {
            path: "first.rs".into(),
            new_content: "pub fn first() {}\n".into(),
        }],
    );
    let (_, first) = ws.snapshot().unwrap();
    assert!(first.contains("first.rs"), "{first}");

    let nested = ws.path().join("vendored");
    std::fs::create_dir(&nested).unwrap();
    git(&nested, &["init", "-q"]).unwrap();
    std::fs::write(nested.join("f.rs"), "pub fn f() {}\n").unwrap();

    assert!(ws.snapshot().is_err());
    assert_eq!(ws.diff(), "", "not the first change's diff in its place");
}

/// The file `<worktree>/.git` is inside the worktree, where what a step
/// builds may write. Rewritten to name the operator's own git directory, it
/// used to send the host's staging and landing there: the landing moved the
/// operator's `HEAD` to the step's branch and replaced their index. Real git:
/// which repository a command acts on is git's own resolution, and the mocked
/// round (`FakeHost` in newt-core's `shepherd_tests.rs`) assumes a landing
/// touches nothing but its own branch.
#[test]
fn a_rewritten_worktree_pointer_does_not_send_a_landing_to_the_operators_checkout() {
    let repo = git_repo();
    let operator = |args: &[&str]| git(repo.path(), args).unwrap();
    std::fs::write(repo.path().join("staged.txt"), "the operator's own work\n").unwrap();
    operator(&["add", "staged.txt"]);
    let (head, status) = (
        operator(&["symbolic-ref", "HEAD"]),
        operator(&["status", "--porcelain"]),
    );
    let base = operator(&["rev-parse", "HEAD"]);

    let mut ws = WorktreeWorkspace::create(repo.path(), "pin3", "HEAD", "true".into()).unwrap();
    ws.apply(
        &Scope::All,
        &[Edit {
            path: "step.rs".into(),
            new_content: "pub fn step() {}\n".into(),
        }],
    );
    let git_dir = operator(&["rev-parse", "--absolute-git-dir"]);
    std::fs::write(ws.path().join(".git"), format!("gitdir: {git_dir}\n")).unwrap();

    let (tree, diff) = ws.snapshot().unwrap();
    assert!(
        diff.contains("step.rs") && !diff.contains("staged.txt"),
        "{diff}"
    );
    let (branch, _) = ws
        .commit_tree(&tree, "flock/pin3", "n", "n@b", "land the step")
        .unwrap();

    assert_eq!(operator(&["symbolic-ref", "HEAD"]), head, "their branch");
    assert_eq!(operator(&["status", "--porcelain"]), status, "their index");
    assert_eq!(operator(&["rev-parse", &format!("{branch}^")]), base);
    let landed = operator(&["ls-tree", "-r", "--name-only", &branch]);
    assert!(landed.lines().any(|l| l == "step.rs"), "{landed}");
    assert!(!landed.lines().any(|l| l == "staged.txt"), "{landed}");
}

#[test]
fn worktree_isolates_reads_and_writes() {
    let repo = git_repo();
    let mut ws = WorktreeWorkspace::create(repo.path(), "t1", "HEAD", "true".into()).unwrap();

    // files() lists tracked files; read() reads them (line-ending-tolerant).
    assert!(ws.files().iter().any(|f| f == "hello.txt"));
    assert_eq!(
        ws.read(&Scope::All, "hello.txt")
            .as_deref()
            .map(str::trim_end),
        Some("world")
    );
    assert_eq!(ws.read(&Scope::All, "nope.txt"), None);

    // apply() writes into the WORKTREE, not the live tree.
    let written = ws.apply(
        &Scope::All,
        &[Edit {
            path: "src/new.rs".into(),
            new_content: "fn main() {}\n".into(),
        }],
    );
    assert_eq!(written, vec!["src/new.rs".to_string()]);
    assert_eq!(
        ws.read(&Scope::All, "src/new.rs").as_deref(),
        Some("fn main() {}\n")
    );
    assert!(
        !repo.path().join("src/new.rs").exists(),
        "edit must NOT touch the live tree"
    );
}

// run_test shells the platform shell; the assertions below use POSIX
// commands, so they're Unix-only (the deploy targets are macOS + Linux).
#[cfg(unix)]
#[test]
fn run_test_passes_and_reports_failure() {
    // run_test now runs CONFINED (P4). Where the kernel fence is available the
    // verify runs under it; where it is not, it fails closed (never runs the
    // repo-controlled command unconfined).
    // Confined-and-runs requires BOTH the kernel fs fence AND a resolvable
    // DenyAll net guard; where the guard is absent (a `-p newt-agent` build
    // that does not compile `newt-net-guard`, run from a non-`newt` harness)
    // the confined verify fails closed — secure, but not the "pass" outcome.
    let confinable = newt_core::confined_exec::kernel_fs_fence_available()
        && newt_core::confined_exec::net_guard_available();
    let repo = git_repo();
    let ok =
        WorktreeWorkspace::create(repo.path(), "t2a", "HEAD", "test -f hello.txt".into()).unwrap();
    let bad = WorktreeWorkspace::create(repo.path(), "t2b", "HEAD", "exit 3".into()).unwrap();
    if confinable {
        assert!(ok.run_test().0, "committed file present → pass (confined)");
        assert!(!bad.run_test().0, "non-zero exit → fail");
    } else {
        // Off the normative Linux+Landlock platform the confined outcome is
        // backend-dependent (macOS Seatbelt may confine-and-run, or the spawn
        // fails closed) — both secure. Assert the invariant that holds either
        // way: a non-zero-exit verify is NEVER reported as passing.
        assert!(
            !bad.run_test().0,
            "a failing verify must never be reported as passing"
        );
    }
}

#[cfg(unix)]
#[test]
fn set_test_command_changes_the_command_that_runs() {
    // Production regression: Workspace's default setter used to discard
    // the per-leaf verify command, so the runner silently repeated its
    // inferred command instead. Observe the command's exit outcome rather
    // than the setter call itself.
    if !(newt_core::confined_exec::kernel_fs_fence_available()
        && newt_core::confined_exec::net_guard_available())
    {
        return;
    }
    let repo = git_repo();
    let mut ws =
        WorktreeWorkspace::create(repo.path(), "verify-setter", "HEAD", "true".into()).unwrap();
    assert!(ws.run_test().0, "the original command passes");

    ws.set_test_command("false");

    assert!(
        !ws.run_test().0,
        "the installed per-leaf command must run and fail"
    );
}

#[test]
fn cleanup_removes_the_worktree() {
    let repo = git_repo();
    let path = {
        let ws = WorktreeWorkspace::create(repo.path(), "t3", "HEAD", "true".into()).unwrap();
        let p = ws.path().to_path_buf();
        assert!(p.exists());
        p
        // ws dropped here → cleanup()
    };
    assert!(!path.exists(), "Drop removed the worktree");
}

/// #3370: the worktree made for what a run landed outlives its creator, has
/// the run's branch checked out (so a push from it names that branch), and
/// is a linked worktree of the repository. Without a branch it is detached.
#[test]
fn a_kept_worktree_has_its_branch_checked_out_and_outlives_the_call() {
    let repo = git_repo();
    git(repo.path(), &["branch", "flock/landed"]).unwrap();

    let path =
        WorktreeWorkspace::create_kept(repo.path(), "kept1", "flock/landed", Some("flock/landed"))
            .unwrap();
    assert_eq!(
        git(&path, &["branch", "--show-current"]).unwrap(),
        "flock/landed"
    );
    assert!(path.join("hello.txt").is_file());
    assert!(path.join(".git").is_file(), "a linked worktree");

    let detached = WorktreeWorkspace::create_kept(repo.path(), "kept2", "HEAD", None).unwrap();
    assert_eq!(git(&detached, &["branch", "--show-current"]).unwrap(), "");

    // A branch is checked out in one place only: asking for it again fails
    // rather than returning a worktree that is not on it.
    assert!(WorktreeWorkspace::create_kept(
        repo.path(),
        "kept3",
        "flock/landed",
        Some("flock/landed")
    )
    .is_err());
    assert!(!repo.path().join(".scratch/worktrees/kept3").exists());
}
