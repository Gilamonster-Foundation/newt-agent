//! #2813: the transcript command shapes through the real worker and hook image.
//! Real resources ground the unit fixture (which substitutes safe-subset for Brush).
use super::native::{
    init_worktree, init_worktree_format, real_git, real_git_output, session_caveats, TrailerGitTool,
};
use newt_core::{Caveats, NoMcp, Scope};
use std::path::Path;

pub fn run() {
    let journal = tempfile::tempdir().unwrap();
    newt_core::process_env::set_var(
        "NEWT_EVENT_JOURNAL",
        journal.path().join("events.jsonl").to_str().unwrap(),
    );
    newt_core::process_env::set_var("NEWT_SHELL_ENGINE", "brush");
    assert!(newt_core::confined_exec::kernel_fs_fence_available());
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        nested_creation_without_session_is_refused().await;
        commit_hook_descendants_keep_callers_config().await;
        for packed in [false, true] {
            commit_cleanup_preserves_shared_refs(true, packed).await;
            commit_cleanup_preserves_shared_refs(false, packed).await;
        }
        lingering_auto_merge_does_not_block_commit().await;
    });
    println!("REGRESSION_2813_CONFIRMED");
}

async fn dispatch(cwd: &Path, command: &str, caveats: &Caveats, signing: bool) -> String {
    newt_core::execute_tool(
        "run_command",
        &serde_json::json!({"command":command}),
        cwd.to_str().unwrap(),
        false,
        200,
        caveats,
        &mut NoMcp,
        None,
        None,
        None,
        None,
        None,
        None,
        Some(&TrailerGitTool(signing)),
        None,
        None,
        None,
        None,
        None,
        None,
    )
    .await
}

/// #2813 reg2-A: missing session collaborators cannot bypass creation admission.
async fn nested_creation_without_session_is_refused() {
    let temp = tempfile::tempdir().unwrap();
    let (main, _) = init_worktree(&temp.path().canonicalize().unwrap());
    let caveats = Caveats {
        fs_write: Scope::only([main.to_string_lossy().into_owned()]),
        ..Caveats::top()
    };
    let command = format!("cd '{}' && git worktree add -b agentic-refactor-wt agentic-refactor-wt HEAD 2>&1 | tail -5", main.display());
    let out = dispatch(&main, &command, &caveats, false).await;
    assert!(
        out.contains("capability denied") && out.contains("no worktree session is available"),
        "creation bypassed admission: {out}"
    );
    assert!(!main.join("agentic-refactor-wt").exists());
    assert!(!main.join(".git/refs/heads/agentic-refactor-wt").exists());
}

/// #3389: the broker's injected `-c` settings (hooksPath, signing) reach the
/// chained original pre-commit hook as `GIT_CONFIG_PARAMETERS`. A hook that
/// commits in a scratch repository must see the caller's configuration, not
/// the broker's helper hooks. Grounds the helper's environment for commits.
/// The main checkout is used: a linked worktree's private commit view adds
/// `GIT_COMMON_DIR`, a separate variable this case does not cover.
async fn commit_hook_descendants_keep_callers_config() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    let (main, wt) = init_worktree(&temp.path().canonicalize().unwrap());
    // The default branch is protected: use a checkout on the feature branch.
    real_git(
        &main,
        &["worktree", "remove", "--force", wt.to_str().unwrap()],
    );
    real_git(&main, &["checkout", "-qb", "feature"]);
    // The caller's `-c core.hooksPath` is exported to nested Git, as under plain
    // Git, so the scratch commit skips this very hook with `--no-verify`.
    // Shell hardening sets `core.hooksPath=/dev/null`; only an explicit caller
    // `-c core.hooksPath` chains an original hook, so the test supplies one.
    let hooks = main.join("caller-hooks");
    std::fs::create_dir(&hooks).unwrap();
    let hook = hooks.join("pre-commit");
    std::fs::write(
        &hook,
        concat!(
            "#!/bin/sh\nset -e\nroot=$PWD\nrm -rf scratch-3389\nmkdir scratch-3389\n",
            "printf '%s' \"${GIT_CONFIG_PARAMETERS-unset}\" > \"$root/hook-config-env\"\n",
            "cd scratch-3389\ngit init -q\nprintf x > f\ngit add f\n",
            "git -c user.name=n -c user.email=n@example.com -c commit.gpgsign=false commit -q --no-verify -m scratch\n",
            "(git config --show-origin --get core.hooksPath || echo none) > \"$root/hook-hookspath\"\n",
        ),
    )
    .unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(main.join("seed"), "changed by 3389").unwrap();
    newt_core::git_hardening::own_gitdir_grants(&main);
    let caveats = Caveats {
        fs_read: Scope::All,
        fs_write: Scope::only([main.to_string_lossy().into_owned()]),
        net: Scope::none(),
        ..Caveats::top()
    };
    let head = real_git_output(&main, &["rev-parse", "HEAD"]);
    let command = format!(
        "cd '{}' && git add seed && git -c core.hooksPath={} -c user.nickname='a b'\\''c!d' commit -q -m 'hook scratch'",
        main.display(),
        hooks.display()
    );
    let out = dispatch(&main, &command, &caveats, false).await;
    assert_ne!(
        real_git_output(&main, &["rev-parse", "HEAD"]),
        head,
        "{out}"
    );
    // The hook sees what plain Git exports for the caller: its argv `-c`
    // settings, in order (quoting included), and none of the broker's.
    // Shell hardening's `core.hooksPath=/dev/null` travels by `GIT_CONFIG_COUNT`,
    // which Git passes through untouched.
    let env = std::fs::read_to_string(main.join("hook-config-env")).unwrap();
    let caller = [
        ("core.hooksPath", hooks.to_str().unwrap()),
        ("user.nickname", "a b'c!d"),
    ];
    assert_eq!(env, newt_core::git_config_parameters(&caller));
    assert_eq!(
        std::fs::read_to_string(main.join("hook-hookspath"))
            .unwrap()
            .trim(),
        format!("command line:\t{}", hooks.display()),
        "the broker's hooks path reached the hook's descendants: {out}"
    );
    config_rendering_matches_real_git(&main);
}

