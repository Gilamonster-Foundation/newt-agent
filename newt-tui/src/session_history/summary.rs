//! Keep status at the leading edge. It survives clipping before a long
//! command or path. Only known operator-facing fields become a label.
use super::ActionOutcome;
use newt_core::ExecOutcome;

pub(super) struct Label {
    tool: String,
    target: String,
}

fn safe(text: &str, limit: usize) -> String {
    let redacted = newt_core::redact_secrets(text);
    let cells = crate::cockpit::ansi::plain_cells(redacted.as_bytes());
    let mut out: String = cells
        .iter()
        .take(limit)
        .map(|&(c, _)| if c.is_control() { ' ' } else { c })
        .collect();
    if cells.len() > limit {
        out.push_str("...");
    }
    out
}

impl Label {
    pub(super) fn new(name: &str, detail: &str) -> Self {
        let target = match name {
            "grep" => serde_json::from_str::<serde_json::Value>(detail)
                .ok()
                .and_then(|a| a["pattern"].as_str().map(|s| safe(s, 160)))
                .unwrap_or_default(),
            "run_command" | "lifecycle" => safe(detail, 4096),
            "read_file" | "edit_file" | "write_file" | "delete_file" | "list_dir" | "find"
            | "code_search" | "tool_search" | "where_is" | "use_skill" | "git" | "prompt_read"
            | "artifact_read" => safe(detail, 256),
            _ => String::new(),
        };
        Self {
            tool: safe(name, 64),
            target,
        }
    }

    pub(super) fn command(&self) -> Option<String> {
        matches!(self.tool.as_str(), "run_command" | "lifecycle").then(|| self.target.clone())
    }

    fn action(&self, live: bool) -> String {
        let verbs = match self.tool.as_str() {
            "run_command" | "lifecycle" => ("Running", "Ran"),
            "read_file" | "prompt_read" | "artifact_read" => ("Reading", "Read"),
            "grep" | "find" | "code_search" | "tool_search" | "where_is" => {
                ("Searching for", "Searched for")
            }
            "edit_file" => ("Editing", "Edited"),
            "write_file" => ("Writing", "Wrote"),
            "delete_file" => ("Deleting", "Deleted"),
            "list_dir" => ("Listing", "Listed"),
            _ => (self.tool.as_str(), self.tool.as_str()),
        };
        let verb = if live { verbs.0 } else { verbs.1 };
        format!("{verb} {}", safe(&self.target, 120))
            .trim_end()
            .to_owned()
    }

    pub(super) fn active(&self) -> String {
        format!("* {}", self.action(true))
    }

    pub(super) fn done(
        &self,
        outcome: ActionOutcome,
        body: &str,
        changes: Option<(usize, usize)>,
    ) -> String {
        let action = self.action(false);
        let ok = match outcome {
            ActionOutcome::Cancelled => return format!("- Cancelled {}", self.action(true)),
            ActionOutcome::Interrupted => return format!("! Interrupted {}", self.action(true)),
            ActionOutcome::Returned {
                ok,
                execution,
                exit_code,
            } => {
                match execution {
                    Some(ExecOutcome::Denied) => return format!("x Denied {action}"),
                    Some(ExecOutcome::TimedOut) => return format!("x Timeout {action}"),
                    Some(ExecOutcome::Unavailable) => return format!("x Unavailable {action}"),
                    _ => {}
                }
                if !ok && matches!(self.tool.as_str(), "run_command" | "lifecycle") {
                    if let Some(code) = exit_code {
                        return format!("x exit {code} {action}");
                    }
                }
                ok
            }
        };
        let status = if ok { "+ OK" } else { "x Failed" };
        let detail = match (changes, self.tool.as_str()) {
            (Some((add, del)), _) => format!(" +{add} -{del}"),
            (_, "read_file") if ok => count(body.lines().count(), "line", "lines"),
            (_, "grep") if ok => grep_count(body),
            _ => String::new(),
        };
        format!("{status} {action}{detail}")
    }
}

fn count(n: usize, one: &str, many: &str) -> String {
    format!(" {n} {}", if n == 1 { one } else { many })
}

/// Grep emits path:line:text for a match and path-line-text for context.
/// Ignore separators and limit notices. Failure classification is typed.
fn grep_count(body: &str) -> String {
    if body.starts_with("no matches for ") {
        return " 0 matches".into();
    }
    let hits = body
        .lines()
        .filter(|line| {
            line.split_once(':')
                .and_then(|(_, s)| s.split_once(':'))
                .is_some_and(|(n, _)| n.parse::<usize>().is_ok())
        })
        .count();
    if body.contains("\n[stopped at ") {
        format!(" {hits}+ matches")
    } else {
        count(hits, "match", "matches")
    }
}
