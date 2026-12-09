//! The DevOps `runbook` tool (#3547): list, read and write runbook files.
//!
//! It owns no file access. A call is rewritten onto the governed `list_dir`,
//! `read_file` and `write_file` built-ins, aimed at [`DIR`], so every
//! filesystem caveat and permission prompt applies exactly as it does for any
//! other file tool. All this module decides is the path, and it only ever
//! yields one under [`DIR`].

use serde_json::{json, Value};

/// Where runbooks live, relative to the workspace root.
pub(crate) const DIR: &str = "runbooks";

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
pub(crate) fn route(args: &Value) -> Result<(&'static str, Value), String> {
    let action = args["action"].as_str().unwrap_or("");
    if action == "list" {
        return Ok(("list_dir", json!({"path": DIR})));
    }
    let name = args["name"].as_str().unwrap_or("");
    if !valid_name(name) {
        return Err(format!(
            "error: runbook: `name` must be lowercase letters, digits, - and _ (got `{name}`)"
        ));
    }
    let path = format!("{DIR}/{name}.md");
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

    #[test]
    fn routes_onto_the_governed_file_tools_under_the_runbook_dir() {
        let (tool, a) = route(&json!({"action":"read","name":"disk-full"})).unwrap();
        assert_eq!(
            (tool, a["path"].as_str()),
            ("read_file", Some("runbooks/disk-full.md"))
        );
        let (tool, a) =
            route(&json!({"action":"write","name":"disk-full","content":"# steps"})).unwrap();
        assert_eq!(tool, "write_file");
        assert_eq!(a["content"], "# steps");
        assert_eq!(route(&json!({"action":"list"})).unwrap().0, "list_dir");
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
                route(&json!({"action":"write","name":bad,"content":"x"})).is_err(),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn write_without_content_and_unknown_actions_are_refused() {
        assert!(route(&json!({"action":"write","name":"a"})).is_err());
        assert!(route(&json!({"action":"delete","name":"a"})).is_err());
    }
}