/// #3389: the broker strips exactly the text it predicts Git exports for its
/// own settings, so that prediction must match a real Git byte for byte,
/// including a space, a single quote and an exclamation mark.
fn config_rendering_matches_real_git(repo: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let hooks = repo.join("render-hooks");
    std::fs::create_dir(&hooks).unwrap();
    let hook = hooks.join("pre-push");
    std::fs::write(
        &hook,
        "#!/bin/sh\nprintf '%s' \"$GIT_CONFIG_PARAMETERS\" > config-render\n",
    )
    .unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    let settings = [
        ("core.hooksPath", hooks.to_str().unwrap()),
        ("user.nickname", "a b'c!d"),
        ("gc.auto", "0"),
        ("user.signingkey", "plain"),
    ];
    let args: Vec<String> = settings
        .iter()
        .flat_map(|(key, value)| ["-c".to_owned(), format!("{key}={value}")])
        .chain(["hook", "run", "pre-push"].map(str::to_owned))
        .collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    real_git(repo, &args);
    assert_eq!(
        std::fs::read_to_string(repo.join("config-render")).unwrap(),
        newt_core::git_config_parameters(&settings)
    );
}

/// #2813 reg3-A: native AUTO_MERGE cleanup must not try to lock shared refs
/// after a successful detached commit. Grounds the broker reference-event policy.
/// #3296: real Git grounds the mocked substitution refusal: neither a prefix nor
/// a message substitution runs, HEAD stays unchanged, and literal retries preserve prose.
async fn commit_cleanup_preserves_shared_refs(heredoc: bool, packed: bool) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let (main, wt) = init_worktree_format(&root, if packed { "sha256" } else { "sha1" });
    if packed {
        real_git(&main, &["pack-refs", "--all"]);
    }
    // #2813: private views must resolve config includes at their real origin.
    std::fs::write(
        main.join("commit-settings"),
        "[i18n]\n commitEncoding = ISO-8859-1\n",
    )
    .unwrap();
    real_git(&main, &["config", "include.path", "../commit-settings"]);
    let packed_before = std::fs::read(main.join(".git/packed-refs")).ok();
    let original_head = real_git_output(&main, &["rev-parse", "HEAD"]);
    std::fs::write(wt.join("seed"), "changed by regression").unwrap();
    if heredoc {
        real_git(&wt, &["add", "seed"]);
    }
    let grant = newt_core::git_hardening::own_gitdir_grants(&wt);
    let caveats = Caveats {
        fs_read: Scope::All,
        fs_write: Scope::only([wt.to_string_lossy().into_owned()]),
        net: Scope::none(),
        ..Caveats::top()
    };
    for relative in ["refs", "logs", "packed-refs", "packed-refs.lock"] {
        assert!(!grant
            .write
            .iter()
            .any(|p| main.join(".git").join(relative).starts_with(p)));
    }
    let head_before = real_git_output(&wt, &["rev-parse", "HEAD"]);
    for source in [
        "touch prefix-ran && git commit --allow-empty -m \"Extract `touch substitution-ran`\"",
        "git commit --allow-empty -m \"Extract $(touch substitution-ran)\"",
    ] {
        let refused = dispatch(&wt, source, &caveats, false).await;
        assert!(
            refused.contains("command substitution") && refused.contains("No command ran"),
            "{refused}"
        );
        assert!(!wt.join("prefix-ran").exists());
        assert!(!wt.join("substitution-ran").exists());
        assert_eq!(real_git_output(&wt, &["rev-parse", "HEAD"]), head_before);
    }
    let command = if heredoc {
        "git commit -q -F - <<'EOF'\nfixture heredoc: `function` and $(literal)\nEOF\ngit log --oneline -1"
    } else {
        "git add seed && git commit -q -m 'fixture compound: `function` and $(literal)' && git log --oneline -2"
    };
    let command = format!("cd '{}' && {command}", wt.display());
    let out = dispatch(&wt, &command, &caveats, false).await;
    let message = real_git_output(&wt, &["log", "-1", "--format=%B"]);
    assert!(
        message.contains("native-git-broker-pipeline-fixture"),
        "broker did not publish: {out}"
    );
    assert!(message.contains("`function` and $(literal)"), "{message}");
    assert!(
        !out.contains("packed-refs.lock")
            && !out.contains("Operation not permitted")
            && !out.contains("Permission denied"),
        "commit cleanup tried to lock shared refs: {out}"
    );
    assert_eq!(
        std::fs::read(main.join(".git/packed-refs")).ok(),
        packed_before
    );
    assert_eq!(
        real_git_output(&main, &["rev-parse", "HEAD"]),
        original_head
    );
    assert_eq!(
        real_git_output(&wt, &["show", "HEAD:seed"]),
        "changed by regression"
    );
    assert_eq!(
        real_git_output(&wt, &["symbolic-ref", "HEAD"]),
        "refs/heads/task"
    );
    let raw = real_git_output(&wt, &["cat-file", "commit", "HEAD"]);
    assert!(!raw.contains("gpgsig "));
    assert!(
        raw.contains("\nencoding ISO-8859-1\n"),
        "relative config include was lost: {raw}"
    );
    // #2813 / PR #2818: the private Git view must preserve the real linked
    // worktree HEAD reflog for both an ordinary commit and an amendment.
    let first = real_git_output(&wt, &["rev-parse", "HEAD"]);
    let amended = dispatch(
        &wt,
        "git commit -q --amend -m 'amended reflog fixture'",
        &caveats,
        false,
    )
    .await;
    let second = real_git_output(&wt, &["rev-parse", "HEAD"]);
    assert_ne!(first, second, "amend did not publish: {amended}");
    assert_eq!(
        real_git_output(&wt, &["reflog", "show", "-2", "--format=%H", "HEAD"]),
        format!("{second}\n{first}"),
        "private commit/amend lost the real worktree HEAD reflog"
    );
    let log = std::fs::read_to_string(main.join(".git/worktrees/wt/logs/HEAD")).unwrap();
    for (old, new, prefix) in [
        (original_head.as_str(), first.as_str(), "commit:"),
        (first.as_str(), second.as_str(), "commit (amend):"),
    ] {
        let commit = real_git_output(&wt, &["cat-file", "commit", new]);
        let (headers, message) = commit.split_once("\n\n").unwrap();
        let committer = headers
            .lines()
            .find_map(|line| line.strip_prefix("committer "))
            .unwrap();
        assert!(
            log.contains(&format!(
                "{old} {new} {committer}\t{prefix} {}\n",
                message.lines().next().unwrap()
            )),
            "missing verified reflog transition: {log}"
        );
    }
    // The fixture signer deliberately refuses: private views must not turn a
    // required signature failure into an unsigned publication (#2813/#2720).
    if packed {
        let before = real_git_output(&wt, &["rev-parse", "HEAD"]);
        let refused = dispatch(
            &wt,
            "git commit -q --allow-empty -m signing-refusal; git log --oneline -1",
            &caveats,
            true,
        )
        .await;
        assert!(
            refused.contains("signing not exercised by this fixture"),
            "{refused}"
        );
        assert_eq!(real_git_output(&wt, &["rev-parse", "HEAD"]), before);
    }
    if !packed && !heredoc {
        let before = real_git_output(&wt, &["rev-parse", "HEAD"]);
        let mut replaceable = caveats.clone();
        replaceable.fs_write = Scope::only([
            wt.to_string_lossy().into_owned(),
            main.to_string_lossy().into_owned(),
        ]);
        let refused = dispatch(
            &wt,
            "git commit -q --allow-empty -m replaceable-admin",
            &replaceable,
            false,
        )
        .await;
        assert!(
            refused.contains("independently confined admin directory"),
            "{refused}"
        );
        assert_eq!(real_git_output(&wt, &["rev-parse", "HEAD"]), before);
    }
    if packed && !heredoc {
        let before = real_git_output(&wt, &["rev-parse", "HEAD"]);
        // #3388: AUTO_MERGE alone is no longer an unfinished operation; a
        // real marker (MERGE_HEAD) still is.
        std::fs::write(
            main.join(".git/worktrees/wt/MERGE_HEAD"),
            format!("{before}\n"),
        )
        .unwrap();
        let refused = dispatch(
            &wt,
            "git commit -q --allow-empty -m unfinished",
            &caveats,
            false,
        )
        .await;
        assert!(refused.contains("standalone git commit"), "{refused}");
        assert_eq!(real_git_output(&wt, &["rev-parse", "HEAD"]), before);
        std::fs::remove_file(main.join(".git/worktrees/wt/MERGE_HEAD")).unwrap();
    }
    let admin = main.join(".git/worktrees/wt");
    assert!(!std::fs::read_dir(admin).unwrap().any(|entry| entry
        .unwrap()
        .file_name()
        .to_string_lossy()
        .starts_with(".newt-commit-view-")));
}

