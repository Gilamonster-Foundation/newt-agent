//! Keep status at the leading edge. It survives clipping before a long
//! command or path. Only known operator-facing fields become a label.
use super::ActionOutcome;
use newt_core::ExecOutcome;

pub(super) struct Label {
    tool: String,
    target: String,
}

pub(super) fn safe(text: &str, limit: usize) -> String {
    display(text, limit, ' ')
}

// Redact once across the complete value. The terminal scanner strips control
// bytes, so recover logical breaks before scanning each line for display.
fn display(text: &str, limit: usize, separator: char) -> String {
    let redacted = newt_core::redact_secrets(text);
    let mut cells = redacted.split('\n').enumerate().flat_map(|(i, line)| {
        (i > 0).then_some(separator).into_iter().chain(
            crate::cockpit::ansi::plain_cells(line.as_bytes())
                .into_iter()
                .map(|(c, _)| if c.is_control() { ' ' } else { c }),
        )
    });
    let mut out: String = cells.by_ref().take(limit).collect();
    if cells.next().is_some() {
        out.push_str("...");
    }
    out
}

/// A routed build carries structured arguments. Only its literal command
/// belongs in the disclosure. Ignore routing metadata and malformed lists.
fn build_command(detail: &str) -> Option<String> {
    let args = serde_json::from_str::<serde_json::Value>(detail).ok()?;
    let words = args["argv"]
        .as_array()?
        .iter()
        .map(|arg| arg.as_str().map(newt_mcp_config::mcp::shell_quote_arg))
        .collect::<Option<Vec<_>>>()?;
    (!words.is_empty()).then(|| words.join(" "))
}

impl Label {
    pub(super) fn new(name: &str, detail: &str) -> Self {
        if name == "build_exec" {
            if let Some(command) = build_command(detail) {
                return Self::new("run_command", &command);
            }
        }
        let target = match name {
            "grep" => serde_json::from_str::<serde_json::Value>(detail)
                .ok()
                .and_then(|a| a["pattern"].as_str().map(|s| safe(s, 160)))
                .unwrap_or_default(),
            "run_command" | "lifecycle" => display(detail, 4096, '\n'),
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
                // A refused or unavailable command never ran.
                let attempted = || {
                    self.command()
                        .map_or_else(|| self.action(true), |cmd| safe(&cmd, 120))
                };
                match execution {
                    Some(ExecOutcome::Denied) => return format!("x Denied {}", attempted()),
                    Some(ExecOutcome::TimedOut) => return format!("x Timeout {action}"),
                    Some(ExecOutcome::Unavailable) => {
                        return format!("x Unavailable {}", attempted())
                    }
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
        let status = if ok { "OK" } else { "x Failed" };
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

/// #3792. The router turns a plain cargo test into build_exec. Retain
/// its command and typed outcome without echoing the route's other data.
#[test]
fn routed_build_shows_the_command_and_exit_code() {
    let label = Label::new(
        "build_exec",
        r#"{"argv":["cargo","test","-p","code"],"cwd":"private","env":{"flag":"opaque"}}"#,
    );
    assert_eq!(label.active(), "* Running cargo test -p code");
    assert_eq!(label.command().as_deref(), Some("cargo test -p code"));
    let failure = ActionOutcome::Returned {
        ok: false,
        execution: None,
        exit_code: Some(101),
    };
    assert_eq!(
        label.done(failure, "failure", None),
        "x exit 101 Ran cargo test -p code"
    );
    let refusal = ActionOutcome::Returned {
        ok: false,
        execution: Some(ExecOutcome::Denied),
        exit_code: None,
    };
    assert_eq!(label.done(refusal, "", None), "x Denied cargo test -p code");
    let quoted = Label::new("build_exec", r#"{"argv":["just","two words"]}"#);
    assert_eq!(quoted.command().as_deref(), Some("just 'two words'"));
    for args in [r#"{"argv":["cargo",null]}"#, r#"{"argv":[]}"#, "opaque"] {
        let unknown = Label::new("build_exec", args);
        assert!(unknown.command().is_none());
        assert_eq!(unknown.active(), "* build_exec");
    }
}
