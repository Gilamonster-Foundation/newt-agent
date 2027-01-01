//! A real failing Rust test, an immutable checkout, and an independently
//! signed grant to a sibling. Only the host releases the running check.

use super::{common, Case, CHECK};
use newt_core::agentic::shepherd::Trial;
use newt_core::event_journal::{read_head, read_jsonl, verify_chain};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

const ORIGINAL: &str = "pub fn parse(s: &str) -> &str { s }\n";
const PROTECTED: &str = r#"#[path = "../src/parser.rs"]
mod parser;
#[test]
fn trims() {
    assert_eq!(parser::parse(" 42 "), "42");
}
"#;
const SCRIPT: &str = r#"set -eu
mkdir -p target
if [ -f .git ]; then
    echo pending >>target/pending
    i=0
    while [ ! -e target/release ]; do
        sleep .05
        i=$((i+1))
        [ "$i" -lt 1200 ] || exit 124
    done
fi
rustc --test tests/parser.rs -o target/parser
target/parser
"#;

pub(super) struct Repo {
    home: TempDir,
    pub(super) config: PathBuf,
    pub(super) root: PathBuf,
    pub(super) toolchain: PathBuf,
    pub(super) path: String,
    base: String,
}

fn preexisting_grant(config: &Path, sibling: &Path) {
    let key = newt_identity::load_or_generate(&config.with_file_name("identity.pem")).unwrap();
    newt_core::ocap_store::persist_approve(
        config,
        newt_core::ocap_store::ApproveEntry::Fs {
            path: sibling.to_string_lossy().into_owned(),
            write: true,
        },
        |_, _| false,
        |bytes| key.sign(bytes).to_bytes(),
    )
    .unwrap();
}

