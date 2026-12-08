use super::*;
use std::path::Path;
use std::process::Command;

/// A `git` invocation with the developer's ambient environment removed.
///
/// Every real-git call in `lib_tests` MUST be built here. A test that inherits
/// configuration it did not ask for does not merely fail, it *misattributes*:
/// it reports a defect in whatever branch happened to be under test (#2221 —
/// `tag.gpgsign = true` turned a bare `git tag` into an annotated signed tag,
/// which needs an editor and fails headless, and three innocent recovery
/// branches were nearly written up as broken because of it).
///
/// `current_dir` alone does NOT protect you: the `GIT_DIR` family points git at
/// another repo regardless of cwd, which is exactly what happens when this
/// suite runs under a git hook.
fn git_cmd(dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(dir)
        // Ambient config: global and system are the ones a human edits.
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        // Identity, so scrubbing global config cannot leave `commit` with none.
        // These override config, so call sites need no `-c user.name=...`.
        .env("GIT_AUTHOR_NAME", "Tester")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "Tester")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        // Nothing may block on a human.
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_PAGER", "cat")
        .env_remove("EDITOR")
        .env_remove("GIT_EDITOR")
        .env_remove("VISUAL")
        .env_remove("GIT_ASKPASS")
        .env_remove("SSH_ASKPASS");
    // The GIT_DIR family: inherited whenever the suite runs under a hook.
    for var in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_COMMON_DIR",
        "GIT_NAMESPACE",
        "GIT_CEILING_DIRECTORIES",
        "GIT_PREFIX",
    ] {
        cmd.env_remove(var);
    }
    cmd
}

fn git(dir: &Path, args: &[&str]) {
    let ok = git_cmd(dir)
        .args(args)
        .status()
        .expect("git runs")
        .success();
    assert!(ok, "git {args:?} failed");
}

/// A temp repo with one commit on `a.txt`.
fn repo_with_commit() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    git(p, &["init", "-q", "-b", "main"]);
    std::fs::write(p.join("a.txt"), "hello\n").unwrap();
    git(p, &["add", "a.txt"]);
    git(p, &["commit", "-q", "-m", "first commit"]);
    dir
}

/// [`repo_with_commit`], checked out onto a non-default branch. For tests
/// that go on to commit/amend/rebase THROUGH the `git` tool or `GitEngine`
/// (not raw `git`) — those are refused on `main` by
/// `refuse_if_default_branch` (F32/#2537), and a test exercising ordinary
/// mutation isn't exercising that guard.
fn repo_with_commit_on_task_branch() -> tempfile::TempDir {
    let dir = repo_with_commit();
    git(dir.path(), &["checkout", "-q", "-b", "task"]);
    dir
}

/// A temp repo with three commits: `c1` adds `a.txt`, `c2` adds `b.txt`, `c3`
/// modifies `a.txt`. Returns the dir plus each commit's real `git rev-parse`
/// oid, oldest first, so revision/range/pathspec tests can assert against
/// real git's own idea of the history shape.
fn rev_parse(dir: &Path, rev: &str) -> String {
    String::from_utf8(
        git_cmd(dir)
            .args(["rev-parse", rev])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_string()
}

fn repo_with_history() -> (tempfile::TempDir, Vec<String>) {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    let mut ids = Vec::new();
    git(p, &["init", "-q", "-b", "main"]);
    std::fs::write(p.join("a.txt"), "hello\n").unwrap();
    git(p, &["add", "a.txt"]);
    git(p, &["commit", "-q", "-m", "c1: add a.txt"]);
    ids.push(rev_parse(p, "HEAD"));
    std::fs::write(p.join("b.txt"), "world\n").unwrap();
    git(p, &["add", "b.txt"]);
    git(p, &["commit", "-q", "-m", "c2: add b.txt"]);
    ids.push(rev_parse(p, "HEAD"));
    std::fs::write(p.join("a.txt"), "hello again\n").unwrap();
    git(p, &["add", "a.txt"]);
    git(p, &["commit", "-q", "-m", "c3: modify a.txt"]);
    ids.push(rev_parse(p, "HEAD"));
    (dir, ids)
}

use newt_core::agentic::GitTool as _;

fn tool(dir: &Path) -> LocalGitTool {
    LocalGitTool {
        root: dir.to_path_buf(),
        author: Author {
            name: "newt-agent[bot]".into(),
            email: "bot@example.com".into(),
        },
        // The canonical attribution the session would refresh from the live
        // model + resolved identity. `from_runtime` is tool-less, so this
        // is deterministic in tests (no wall clock, no subprocess).
        attribution: Some(newt_core::attribution::CommitAttribution::from_runtime(
            "qwen3:30b",
            None,
            "noreply@newt-agent.com",
        )),
        commit_succeeded: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        contributors_consumed: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        signer: None,
        served_model: Default::default(),
    }
}

fn commit_count(dir: &Path) -> usize {
    let out = git_cmd(dir)
        .args(["rev-list", "--count", "HEAD"])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).trim().parse().unwrap()
}

