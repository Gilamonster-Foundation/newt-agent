//! Tool read/write classification: whether a tool or call reads, writes, or
//! never touches the workspace.
//!
//! This is the shared classifier the workspace-write trace line and the
//! result-aware verification paths both need — a single definition of "does
//! this change the workspace" rather than one literal set of read-only tool
//! names and one of write tools per call site, which is exactly the drift the
//! reuse discipline (#2374) forbids.

use super::*;

/// Whether a tool name is one that only reads the workspace — navigator
/// tools plus the read-only tool verbs. Shared by [`is_read_only_call`] and
/// the CLI's drift-forbidden second copy.
pub fn is_read_only_tool(name: &str) -> bool {
    crate::navigator::NAV_TOOL_NAMES.contains(&name)
        || matches!(
            name,
            "list_dir"
                | "read_file"
                | "find"
                | "grep"
                | "search"
                | "web_fetch"
                | "use_skill"
                | "save_note"
                | "recall"
                | "prompt_read"
                | "artifact_read"
                | "mcp_status"
        )
}

/// Whether a call only reads the workspace: a read-only tool, a `git` call
/// whose scoped op is a read, or a `run_command` of a read-only shell probe.
pub fn is_read_only_call(name: &str, args: &serde_json::Value) -> bool {
    is_read_only_tool(name)
        || (name == "git"
            && args
                .get("op")
                .and_then(|op| op.as_str())
                .is_some_and(git_tool::is_scoped_read_op))
        || (name == "run_command"
            && args
                .get("command")
                .and_then(|v| v.as_str())
                .is_some_and(is_read_only_shell_probe))
}

/// The tools that actually modify the workspace tree — `write_file` and
/// `edit_file`. Aliases the model sometimes invents (`create_file`,
/// `str_replace`, `apply_patch`) get a coaching reply and change nothing, so
/// they are deliberately NOT in the set.
///
/// Public because the `solve_result` trace line reports on writes too, and a
/// second copy of this literal set in the CLI is exactly the drift the reuse
/// discipline forbids: adding a write tool here would silently stop being
/// counted there.
pub fn is_workspace_write_call(name: &str) -> bool {
    matches!(name, "write_file" | "edit_file")
}

/// #2374: built-in tools that never touch workspace files: harness state,
/// plans, retrieval, operator prompts, mode switches.
fn is_workspace_inert_tool(name: &str) -> bool {
    matches!(
        name,
        "code_search"
            | "where_is"
            | "tool_search"
            | "memory_fetch"
            | "re_read"
            | "resume_context"
            | "experience_recall"
            | "experience_record"
            | "state_get"
            | "state_set"
            | "state_clear"
            | "plan_get"
            | "update_plan"
            | "render_report"
            | "request_permissions"
            | "request_user_input"
            | "propose_config_edit"
            | "select_operating_mode"
            | "enter_plan_mode"
            | "exit_plan_mode"
            | "shepherd_mode"
    ) || tools::is_context_remaining_call(name)
}

/// #2374: simple shell commands that only read. Used only by result-aware
/// verification, so the default path's probe steering is unchanged. It differs
/// from [`is_read_only_shell_probe`]'s list on purpose: `sed` is left out,
/// because `-ri`, `-Ei`, `--in-place` and its `w` command all write.
const VERIFICATION_READ_PROGRAMS: &[&str] = &[
    "grep",
    "rg",
    "head",
    "tail",
    "wc",
    "pwd",
    "cat",
    "ls",
    "find",
    "stat",
    "file",
    "tree",
    "git status",
    "git diff",
    "git log",
    "git show",
];

/// #2374: the tool a call reaches: a rewrite alias's canonical name, the name
/// itself otherwise, and `None` for a corrective alias, which only returns
/// coaching text.
pub(super) fn dispatched_tool_name(name: &str) -> Option<&str> {
    match tools::resolve_tool_alias(name) {
        Some(tools::AliasOutcome::Correct(_)) => None,
        Some(tools::AliasOutcome::Rewrite(canonical)) => Some(canonical),
        None => Some(name),
    }
}

/// #2374: whether a call may have changed the workspace: anything that is
/// neither read-only nor a workspace-inert built-in, judged as the tool it
/// reaches. Unknown and MCP tools fail closed (they may).
pub(super) fn may_change_workspace(name: &str, args: &serde_json::Value) -> bool {
    let Some(name) = dispatched_tool_name(name) else {
        return false;
    };
    if name == "run_command" {
        return args["command"]
            .as_str()
            .is_none_or(|command| !is_verification_read_command(command));
    }
    !is_read_only_call(name, args) && !is_workspace_inert_tool(name)
}

/// A single simple command that only reads: one of
/// [`VERIFICATION_READ_PROGRAMS`], with no shell metacharacters and no action
/// that writes or runs (`find -delete` / `-exec` / `-fprint`, `--output=`,
/// `tree -o`), however quotes or backslashes spell the token.
pub(super) fn is_verification_read_command(command: &str) -> bool {
    let command = command.trim();
    const SHELL_META: &[char] = &['&', '|', ';', '`', '$', '\n', '>', '<', '(', ')'];
    if command.is_empty() || command.contains(SHELL_META) {
        return false;
    }
    let tokens: Vec<String> = command
        .split_whitespace()
        .map(|t| t.replace(['"', '\'', '\\'], ""))
        .collect();
    let acts = tokens.iter().any(|t| {
        t.starts_with("--output")
            || matches!(
                t.as_str(),
                "-delete"
                    | "-exec"
                    | "-execdir"
                    | "-ok"
                    | "-okdir"
                    | "-fprint"
                    | "-fprint0"
                    | "-fprintf"
                    | "-fls"
            )
    }) || (tokens[0] == "tree" && tokens.iter().any(|t| t == "-o"));
    if acts {
        return false;
    }
    VERIFICATION_READ_PROGRAMS
        .iter()
        .any(|p| command == *p || command.starts_with(&format!("{p} ")))
}
