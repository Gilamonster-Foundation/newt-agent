//! The checks a shepherd role can name, in the order the round applies them.
use content_addressable::{canonical, ContentAddressable, ContentError};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PreGate {
    /// Use a worktree created for this step at its base. Required for coders.
    FreshWorktree,
    /// Meet the role's authority with the session grants. Required for every seat.
    SessionGrants,
    /// Remove write authority. Required for reviewers.
    ReadOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PostGate {
    /// Require a changed tree for a commit. Required even if omitted.
    NonemptyChange,
    /// A read-only investigation returns findings for a reviewer to assess.
    Findings,
    /// Run the repository's formatters before reading the change.
    Format,
    /// Check that items moved to a new file no longer stand in the old one.
    MovedNotCopied,
    /// Check the moved code for lines removed without a destination.
    NoLostLines,
    /// Run the repository default when the step names no acceptance command.
    /// A step's explicit command always runs.
    Acceptance,
    /// Require a `submit_verdict` call after review, asking once more if it is
    /// absent. Required even if omitted, like `NonemptyChange`.
    Verdict,
    /// A red step (#3486): the step's check must FAIL on the change, because
    /// the change is a test of behaviour that does not exist yet.
    CheckFails,
    /// The change touches only test files (#3486).
    TestFilesOnly,
    /// The change leaves the files a red step of this run wrote untouched
    /// (#3486): green makes the test pass, never the test easier.
    TestsUnchanged,
}

/// What makes a path a test file, as data (#3486). Matched by whole path
/// component, never by substring: `src/contests/` and `latest_value.rs` are
/// not tests. Inline test modules in a source file are not recognized; a red
/// step puts its test in a test file.
pub const TEST_DIRS: &[&str] = &["tests", "test", "spec", "specs", "__tests__"];
/// A directory whose name ends so holds tests (`shepherd_tests/`).
pub const TEST_DIR_SUFFIXES: &[&str] = &["_tests"];
pub const TEST_FILE_PREFIXES: &[&str] = &["test_"];
pub const TEST_FILE_SUFFIXES: &[&str] =
    &["_test.rs", "_tests.rs", "_test.go", "_test.py", "_spec.rb"];
pub const TEST_FILE_NAMES: &[&str] = &["tests.rs", "conftest.py"];
pub const TEST_FILE_PARTS: &[&str] = &[".test.", ".spec."];

/// Whether `path` is a test file by the tables above.
#[must_use]
pub fn is_test_path(path: &str) -> bool {
    let mut parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    let Some(name) = parts.pop() else {
        return false;
    };
    parts
        .iter()
        .any(|dir| TEST_DIRS.contains(dir) || TEST_DIR_SUFFIXES.iter().any(|s| dir.ends_with(s)))
        || TEST_FILE_NAMES.contains(&name)
        || TEST_FILE_PREFIXES.iter().any(|p| name.starts_with(p))
        || TEST_FILE_SUFFIXES.iter().any(|s| name.ends_with(s))
        || TEST_FILE_PARTS.iter().any(|m| name.contains(m))
}

/// Lockfiles a build or test run writes by itself, as data (#3486). A red
/// step's check may create or update one; that is not a change to the code
/// under test. Live, `cargo test` wrote `Cargo.lock` in a crate that had
/// none committed, and the red step was sent back for it twice.
pub const LOCKFILES: &[&str] = &[
    "Cargo.lock",
    "package-lock.json",
    "yarn.lock",
    "pnpm-lock.yaml",
    "poetry.lock",
    "uv.lock",
    "go.sum",
    "Gemfile.lock",
];

/// Whether `path` is a lockfile by [`LOCKFILES`].
#[must_use]
pub fn is_lockfile(path: &str) -> bool {
    path.rsplit('/')
        .next()
        .is_some_and(|name| LOCKFILES.contains(&name))
}

/// Whether a red step may change `path`: a test file, or a lockfile.
#[must_use]
pub fn red_may_change(path: &str) -> bool {
    is_test_path(path) || is_lockfile(path)
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RoleGates {
    pub pre: BTreeSet<PreGate>,
    pub post: BTreeSet<PostGate>,
}

/// The gates that change what a passing step is (#3486). Only a role that
/// names one runs it; a role that inherits its seat's gates never does.
pub const STEP_KIND_GATES: &[PostGate] = &[
    PostGate::Findings,
    PostGate::CheckFails,
    PostGate::TestFilesOnly,
    PostGate::TestsUnchanged,
];

impl RoleGates {
    /// These gates with no step-kind gate, for a role that inherits them.
    #[must_use]
    pub fn without_step_kinds(mut self) -> Self {
        self.post.retain(|gate| !STEP_KIND_GATES.contains(gate));
        self
    }

    pub(crate) fn include_floor(&mut self, reviewer: bool) {
        self.pre.insert(PreGate::SessionGrants);
        if reviewer {
            self.pre.insert(PreGate::ReadOnly);
        } else {
            self.pre.insert(PreGate::FreshWorktree);
            self.post.insert(PostGate::NonemptyChange);
        }
    }
}

impl ContentAddressable for RoleGates {
    fn canonical_form(&self) -> Result<Vec<u8>, ContentError> {
        canonical::to_canonical_dagcbor(self)
    }
}
