//! Apply a plan step's file limits to its own worktree, after the role meet.

use super::{Caveats, CaveatsExt, Change, Scope, Setup};
use crate::agentic::selected_target::valid_path;
use std::path::Path;

/// The CLI's member fence consumes absolute roots. A relative plan entry
/// refers to the newly opened worktree, never the original checkout.
pub(super) fn bind_workspace(mut grant: Caveats, workspace: &str) -> Caveats {
    for scope in [&mut grant.fs_read, &mut grant.fs_write] {
        if let Scope::Only(entries) = scope {
            *scope = Scope::only(entries.iter().filter_map(|entry| {
                if Path::new(entry).is_absolute() {
                    return Some(entry.clone());
                }
                let relative = entry.trim_start_matches("./").trim_end_matches('/');
                if !valid_path(relative) {
                    return None;
                }
                Path::new(workspace)
                    .join(relative)
                    .to_str()
                    .map(str::to_owned)
            }));
        }
    }
    grant
}

impl Setup {
    /// Moves and formatters can touch several files. They require the
    /// whole worktree even when the host may set up a narrower step.
    pub(super) fn may_edit_tree(&self, workspace: &str) -> bool {
        self.coder_caveats.permits_fs_write(workspace)
    }

    /// Check the host's change list before checks, review or landing. A
    /// diff with no filename evidence cannot certify a restricted edit.
    pub(super) fn permits_change(&self, workspace: &str, change: &Change) -> bool {
        self.may_edit_tree(workspace)
            || ((change.diff.is_empty() || !change.paths.is_empty())
                && change.paths.iter().all(|path| {
                    valid_path(path)
                        && Path::new(workspace)
                            .join(path)
                            .to_str()
                            .is_some_and(|name| self.coder_caveats.permits_fs_write(name))
                }))
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 15:26 EST | Date: 2026-12-25
