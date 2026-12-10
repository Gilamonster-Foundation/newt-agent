//! `/devops runbook setup` (#3547): the numbered-list loop around
//! [`newt_core::runbook_setup`]. The caller supplies the line reader, the test
//! call and the config save, so the loop is the same for a lean, piped or rich
//! session and can be driven by a script.

use newt_core::runbook_setup::{answer, candidates, levels, render, test_outcome, Answer};
use newt_core::ToolLevel;
use serde_json::Value;
use std::collections::BTreeMap;

/// Run the wizard. `read_line` returns `None` when the operator cancels
/// (Ctrl-C, end of input). `test_call` makes one call to the named tool with
/// no arguments and returns its text. `save` writes the chosen levels.
pub(crate) fn run(
    defs: &[Value],
    configured: &BTreeMap<String, ToolLevel>,
    mut read_line: impl FnMut(&str) -> Option<String>,
    mut test_call: impl FnMut(&str) -> String,
    mut say: impl FnMut(&str),
    save: impl FnOnce(&BTreeMap<String, ToolLevel>) -> Result<(), String>,
) {
    let mut list = candidates(defs, configured);
    if list.is_empty() {
        say("No MCP tools are connected. Connect a server with /mcp, then run this again.");
        return;
    }
    say(&render(&list));
    loop {
        let Some(line) = read_line("runbook tools> ") else {
            say("Setup cancelled; nothing saved.");
            return;
        };
        match answer(&mut list, &line) {
            Err(why) => say(&why),
            Ok(Answer::Changed(note)) => say(&note),
            Ok(Answer::Cancel) => {
                say("Setup cancelled; nothing saved.");
                return;
            }
            Ok(Answer::Test(n)) => {
                let tool = &list[n - 1];
                // A test is one harmless call, so only a tool that is on at
                // Read is tried; a write-capable tool is never called here.
                if tool.level == Some(ToolLevel::Read) {
                    let outcome = test_outcome(&test_call(&tool.name));
                    say(&format!("{}: {outcome}", tool.name));
                } else {
                    say("Only a tool set to read can be tested; switch it to read first.");
                }
            }
            Ok(Answer::Save) => {
                let chosen = levels(&list);
                match save(&chosen) {
                    Ok(()) => say(&format!(
                        "Saved {} runbook tool(s). They apply to the next turn.",
                        chosen.len()
                    )),
                    Err(e) => say(&format!("Not saved: {e}")),
                }
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::RefCell;

    fn defs() -> Vec<Value> {
        ["docs__search", "slack__send_message", "db__drop_table"]
            .iter()
            .map(|n| json!({"type":"function","function":{"name":n,"description":"","parameters":{}}}))
            .collect()
    }

    fn drive(
        lines: &[&str],
    ) -> (
        Vec<String>,
        Vec<String>,
        Option<BTreeMap<String, ToolLevel>>,
    ) {
        let mut input = lines
            .iter()
            .map(|l| (*l).to_owned())
            .collect::<Vec<_>>()
            .into_iter();
        let said = RefCell::new(Vec::new());
        let tested = RefCell::new(Vec::new());
        let saved = RefCell::new(None);
        run(
            &defs(),
            &BTreeMap::new(),
            |_| input.next(),
            |tool| {
                tested.borrow_mut().push(tool.to_owned());
                "HTTP 401 Unauthorized".into()
            },
            |text| said.borrow_mut().push(text.to_owned()),
            |chosen| {
                *saved.borrow_mut() = Some(chosen.clone());
                Ok(())
            },
        );
        (said.into_inner(), tested.into_inner(), saved.into_inner())
    }

    #[test]
    fn enter_saves_the_safe_defaults_only() {
        let (_, tested, saved) = drive(&[""]);
        let saved = saved.expect("saved");
        assert!(tested.is_empty());
        assert_eq!(saved["docs__search"], ToolLevel::Read);
        assert_eq!(saved["slack__send_message"], ToolLevel::Ask);
        assert!(
            !saved.contains_key("db__drop_table"),
            "a write tool is off by default"
        );
    }

    #[test]
    fn a_test_only_calls_a_read_tool_and_names_a_sign_in_failure() {
        // Sorted: 1 db__drop_table (off), 2 docs__search (read), 3 slack__send_message (ask).
        let (said, tested, saved) = drive(&["test 1", "test 3", "test 2", "q"]);
        assert_eq!(tested, ["docs__search"]);
        assert!(said.iter().any(|s| s.contains("needs sign-in")), "{said:?}");
        assert_eq!(
            said.iter()
                .filter(|s| s.contains("Only a tool set to read"))
                .count(),
            2
        );
        assert!(saved.is_none(), "cancel saves nothing");
    }

    #[test]
    fn a_bad_line_is_explained_and_the_loop_goes_on() {
        let (said, _, saved) = drive(&["3=read", "1=ask", ""]);
        assert!(
            said.iter().any(|s| s.contains("stays at ask first")),
            "{said:?}"
        );
        assert_eq!(saved.unwrap()["db__drop_table"], ToolLevel::Ask);
    }

    #[test]
    fn end_of_input_cancels_and_no_tools_says_how_to_connect() {
        assert!(drive(&[]).2.is_none());
        let said = RefCell::new(Vec::new());
        run(
            &[],
            &BTreeMap::new(),
            |_| None,
            |_| String::new(),
            |t| said.borrow_mut().push(t.to_owned()),
            |_| Ok(()),
        );
        assert!(said.borrow()[0].contains("/mcp"));
    }
}
