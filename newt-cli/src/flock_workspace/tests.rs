use super::*;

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
    let ws = WorktreeWorkspace::create(repo.path(), "copy", "HEAD").unwrap();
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
fn commit_tree_lands_work_visible_to_base() {
    let repo = git_repo();
    let ws = WorktreeWorkspace::create(repo.path(), "land1", "HEAD").unwrap();
    std::fs::write(ws.path().join("added.rs"), "pub fn f() {}\n").unwrap();
    let (branch, sha) = ws
        .commit_tree(
            &ws.snapshot().unwrap().0,
            "flock/land1",
            "newt",
            "newt@bot",
            "land it",
        )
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
    let wsa = WorktreeWorkspace::create(repo.path(), "a", "HEAD").unwrap();
    std::fs::write(wsa.path().join("a.txt"), "A\n").unwrap();
    let (_a, sha_a) = wsa
        .commit_tree(&wsa.snapshot().unwrap().0, "flock/a", "n", "n@b", "a")
        .unwrap();
    drop(wsa);

    // Leaf B forks off A's landed sha — it MUST see a.txt (the chain).
    let wsb = WorktreeWorkspace::create(repo.path(), "b", &sha_a).unwrap();
    assert!(
        wsb.path().join("a.txt").is_file(),
        "leaf B forked off A's tip sees A's file"
    );
    std::fs::write(wsb.path().join("b.txt"), "B\n").unwrap();
    wsb.commit_tree(&wsb.snapshot().unwrap().0, "flock/b", "n", "n@b", "b")
        .unwrap();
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
    let a = WorktreeWorkspace::create(repo.path(), "sibling-a", "HEAD").unwrap();
    std::fs::write(a.path().join("a.txt"), "A\n").unwrap();
    let (branch_a, _) = a
        .commit_tree(&a.snapshot().unwrap().0, "flock/sibling-a", "n", "n@b", "a")
        .unwrap();
    drop(a);

    let b = WorktreeWorkspace::create(repo.path(), "sibling-b", "HEAD").unwrap();
    std::fs::write(b.path().join("b.txt"), "B\n").unwrap();
    let (branch_b, _) = b
        .commit_tree(&b.snapshot().unwrap().0, "flock/sibling-b", "n", "n@b", "b")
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
fn commit_tree_errs_with_no_changes() {
    let repo = git_repo();
    let ws = WorktreeWorkspace::create(repo.path(), "land2", "HEAD").unwrap();
    assert!(
        ws.commit_tree(&ws.snapshot().unwrap().0, "flock/land2", "n", "n@b", "noop")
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
    let ws = WorktreeWorkspace::create(repo.path(), "pin1", "HEAD").unwrap();
    std::fs::write(ws.path().join("judged.rs"), "pub fn judged() {}\n").unwrap();
    let (tree, diff) = ws.snapshot().unwrap();
    // After the snapshot: the judged file is rewritten and a file nobody
    // judged appears. Neither may reach the commit.
    std::fs::write(ws.path().join("judged.rs"), "pub fn rewritten() {}\n").unwrap();
    std::fs::write(ws.path().join("late.rs"), "pub fn late() {}\n").unwrap();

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
    let ws = WorktreeWorkspace::create(repo.path(), "pin2", "HEAD").unwrap();
    std::fs::write(ws.path().join("first.rs"), "pub fn first() {}\n").unwrap();
    let (_, first) = ws.snapshot().unwrap();
    assert!(first.contains("first.rs"), "{first}");

    let nested = ws.path().join("vendored");
    std::fs::create_dir(&nested).unwrap();
    git(&nested, &["init", "-q"]).unwrap();
    std::fs::write(nested.join("f.rs"), "pub fn f() {}\n").unwrap();

    assert!(ws.snapshot().is_err());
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

    let ws = WorktreeWorkspace::create(repo.path(), "pin3", "HEAD").unwrap();
    std::fs::write(ws.path().join("step.rs"), "pub fn step() {}\n").unwrap();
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
fn cleanup_removes_the_worktree() {
    let repo = git_repo();
    let path = {
        let ws = WorktreeWorkspace::create(repo.path(), "t3", "HEAD").unwrap();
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