fn head_message(dir: &Path) -> String {
    let out = git_cmd(dir)
        .args(["log", "-1", "--pretty=%B"])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).to_string()
}

/// Real `git status --porcelain` — ground truth for "the working tree ==
/// HEAD" (#2485), independent of the embedded engine's own status scan.
fn git_status_porcelain(dir: &Path) -> String {
    let out = git_cmd(dir)
        .args(["status", "--porcelain"])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).to_string()
}

#[cfg(test)]
mod ambient_environment {
    use super::*;

    /// Regression for #2221: the real-git fixtures inherited the developer's
    /// git environment. With `tag.gpgsign = true` a bare `git tag <name>`
    /// becomes an annotated *signed* tag, which needs an editor and fails
    /// headless. CI never saw it (clean runner config), so the suite reported
    /// a defect in whatever branch happened to be under test — three innocent
    /// recovery branches were nearly written up as broken on exactly this.
    ///
    /// Asserted as a differential: same repo, same command, the scrub is the
    /// only variable. The unscrubbed probe is what keeps this from going
    /// vacuously green if the hazard ever stops reproducing.
    #[test]
    fn git_cmd_defeats_a_poisoned_global_config() {
        let dir = repo_with_commit();
        let p = dir.path();

        let poison = p.join("poisoned.gitconfig");
        std::fs::write(&poison, "[tag]\n\tgpgsign = true\n").unwrap();

        // The hazard is live: an unscrubbed git honours the poisoned config.
        let seen = Command::new("git")
            .current_dir(p)
            .env("GIT_CONFIG_GLOBAL", &poison)
            .args(["config", "--get", "tag.gpgsign"])
            .output()
            .expect("git runs");
        assert_eq!(
            String::from_utf8_lossy(&seen.stdout).trim(),
            "true",
            "fixture no longer reproduces #2221; this test would be vacuous"
        );

        // Unscrubbed, that config changes what `git tag` builds: it either
        // refuses for want of an editor, or writes an annotated tag object.
        // All three stdio streams are closed because there is a third outcome
        // (#2483): with no editor configured git falls back to `vi`, which
        // waits forever on an inherited terminal. Closing stdin alone is not
        // enough — vim then reads its keys from a terminal on stderr.
        let unscrubbed = Command::new("git")
            .current_dir(p)
            .env("GIT_CONFIG_GLOBAL", &poison)
            .env_remove("EDITOR")
            .env_remove("GIT_EDITOR")
            .env_remove("VISUAL")
            .args(["tag", "poisoned"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .expect("git runs");
        if unscrubbed.success() {
            assert_eq!(
                object_type(p, "refs/tags/poisoned"),
                "tag",
                "poisoned config should have produced an annotated tag"
            );
        }

        // The fixture helper must be immune to all of it.
        git(p, &["tag", "clean"]);
        assert_eq!(
            object_type(p, "refs/tags/clean"),
            "commit",
            "ambient config leaked into the fixture helper"
        );
    }

    /// The `GIT_DIR` family points git at another repository regardless of
    /// `current_dir`, which is what happens when this suite runs under a git
    /// hook. `git -C` does not protect you; only removing the vars does.
    #[test]
    fn git_cmd_removes_the_git_dir_family() {
        let dir = repo_with_commit();
        let envs: std::collections::HashMap<_, _> = git_cmd(dir.path())
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|v| v.to_string_lossy().into_owned()),
                )
            })
            .collect();

        for var in [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_INDEX_FILE",
            "GIT_COMMON_DIR",
        ] {
            assert_eq!(
                envs.get(var),
                Some(&None),
                "{var} must be removed, not merely left inherited"
            );
        }
        assert_eq!(
            envs.get("GIT_CONFIG_GLOBAL").and_then(|v| v.as_deref()),
            Some("/dev/null"),
            "global config must be pinned away from the developer's ~/.gitconfig"
        );
    }

    fn object_type(dir: &Path, refname: &str) -> String {
        let out = git_cmd(dir)
            .args(["cat-file", "-t", refname])
            .output()
            .expect("git runs");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }
}

// Families beside this file. Both attributes are required: rustc needs only
// the `#[path]`, but the ratchets' shared scanner resolves a child ONLY when
// a `#[cfg(test)]` immediately precedes the `mod` (#2149).
#[cfg(test)]
#[path = "attribution.rs"]
mod attribution;
#[cfg(test)]
#[path = "branch_list.rs"]
mod branch_list;
#[cfg(test)]
#[path = "checkout_branch.rs"]
mod checkout_branch;
#[cfg(test)]
#[path = "engine_read.rs"]
mod engine_read;
#[cfg(test)]
#[path = "signing.rs"]
mod signing;

#[path = "engine_write.rs"]
mod engine_write;
#[cfg(test)]
#[path = "git_scope.rs"]
mod git_scope;
#[cfg(test)]
#[path = "log_diff_operands.rs"]
mod log_diff_operands;
#[cfg(test)]
#[path = "rebase.rs"]
mod rebase;
#[cfg(test)]
#[path = "scoped_legacy.rs"]
mod scoped_legacy;
#[cfg(test)]
#[path = "stash_and_unknown.rs"]
mod stash_and_unknown;
#[cfg(test)]
#[path = "tool_dispatch.rs"]
mod tool_dispatch;
#[cfg(test)]
#[path = "tool_surface.rs"]
mod tool_surface;
#[path = "worktree_cwd.rs"]
mod worktree_cwd;

