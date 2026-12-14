//! #3679: a file tool's result names the unresolved conflict hunks in the
//! file. Live: the first read of a 731-line file stopped at line 398 while two
//! of its five hunks sat at 434 and 663, and nothing in the result said so.

use super::*;

const HUNK: &str = "<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> topic\n";

/// Hunks at lines 3 and 50 of a 60-line file.
fn conflicted() -> String {
    let filler = |n: usize| (0..n).map(|i| format!("line {i}\n")).collect::<String>();
    format!("{}{HUNK}{}{HUNK}{}", filler(2), filler(42), filler(5))
}

async fn run(ws: &std::path::Path, name: &str, args: serde_json::Value) -> String {
    let caveats = super::caveats_rw(ws);
    let (model, _) =
        model_and_display(name, args, ws, &caveats, ToolCollaborators::default()).await;
    assert!(tool_result_ok(&model), "advice, never a refusal: {model}");
    model
}

const NAMED: &str = "2 unresolved conflict hunks (`<<<<<<<` at lines 3, 50, whole file)";

#[tokio::test]
async fn read_file_names_every_hunk_not_only_those_on_the_page() {
    let ws = tempfile::TempDir::new().unwrap();
    std::fs::write(ws.path().join("shell.txt"), conflicted()).unwrap();
    let model = run(
        ws.path(),
        "read_file",
        serde_json::json!({"path": "shell.txt", "limit": 10}),
    )
    .await;
    assert!(model.contains(NAMED), "{model}");
}

#[tokio::test]
async fn edit_file_names_the_hunks_left_in_the_file() {
    let ws = tempfile::TempDir::new().unwrap();
    std::fs::write(ws.path().join("shell.txt"), conflicted()).unwrap();
    let args = serde_json::json!({"path": "shell.txt", "old_string": "line 40\n", "new_string": "line forty\n"});
    let model = run(ws.path(), "edit_file", args).await;
    assert!(model.contains(NAMED), "{model}");
}

#[tokio::test]
async fn write_file_names_the_hunks_it_wrote() {
    let ws = tempfile::TempDir::new().unwrap();
    let args = serde_json::json!({"path": "shell.txt", "content": conflicted()});
    let model = run(ws.path(), "write_file", args).await;
    assert!(model.contains(NAMED), "{model}");
}

#[tokio::test]
async fn prose_rules_and_a_lone_fixture_marker_are_not_flagged() {
    let ws = tempfile::TempDir::new().unwrap();
    for (path, content) in [
        (
            "README.md",
            "Title\n=======\n\nProse that mentions ======= inline.\n",
        ),
        (
            "fixture.rs",
            "const LINE: &str = r\"\n<<<<<<< HEAD\n\";\nfn main() {}\n",
        ),
    ] {
        let model = run(
            ws.path(),
            "write_file",
            serde_json::json!({"path": path, "content": content}),
        )
        .await;
        assert!(!model.contains("conflict markers"), "{path}: {model}");
        let model = run(ws.path(), "read_file", serde_json::json!({"path": path})).await;
        assert!(!model.contains("conflict markers"), "{path}: {model}");
    }
}

/// On a `.rs` file the conflict note comes before the parse check: the markers
/// are why it no longer parses.
#[cfg(feature = "ast")]
#[tokio::test]
async fn on_rust_the_conflict_note_precedes_the_parse_check() {
    let ws = tempfile::TempDir::new().unwrap();
    let content = format!("fn a() {{}}\n{HUNK}");
    let model = run(
        ws.path(),
        "write_file",
        serde_json::json!({"path": "lib.rs", "content": content}),
    )
    .await;
    let note = model.find("conflict markers:").expect(&model);
    let parse = model.find("parse check:").expect(&model);
    assert!(note < parse, "{model}");
}
