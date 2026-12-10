//! The DevOps `runbook` tool (#3547): list, read and write runbook files.
//!
//! It owns no file access. A call is rewritten onto the governed `list_dir`,
//! `read_file` and `write_file` built-ins, so the usual filesystem caveats and
//! permission prompts govern access. This module picks the destination.

use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// The default location, relative to the workspace root.
const DIR: &str = ".newt/runbooks";

pub(crate) fn definition() -> Value {
    json!({"type":"function","function":{
        "name":"runbook",
        "description":"List, read, or save a runbook: a Markdown file of steps for an incident.",
        "parameters":{"type":"object","properties":{
            "action":{"type":"string","enum":["list","read","write"]},
            "name":{"type":"string","description":"Runbook name: lowercase letters, digits, - and _."},
            "content":{"type":"string","description":"Full Markdown text, for write."}
        },"required":["action"],"additionalProperties":false}
    }})
}

/// A runbook name is one path segment; no separator or dot can appear.
fn valid_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

/// The built-in call a `runbook` call becomes, or the reason it is refused.
pub(crate) fn route(
    args: &Value,
    workspace: &Path,
    configured_dir: Option<&str>,
    allow_git_worktree: bool,
) -> Result<(&'static str, Value), String> {
    let dir = match configured_dir {
        Some(configured) => {
            if configured.trim().is_empty() {
                return Err("error: runbook: [runbook].dir must name a directory".into());
            }
            let path = super::tools::resolve_tool_path(workspace, configured)?;
            let resolved = newt_policy::paths::resolve_uncreated_path(&path).map_err(|error| {
                format!("error: runbook: could not resolve [runbook].dir: {error}")
            })?;
            if !allow_git_worktree && !crate::workspace_key::outside_git(&resolved) {
                return Err(
                    "error: runbook: [runbook].dir is inside a Git worktree or its Git status could not be verified. \
                     Choose a directory outside Git or set [runbook] allow_git_worktree = true in your user config."
                        .into(),
                );
            }
            resolved
        }
        None => PathBuf::from(DIR),
    };
    let action = args["action"].as_str().unwrap_or("");
    if action == "list" {
        return Ok(("list_dir", json!({"path": dir})));
    }
    let name = args["name"].as_str().unwrap_or("");
    if !valid_name(name) {
        return Err(format!(
            "error: runbook: `name` must be lowercase letters, digits, - and _ (got `{name}`)"
        ));
    }
    let path = dir.join(format!("{name}.md"));
    match action {
        "read" => Ok(("read_file", json!({"path": path}))),
        "write" => match args["content"].as_str() {
            Some(content) => Ok(("write_file", json!({"path": path, "content": content}))),
            None => Err("error: runbook: write needs `content`".into()),
        },
        _ => Err("error: runbook: `action` is list, read or write".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn route_default(args: &Value) -> Result<(&'static str, Value), String> {
        route(args, Path::new("."), None, false)
    }

    #[test]
    fn routes_onto_the_governed_file_tools_under_the_runbook_dir() {
        let (tool, a) = route_default(&json!({"action":"read","name":"disk-full"})).unwrap();
        assert_eq!(tool, "read_file");
        assert_eq!(
            Path::new(a["path"].as_str().unwrap()),
            Path::new(".newt/runbooks/disk-full.md")
        );
        let (tool, a) =
            route_default(&json!({"action":"write","name":"disk-full","content":"# steps"}))
                .unwrap();
        assert_eq!(tool, "write_file");
        assert_eq!(a["content"], "# steps");
        let (tool, a) = route_default(&json!({"action":"list"})).unwrap();
        assert_eq!(tool, "list_dir");
        assert_eq!(a["path"], ".newt/runbooks");
    }

    #[cfg(unix)]
    #[test]
    fn configured_directory_checks_a_linked_worktree_through_a_symlink() {
        let root = tempfile::tempdir().unwrap();
        let checkout = root.path().join("linked");
        std::fs::create_dir(&checkout).unwrap();
        std::fs::write(checkout.join(".git"), "gitdir: ../admin\n").unwrap();
        std::os::unix::fs::symlink(&checkout, root.path().join("alias")).unwrap();

        let args = json!({"action":"list"});
        let error = route(&args, root.path(), Some("alias/new"), false).unwrap_err();
        assert!(error.contains("inside a Git worktree"), "{error}");
        let (_, allowed) = route(&args, root.path(), Some("alias/new"), true).unwrap();
        assert_eq!(
            Path::new(allowed["path"].as_str().unwrap()),
            checkout.canonicalize().unwrap().join("new")
        );
        assert!(!checkout.join("new").exists());
    }

    #[test]
    fn no_name_can_leave_the_runbook_dir() {
        for bad in [
            "../x",
            "a/b",
            "/etc/passwd",
            "a.md",
            "",
            ".hidden",
            "A",
            "x\0y",
        ] {
            assert!(
                route_default(&json!({"action":"write","name":bad,"content":"x"})).is_err(),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn write_without_content_and_unknown_actions_are_refused() {
        assert!(route_default(&json!({"action":"write","name":"a"})).is_err());
        assert!(route_default(&json!({"action":"delete","name":"a"})).is_err());
    }
}