/// #2936 review: the trailer a commit carries must name the model that served
/// the round, not the requested one captured at turn start. A router such as
/// `openrouter/auto` serves a different model. RED before: both the git tool
/// and its native commit policy finalized with the requested `qwen3:30b`.
#[test]
fn commit_trailer_credits_the_served_model() {
    // Finalizing touches no repository, so no directory is needed.
    let tool = tool(Path::new("unused"));
    assert!(tool
        .finalize_commit_message("subject")
        .contains("qwen3:30b"));

    tool.note_served_model("routed/model-x");
    let direct = tool.finalize_commit_message("subject");
    let native = tool
        .native_commit_policy()
        .unwrap()
        .finalize_message("subject")
        .unwrap();
    for message in [direct, native] {
        assert!(message.contains("routed/model-x"), "{message}");
        assert!(!message.contains("qwen3:30b"), "{message}");
    }
}

/// The line a review owes every commit is the one the finalizer renders for
/// the served model. RED before: the policy named no model line, so a commit
/// carrying newt's provenance without its model's credit passed review.
#[test]
fn the_owed_model_line_is_the_one_the_finalizer_renders() {
    let tool = tool(Path::new("unused"));
    tool.note_served_model("routed/model-x");
    let policy = tool.native_commit_policy().unwrap();
    let line = policy.model_line().expect("an envelope names its model");
    assert!(
        line.starts_with("Co-authored-by: routed/model-x ("),
        "{line}"
    );
    let message = policy.finalize_message("subject").unwrap();
    assert!(message.lines().any(|l| l == line), "{message}");
}

/// #2936 review round 2: a router can serve model A for an edit and model B
/// for the round that commits, in one turn. The commit credits both. RED
/// before: only the active model B (and the turn-start snapshot) appeared.
#[test]
fn commit_credits_every_served_model_that_did_work_this_turn() {
    let tool = tool(Path::new("unused"));
    tool.note_served_model("routed/a");
    tool.note_contribution("routed/a");
    tool.note_served_model("routed/b");
    let message = tool.finalize_commit_message("subject");
    assert!(message.contains("routed/a"), "{message}");
    assert!(message.contains("routed/b"), "{message}");
}

/// #2936 review round 2: a native commit snapshot freezes the served model at
/// preparation, like the rest of the policy. RED before: a later round's
/// model leaked into the commit prepared under the earlier one.
#[test]
fn a_native_commit_snapshot_freezes_the_served_model() {
    let tool = tool(Path::new("unused"));
    tool.note_served_model("routed/a");
    let snapshot = tool
        .native_commit_policy()
        .unwrap()
        .snapshot_for_commit()
        .unwrap();
    tool.note_served_model("routed/b");
    let message = snapshot.finalize_message("subject").unwrap();
    assert!(message.contains("routed/a"), "{message}");
    assert!(!message.contains("routed/b"), "{message}");
}

/// A landed commit consumes the served contributors it credited, so the next
/// commit does not credit them again.
#[test]
fn a_landed_commit_consumes_served_contributors() {
    let tool = tool(Path::new("unused"));
    tool.note_served_model("routed/b");
    tool.note_contribution("routed/a");
    tool.native_commit_policy().unwrap().committed();
    let message = tool.finalize_commit_message("subject");
    assert!(!message.contains("routed/a"), "{message}");
    assert!(message.contains("routed/b"), "{message}");
}

/// #2936 review round 3: work a model does after a native commit was prepared
/// is credited to the next commit, even when the same model's earlier work
/// was in the prepared one. RED before: consumption matched by model name and
/// erased the later work too.
#[test]
fn later_work_by_the_same_model_survives_an_earlier_commit() {
    let tool = tool(Path::new("unused"));
    tool.note_served_model("routed/b");
    tool.note_contribution("routed/a");
    let snapshot = tool
        .native_commit_policy()
        .unwrap()
        .snapshot_for_commit()
        .unwrap();
    tool.note_contribution("routed/a");
    snapshot.committed();
    let next = tool.finalize_commit_message("subject");
    assert!(next.contains("routed/a"), "{next}");
}

/// #2936 review round 4: on the embedded route, a contribution recorded
/// between rendering a commit message and consuming after the commit landed
/// is kept for the next commit. RED before: consumption used the live cutoff.
#[test]
fn embedded_consumption_uses_the_rendered_cutoff() {
    let tool = tool(Path::new("unused"));
    tool.note_served_model("routed/b");
    tool.note_contribution("routed/a");
    let _ = tool.finalize_commit_message("subject");
    tool.note_contribution("routed/c");
    tool.consume_contributors();
    let next = tool.finalize_commit_message("subject");
    assert!(next.contains("routed/c"), "{next}");
    assert!(!next.contains("routed/a"), "{next}");
}
