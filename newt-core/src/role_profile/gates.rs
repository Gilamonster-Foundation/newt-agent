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
    /// Run the repository's formatters before reading the change.
    Format,
    /// Check that items moved to a new file no longer stand in the old one.
    MovedNotCopied,
    /// Check the moved code for lines removed without a destination.
    NoLostLines,
    /// Run the repository default when the step names no acceptance command.
    /// A step's explicit command always runs.
    Acceptance,
    /// Require a verdict line after review, asking once more if it is absent.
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

/// Path marks of a test file, as data (#3486): a path containing any of
/// these is a test file. Inline test modules in a source file are not
/// recognized by path; a red step puts its test in a test file.
pub const TEST_PATH_MARKS: &[&str] = &[
    "tests/",
    "_tests/",
    "_test.rs",
    "_tests.rs",
    "/tests.rs",
    "test_",
    "_test.go",
    ".test.",
    ".spec.",
    "spec/",
    "__tests__/",
];

/// Whether `path` is a test file by [`TEST_PATH_MARKS`].
#[must_use]
pub fn is_test_path(path: &str) -> bool {
    let path = format!("/{path}");
    TEST_PATH_MARKS.iter().any(|mark| path.contains(mark))
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RoleGates {
    pub pre: BTreeSet<PreGate>,
    pub post: BTreeSet<PostGate>,
}

impl RoleGates {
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