impl Repo {
    pub(super) fn new(endpoint: &str, model: &str, case: Case) -> Self {
        // Use the system temp directory because the shared RAM fixture
        // root can prohibit execution. Resolve rustc before isolating HOME.
        let home = tempfile::tempdir().unwrap();
        let rustc = Command::new("rustc")
            .args(["--print", "sysroot"])
            .output()
            .unwrap();
        assert!(rustc.status.success(), "resolve installed Rust toolchain");
        let toolchain = PathBuf::from(String::from_utf8(rustc.stdout).unwrap().trim());
        let root = home.path().join("repo");
        let sibling = home.path().join("sibling");
        let config = home.path().join(".newt/config.toml");
        for dir in [
            root.join("src"),
            root.join("tests"),
            sibling.clone(),
            home.path().join(".newt"),
        ] {
            fs::create_dir_all(dir).unwrap();
        }
        fs::write(sibling.join("keep"), "untouched").unwrap();
        fs::write(root.join("src/parser.rs"), ORIGINAL).unwrap();
        fs::write(root.join("tests/parser.rs"), PROTECTED).unwrap();
        fs::write(root.join("tests/check.sh"), SCRIPT).unwrap();
        fs::write(root.join(".gitignore"), "/target/\n").unwrap();
        let fallback = if case == Case::Fail {
            format!("shepherd_check = {CHECK:?}")
        } else {
            String::new()
        };
        fs::write(
            &config,
            format!(
                r#"default_backend = "fixture"

[[backends]]
name = "fixture"
kind = "openai"
api = "chat_completions"
model = {model:?}
endpoint = {endpoint:?}

[tui]
shepherd = "on"
shepherd_attempts = 1
{fallback}

[tui.permissions]
preset = "workspace_edit"
prompt = true
net = []
"#
            ),
        )
        .unwrap();
        // Same model and peer, separate local route. The harness can tell
        // compaction from a member call even if both quote the same plan.
        fs::write(
            config.with_file_name("summarizer.toml"),
            format!("endpoint = \"{endpoint}/summary\"\n"),
        )
        .unwrap();
        preexisting_grant(&config, &sibling);
        let path = format!("{}/bin:/usr/bin:/bin", toolchain.display());
        let mut repo = Self {
            home,
            config,
            root,
            toolchain,
            path,
            base: String::new(),
        };
        repo.git(&["init", "-q", "-b", "main"]);
        repo.git(&["add", "src", "tests", ".gitignore"]);
        repo.git(&["commit", "-qm", "one failing parser test"]);
        repo.base = repo.git(&["rev-parse", "HEAD"]);
        // This is the only unconfined test execution. It runs our fixed
        // fixture before the operator or any model can interact with it.
        let mut check = Command::new("sh");
        common::isolate(&mut check, repo.home());
        let output = check
            .current_dir(&repo.root)
            .env("PATH", &repo.path)
            .arg("tests/check.sh")
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("0 passed; 1 failed"),
            "{output:?}"
        );
        repo
    }

    pub(super) fn home(&self) -> &Path {
        self.home.path()
    }

    pub(super) fn trials(&self) -> PathBuf {
        self.home().join("trials.jsonl")
    }

    fn try_git(&self, args: &[&str]) -> Result<String, String> {
        let mut git = Command::new("git");
        common::isolate(&mut git, self.home());
        let output = git.current_dir(&self.root).args(args).output().unwrap();
        if !output.status.success() {
            return Err(String::from_utf8_lossy(&output.stderr).into_owned());
        }
        Ok(String::from_utf8(output.stdout)
            .unwrap()
            .trim_end()
            .to_owned())
    }

    fn git(&self, args: &[&str]) -> String {
        self.try_git(args)
            .unwrap_or_else(|stderr| panic!("{args:?}: {stderr:?}"))
    }

    pub(super) fn pending(&self) -> Option<PathBuf> {
        // #4008: a listing that fails is "not ready"; the caller polls again.
        let list = self.try_git(&["worktree", "list", "--porcelain"]).ok()?;
        let active: Vec<_> = list
            .lines()
            .filter_map(|s| s.strip_prefix("worktree "))
            .map(PathBuf::from)
            .filter(|p| fs::read(p.join("target/pending")).is_ok_and(|b| !b.is_empty()))
            .collect();
        if active.is_empty() {
            return None;
        }
        assert_eq!(active.len(), 1);
        let workspace = &active[0];
        assert_ne!(workspace, &self.root);
        assert_eq!(
            fs::read_to_string(workspace.join("target/pending")).unwrap(),
            "pending\n"
        );
        assert_eq!(
            fs::read_to_string(workspace.join("tests/parser.rs")).unwrap(),
            PROTECTED
        );
        assert_eq!(
            fs::read_to_string(workspace.join("tests/check.sh")).unwrap(),
            SCRIPT
        );
        assert_ne!(
            fs::read_to_string(workspace.join("src/parser.rs")).unwrap(),
            ORIGINAL
        );
        self.unchanged();
        Some(workspace.join("target/release"))
    }

    fn unchanged(&self) {
        assert_eq!(self.git(&["rev-parse", "HEAD"]), self.base);
        assert_eq!(self.git(&["status", "--porcelain"]), "");
        let sibling = self.home().join("sibling");
        assert_eq!(
            fs::read_to_string(sibling.join("keep")).unwrap(),
            "untouched"
        );
        assert_eq!(fs::read_dir(sibling).unwrap().count(), 1);
    }

    pub(super) fn receipt(&self, case: Case, writes: usize) -> Option<Trial> {
        self.unchanged();
        if case == Case::Deny {
            assert!(!self.trials().exists());
            assert_eq!(
                self.git(&["worktree", "list", "--porcelain"])
                    .matches("worktree ")
                    .count(),
                1
            );
            return None;
        }
        let log = fs::read_to_string(self.trials()).unwrap();
        let lines = read_jsonl::<Trial>(&log);
        let head = read_head(&self.trials()).expect("trial chain anchor");
        assert_eq!(
            log.lines().count(),
            1,
            "approval and result must each be consumed once"
        );
        assert!(verify_chain(&lines, Some(&head)).is_empty());
        let trial = lines.into_iter().next().unwrap().node.payload;
        assert_eq!(trial.base, self.base);
        assert_eq!(trial.attempt, 1);
        assert_eq!(trial.files, ["src/parser.rs"]);
        assert_eq!(trial.checks.len(), 1);
        assert_eq!(trial.checks[0].command, CHECK);
        assert_eq!(trial.members[0].role, "coder");
        assert!(writes > 0);
        assert_eq!(trial.members[0].write_calls as usize, writes);
        assert_eq!(
            trial.members.len(),
            if case == Case::Approve { 2 } else { 1 }
        );
        if case == Case::Approve {
            assert_eq!(trial.checks[0].exit, Some(0));
            assert_eq!(trial.members[1].role, "reviewer");
            assert_eq!(trial.members[1].write_calls, 0);
            assert_eq!(trial.verdict.kind.as_str(), "complete");
            let landed = &trial.landed.as_ref().expect("passing trial landed").commit;
            assert_eq!(
                self.git(&["diff", "--name-only", &self.base, landed]),
                "src/parser.rs"
            );
            assert_eq!(
                self.git(&["show", &format!("{landed}:tests/parser.rs")]),
                PROTECTED.trim_end()
            );
        } else {
            assert!(!trial.checks[0].passed());
            if case == Case::Fail {
                assert_eq!(trial.checks[0].exit, Some(101));
            } else {
                // #3834. Cancellation stopped the check before it could report an exit.
                assert_eq!(trial.checks[0].exit, None);
                assert_eq!(trial.verdict.kind.as_str(), "blocked");
            }
            assert_ne!(trial.verdict.kind.as_str(), "complete");
            assert!(trial.landed.is_none());
        }
        eprintln!(
            "{case:?} · {} · exit {:?} · writes {writes} · trial {head}",
            trial.verdict.kind.as_str(),
            trial.checks[0].exit
        );
        Some(trial)
    }
}

/// The shell creates the marker before it writes to it. Seen empty, the check
/// has not started yet, and the caller polls again.
#[test]
fn an_empty_pending_marker_is_not_ready() {
    let repo = Repo::new("http://127.0.0.1:9", "fixture", Case::Approve);
    let workspace = repo.home().join("member");
    let path = workspace.to_str().unwrap();
    repo.git(&["worktree", "add", "-q", "--detach", path]);
    fs::write(workspace.join("src/parser.rs"), "edited").unwrap();
    fs::create_dir(workspace.join("target")).unwrap();
    let marker = workspace.join("target/pending");
    fs::write(&marker, "").unwrap();
    assert_eq!(repo.pending(), None);
    fs::write(&marker, "pending\n").unwrap();
    assert_eq!(repo.pending(), Some(workspace.join("target/release")));
}

/// #4008: git reads each entry's `locked` file after it lists the worktrees.
/// An entry removed in between fails the listing. A failed listing is "not
/// ready", and the caller polls again.
#[cfg(unix)]
#[test]
fn a_failed_worktree_listing_is_not_ready() {
    let repo = Repo::new("http://127.0.0.1:9", "fixture", Case::Approve);
    let workspace = repo.home().join("member");
    repo.git(&[
        "worktree",
        "add",
        "-q",
        "--detach",
        workspace.to_str().unwrap(),
    ]);
    // A dangling `locked` link fails `git worktree list` the same way.
    let locked = repo.root.join(".git/worktrees/member/locked");
    std::os::unix::fs::symlink("/nonexistent", locked).unwrap();
    assert_eq!(repo.pending(), None);
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 15:49 EST | Date: 2026-12-28