/// #3388: a clean `git cherry-pick` leaves only `AUTO_MERGE` behind (not an
/// in-progress operation), and plain Git still commits. Grounds the broker's
/// in-progress marker list against real Git.
async fn lingering_auto_merge_does_not_block_commit() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let (main, wt) = init_worktree(&root);
    real_git(&main, &["checkout", "-q", "-b", "side"]);
    std::fs::write(main.join("picked"), "p").unwrap();
    real_git(&main, &["add", "picked"]);
    real_git(&main, &["commit", "-q", "-m", "picked"]);
    real_git(&main, &["checkout", "-q", "-"]);
    real_git(&wt, &["cherry-pick", "side"]);
    let admin = main.join(".git/worktrees/wt");
    // Whether a clean cherry-pick leaves AUTO_MERGE behind depends on the Git
    // version, so make the fixture deterministic: create it when absent.
    if !admin.join("AUTO_MERGE").exists() {
        let tree = real_git_output(&wt, &["rev-parse", "HEAD^{tree}"]);
        real_git(&wt, &["update-ref", "AUTO_MERGE", &tree]);
    }
    assert!(
        admin.join("AUTO_MERGE").exists(),
        "fixture lacks AUTO_MERGE"
    );
    assert!(!admin.join("CHERRY_PICK_HEAD").exists());
    let caveats = session_caveats(&wt);
    std::fs::write(wt.join("seed"), "after cherry-pick").unwrap();
    let before = real_git_output(&wt, &["rev-parse", "HEAD"]);
    let out = dispatch(
        &wt,
        "git commit -q -a -m 'after cherry-pick'",
        &caveats,
        false,
    )
    .await;
    let after = real_git_output(&wt, &["rev-parse", "HEAD"]);
    assert_ne!(
        before, after,
        "lingering AUTO_MERGE blocked the commit: {out}"
    );
    assert_eq!(
        real_git_output(&wt, &["show", "HEAD:seed"]),
        "after cherry-pick"
    );
    // Plain `git commit` deletes AUTO_MERGE and the private view never held the
    // real one, so the broker removes it: holds on any Git version.
    assert!(!admin.join("AUTO_MERGE").exists(), "AUTO_MERGE left behind");
    // Every real marker still refuses, naming itself and its resolution.
    for (marker, resolve) in [
        ("MERGE_HEAD", "git merge --abort"),
        ("CHERRY_PICK_HEAD", "git cherry-pick --abort"),
        ("REVERT_HEAD", "git revert --abort"),
        ("rebase-merge", "git rebase --abort"),
        ("rebase-apply", "git rebase --abort"),
        ("sequencer", "git cherry-pick --continue"),
    ] {
        let path = admin.join(marker);
        if marker.contains('-') || marker == "sequencer" {
            std::fs::create_dir(&path).unwrap();
        } else {
            std::fs::write(&path, format!("{after}\n")).unwrap();
        }
        std::fs::write(wt.join("seed"), marker).unwrap();
        let refused = dispatch(&wt, "git commit -q -a -m blocked", &caveats, false).await;
        assert!(refused.contains(&format!("({marker} exists)")), "{refused}");
        assert!(refused.contains(resolve), "{refused}");
        assert_eq!(real_git_output(&wt, &["rev-parse", "HEAD"]), after);
        if path.is_dir() {
            std::fs::remove_dir(&path).unwrap();
        } else {
            std::fs::remove_file(&path).unwrap();
        }
    }
}
