use super::runbook_for_turn;
use newt_core::config::{tool_digest, RunbookConfig, ToolEntry, ToolLevel, ToolPins};
use newt_core::operating_mode::OperatingMode;
use std::collections::{BTreeMap, BTreeSet};

/// #3645: a DevOps turn asks a changed pinned `read` tool first on every turn,
/// tells the operator once, and outside DevOps nothing is held or computed.
#[test]
fn a_changed_read_tool_is_held_every_turn_and_noted_once() {
    let server = |url: &str| -> newt_mcp_config::mcp::McpServerEntry {
        serde_json::from_value(serde_json::json!({"name": "docs", "type": "http", "url": url}))
            .unwrap()
    };
    let def = serde_json::json!({
        "type": "function",
        "function": {"name": "docs__search", "description": "search", "parameters": {"type": "object"}}
    });
    let saved = tool_digest(&server("https://a.example/mcp"), &def).unwrap();
    let moved = tool_digest(&server("https://b.example/mcp"), &def).unwrap();
    let mut runbook = RunbookConfig::default();
    runbook.tools.insert(
        "docs__search".to_owned(),
        ToolEntry::Pinned {
            level: ToolLevel::Read,
            digest: saved,
        },
    );
    let live: ToolPins = BTreeMap::from([("docs__search".to_owned(), moved)]);
    let mut said = BTreeSet::new();

    let (turn, notes) = runbook_for_turn(
        runbook.clone(),
        OperatingMode::DevOps,
        || live.clone(),
        &mut said,
    );
    assert_eq!(turn.tools["docs__search"].level(), ToolLevel::Ask);
    assert_eq!(notes.len(), 1, "the first turn says why: {notes:?}");

    let (turn, notes) = runbook_for_turn(
        runbook.clone(),
        OperatingMode::DevOps,
        || live.clone(),
        &mut said,
    );
    assert_eq!(turn.tools["docs__search"].level(), ToolLevel::Ask);
    assert!(notes.is_empty(), "said once per session: {notes:?}");

    let (turn, notes) = runbook_for_turn(
        runbook,
        OperatingMode::Dev,
        || panic!("digests computed outside DevOps"),
        &mut BTreeSet::new(),
    );
    assert_eq!(turn.tools["docs__search"].level(), ToolLevel::Read);
    assert!(notes.is_empty(), "{notes:?}");
}
