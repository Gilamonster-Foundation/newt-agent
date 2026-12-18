const WORKSPACE_STATE_DIRTY_FILE_LIMIT: usize = 12;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorkspaceStateSnapshot {
    pub(crate) timestamp: String,
    pub(crate) branch: Option<String>,
    pub(crate) dirty_files: Vec<String>,
    pub(crate) git_status_available: bool,
}

pub(crate) fn workspace_state_block(
    workspace: &str,
    read_scope: &newt_core::Scope<String>,
) -> String {
    let mut block = format_workspace_state_block(&collect_workspace_state(workspace, read_scope));
    // Recent history belongs to the current authorized observation, not the
    // frozen prompt that can outlive a posture/authority change.
    if let Some(log) = git_stdout(workspace, &["log", "--oneline", "-10"], read_scope)
        .filter(|log| !log.is_empty())
    {
        block.push_str(&format!("\n\nRecent commits:\n{log}"));
    }
    block
}

fn collect_workspace_state(
    workspace: &str,
    read_scope: &newt_core::Scope<String>,
) -> WorkspaceStateSnapshot {
    let timestamp = chrono::Local::now().to_rfc3339();
    let branch = git_stdout(workspace, &["branch", "--show-current"], read_scope)
        .filter(|b| !b.trim().is_empty())
        .or_else(|| {
            git_stdout(workspace, &["rev-parse", "--short", "HEAD"], read_scope)
                .filter(|h| !h.trim().is_empty())
                .map(|h| format!("detached HEAD ({h})"))
        });
    let status = git_stdout(workspace, &["status", "--porcelain=v1"], read_scope);
    let dirty_files = status
        .as_deref()
        .map(parse_git_porcelain_dirty_files)
        .unwrap_or_default();
    WorkspaceStateSnapshot {
        timestamp,
        branch,
        dirty_files,
        git_status_available: status.is_some(),
    }
}

fn git_stdout(
    workspace: &str,
    args: &[&str],
    read_scope: &newt_core::Scope<String>,
) -> Option<String> {
    // Confused-deputy-safe (step-7.4): `workspace` may be a hostile repo whose
    // `.git/config` could turn this read into out-of-fence code.
    let output =
        newt_core::git_hardening::metadata_git(std::path::Path::new(workspace), args, read_scope)
            .ok()?
            .output()
            .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

pub(crate) fn parse_git_porcelain_dirty_files(status: &str) -> Vec<String> {
    let mut files = Vec::new();
    for raw in status.lines() {
        if raw.starts_with("##") || raw.len() < 4 {
            continue;
        }
        let path = raw.get(3..).unwrap_or_default().trim();
        let path = path
            .rsplit_once(" -> ")
            .map(|(_, new_path)| new_path)
            .unwrap_or(path);
        if !path.is_empty() && !files.iter().any(|seen| seen == path) {
            files.push(path.to_string());
        }
    }
    files
}

pub(crate) fn format_workspace_state_block(state: &WorkspaceStateSnapshot) -> String {
    let mut lines = vec![
        "<workspace_state>".to_string(),
        format!("timestamp: {}", state.timestamp),
    ];
    if let Some(branch) = &state.branch {
        lines.push(format!("branch: {branch}"));
    } else if state.git_status_available {
        lines.push("branch: detached or unknown".to_string());
    } else {
        lines.push(
            "automatic git metadata: unavailable; consult the current tool catalog for available operations"
                .to_string(),
        );
    }

    if state.git_status_available {
        if state.dirty_files.is_empty() {
            lines.push("dirty files: none".to_string());
            lines.push("local changes: clean".to_string());
        } else {
            lines.push(format!("dirty files ({}):", state.dirty_files.len()));
            for path in state
                .dirty_files
                .iter()
                .take(WORKSPACE_STATE_DIRTY_FILE_LIMIT)
            {
                lines.push(format!("- {path}"));
            }
            let overflow = state
                .dirty_files
                .len()
                .saturating_sub(WORKSPACE_STATE_DIRTY_FILE_LIMIT);
            if overflow > 0 {
                lines.push(format!("- ... {overflow} more"));
            }
            lines.push(
                "unlanded local changes exist; do not treat them as upstream-complete work"
                    .to_string(),
            );
            lines.push(
                "next completion step: verify, commit, push/open PR, or state blocker".to_string(),
            );
        }
    } else {
        lines.push("dirty files: unknown".to_string());
    }

    lines.push("</workspace_state>".to_string());
    lines.join("\n")
}

/// What changed outside the model's own turns, so it checks again instead of
/// repeating an earlier result or denial. `None` when nothing did. The
/// operator's command text is not shown: it may hold a secret.
pub(crate) fn environment_change_note(operator_commands: usize, resumed: bool) -> Option<String> {
    let mut lines = Vec::new();
    if resumed {
        lines.push(
            "This conversation was resumed in a new session. Its permissions may differ from \
             earlier turns: run a command again instead of relying on an earlier denial."
                .to_string(),
        );
    }
    if operator_commands > 0 {
        lines.push(format!(
            "Since your last turn the operator ran {operator_commands} shell command(s) in this \
             workspace. Files, Git state and remote refs may have changed: check again instead \
             of relying on an earlier result or denial."
        ));
    }
    (!lines.is_empty()).then(|| lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unavailable_optional_metadata_defers_tool_availability_to_the_catalog() {
        let block = format_workspace_state_block(&WorkspaceStateSnapshot {
            timestamp: "2026-07-16T00:00:00Z".into(),
            branch: None,
            dirty_files: Vec::new(),
            git_status_available: false,
        });

        assert!(
            block.contains("automatic git metadata: unavailable"),
            "{block}"
        );
        assert!(!block.contains("git: unavailable"), "{block}");
        assert!(block.contains("tool catalog"), "{block}");
        assert!(block.contains("dirty files: unknown"), "{block}");
        assert!(!block.contains("local changes: clean"), "{block}");
    }

    #[test]
    fn dirty_file_overflow_is_reported_without_listing_every_file() {
        let dirty_files = (1..=14).map(|n| format!("file-{n}.rs")).collect::<Vec<_>>();
        let block = format_workspace_state_block(&WorkspaceStateSnapshot {
            timestamp: "2026-07-16T00:00:00Z".into(),
            branch: Some("main".into()),
            dirty_files,
            git_status_available: true,
        });

        assert!(block.contains("dirty files (14):"), "{block}");
        assert!(block.contains("- file-12.rs"), "{block}");
        assert!(block.contains("- ... 2 more"), "{block}");
        assert!(!block.contains("file-13.rs"), "{block}");
    }

    #[test]
    fn a_change_outside_the_turn_is_named_once_and_nothing_else_is() {
        assert_eq!(environment_change_note(0, false), None);
        let ran = environment_change_note(2, false).unwrap();
        assert!(ran.contains("operator ran 2 shell command(s)"), "{ran}");
        assert!(!ran.contains("resumed"), "{ran}");
        let both = environment_change_note(1, true).unwrap();
        assert!(both.contains("resumed in a new session"), "{both}");
        assert!(both.contains("operator ran 1 shell command(s)"), "{both}");
    }
}
