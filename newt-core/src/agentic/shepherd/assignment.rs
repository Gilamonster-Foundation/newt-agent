//! One immutable file assignment for a shepherd brief (#2955).
//! Read scope and the right to launch a worktree come from the caller.

use super::{Caveats, Change, MemberWrites, Setup, ShepherdRunner, Step};
use serde_json::Value;
use std::path::Path;

pub(super) fn from_args(args: &Value) -> Result<Option<MemberWrites>, String> {
    let Some(value) = args.get("scope") else {
        return Ok(None);
    };
    let files = value.as_array().ok_or("file assignment must be a list")?;
    let files = files
        .iter()
        .map(|file| {
            let name = file.as_str().ok_or("each assigned file must be a path")?;
            Ok::<_, String>(name.trim_start_matches("./").to_owned())
        })
        .collect::<Result<Vec<_>, _>>()?;
    MemberWrites::new(files).map(Some).map_err(String::from)
}

impl Step<'_> {
    // Read the complete name list from Git. A rename touches both files.
    pub(super) fn contains_change(&self, change: &Change) -> bool {
        self.scope.as_ref().is_none_or(|files| {
            (change.diff.is_empty() || !change.paths.is_empty())
                && change
                    .paths
                    .iter()
                    .all(|path| files.paths().any(|file| file == path))
        })
    }
}

impl ShepherdRunner {
    /// Both the scripted and native runner enter through this boundary.
    /// A rejected assignment never falls back to a full worktree grant.
    pub(super) fn open_step(
        &self,
        step: &Step<'_>,
        session: &Caveats,
        investigation: bool,
    ) -> Result<(String, Setup), String> {
        let workspace = self.host.open(step.base)?;
        let mut setup = self.setup(step, session, &workspace, investigation);
        if let Some(files) = step.scope.as_ref().filter(|_| !investigation) {
            let assignment = files
                .restrict(Path::new(&workspace), &mut setup.coder_caveats)
                .map_err(String::from)
                .and_then(|()| self.host.check_files(&workspace, files));
            if let Err(error) = assignment {
                self.host.close(&workspace, false);
                self.stop_step(step.id, &error);
                return Err(error);
            }
        }
        Ok((workspace, setup))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_rename_or_a_missing_path_list_never_counts_as_a_single_file_change() {
        let step = Step {
            id: "1",
            task: "repair",
            base: "HEAD",
            verify: None,
            member_check: None,
            team_calls: crate::CountBound::Unlimited,
            step_calls: crate::CountBound::Unlimited,
            scope: from_args(&json!({"scope":["src/parser.rs"]})).unwrap(),
        };
        let mut change = Change {
            diff: "changed".into(),
            ..Change::default()
        };
        assert!(!step.contains_change(&change));
        change.paths.push("src/parser.rs".into());
        assert!(step.contains_change(&change));
        change.paths.push("tests/parser.rs".into());
        assert!(!step.contains_change(&change));
        change.paths.reverse();
        assert!(!step.contains_change(&change));
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 19:56 EST | Date: 2026-12-25
