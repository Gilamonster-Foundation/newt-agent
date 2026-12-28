//! A member can receive an explicit, finite write scope. The same set supplies
//! the request schema and the dispatch check. This only removes capabilities.
//! The normal filesystem and role checks still apply to each call.

use super::{ExposureSettings, HiddenTools};
use crate::agentic::selected_target::valid_path;
use newt_policy::caveats::{permits_path, Caveats, Scope};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::Path;

/// Paths from an approved brief, in the spelling shown to the operator.
/// A directory grant never implicitly supplies this set.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(try_from = "Vec<String>")]
pub struct MemberWrites(BTreeSet<String>);

impl TryFrom<Vec<String>> for MemberWrites {
    type Error = &'static str;

    fn try_from(files: Vec<String>) -> Result<Self, Self::Error> {
        Self::new(files)
    }
}

impl MemberWrites {
    /// Only portable repository-relative file names can be shown or accepted.
    pub fn new(files: impl IntoIterator<Item = String>) -> Result<Self, &'static str> {
        let paths: BTreeSet<_> = files.into_iter().collect();
        if paths.is_empty()
            || paths.iter().any(|path| {
                !valid_path(path)
                    || path.len() > 1024
                    || path.split('/').any(|part| {
                        part.eq_ignore_ascii_case(".git")
                            || part.eq_ignore_ascii_case(".newt")
                            || part.ends_with(['.', ' '])
                    })
            })
        {
            return Err("member writes require explicit project-relative file names");
        }
        Ok(Self(paths))
    }

    pub fn paths(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(String::as_str)
    }

    /// Meet the requested files with the existing physical worktree fence.
    /// Never give an edit-only member a shell or a second route to a write.
    pub fn restrict(&self, workspace: &Path, caveats: &mut Caveats) -> Result<(), &'static str> {
        let mut exact = BTreeSet::new();
        for file in &self.0 {
            let full = workspace.join(file);
            let Some(path) = full.to_str() else {
                return Err("member workspace is not valid UTF-8");
            };
            if !permits_path(&caveats.fs_write, path) {
                return Err("the approved file is outside this member's write scope");
            }
            exact.insert(path.to_owned());
        }
        caveats.fs_write = Scope::Only(exact);
        caveats.exec = Scope::none();
        caveats.net = Scope::none();
        Ok(())
    }

    fn apply(&self, def: &mut Value) {
        if def["function"]["name"] != "write_file" {
            return;
        }
        let function = &mut def["function"];
        function["description"] = json!("Replace an approved file with its complete contents.");
        function["parameters"] = json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Copy one listed workspace-relative path exactly. Add no directory prefix.",
                    "enum": self.0
                },
                "content": {"type": "string"}
            },
            "required": ["path", "content"],
            "additionalProperties": false
        });
    }

    fn permits(&self, args: &Value) -> bool {
        args.as_object().is_some_and(|object| object.len() == 2)
            && args["content"].is_string()
            && args["path"]
                .as_str()
                .is_some_and(|path| self.0.contains(path))
    }
}

impl ExposureSettings {
    /// A fresh brief starts from the member's role. Reapplying a restriction
    /// to the same brief can only remove paths.
    #[must_use]
    pub fn with_member_writes(mut self, mut writes: MemberWrites) -> Self {
        if let Some(previous) = self.member_writes.take() {
            writes.0.retain(|path| previous.0.contains(path));
        }
        self.user_tools = None;
        self.read_only |= writes.0.is_empty();
        self.restrict_to(
            &[
                "read_file",
                "list_dir",
                "find",
                "grep",
                "tool_search",
                "write_file",
            ]
            .map(String::from),
        );
        self.member_writes = Some(writes);
        self
    }

    pub(super) fn scope_catalog(&self, defs: &mut Value) {
        if self.project.is_none() && self.member_grant.is_none() && self.member_writes.is_none() {
            return;
        }
        for def in defs.as_array_mut().into_iter().flatten() {
            if let Some(scope) = &self.project {
                scope.shape(def);
            }
            if let Some(policy) = &self.member_grant {
                policy.shape(def);
            }
            if let Some(files) = &self.member_writes {
                files.apply(def);
            }
        }
    }
}

impl HiddenTools {
    /// A direct or stale call must pass the same restriction as a promoted one.
    pub(crate) fn permits_write_arguments(&self, name: &str, args: &Value) -> bool {
        name != "write_file"
            || self
                .state()
                .policy
                .member_writes
                .as_ref()
                .is_none_or(|files| files.permits(args))
    }

    /// Discovery starts from the full catalog, so use the same template there.
    pub(crate) fn scope_search(&self, catalog: &mut Value) {
        self.state().policy.scope_catalog(catalog);
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 13:21 EST | Date: 2026-12-27
