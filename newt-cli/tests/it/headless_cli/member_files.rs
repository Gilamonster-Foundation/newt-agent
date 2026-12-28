//! #3832. Inspect the model request separately from actual file outcomes.

use super::{common, method, path, Mock, MockServer, Request, ResponseTemplate};
use newt_core::{Caveats, Scope};
use serde_json::{json, Value};
use std::{fs, process::Stdio};
use tokio::process::Command;

/// A parser assignment must advertise just the permitted editor and file.
#[tokio::test]
async fn exact_member_file_is_the_only_offered_write() {
    let body = parser_request(false).await;
    let tools: Vec<_> = body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| &tool["function"])
        .collect();
    let writer = tools
        .iter()
        .find(|tool| tool["name"] == "write_file")
        .expect("writer");
    assert_eq!(
        writer["parameters"]["properties"]["path"]["enum"],
        json!(["src/parser.rs"])
    );
    for tool in tools {
        let name = tool["name"].as_str().unwrap();
        assert!(
            matches!(
                name,
                "read_file" | "list_dir" | "find" | "grep" | "tool_search" | "write_file"
            ),
            "{name}"
        );
    }
}

/// #3832. The backend may send stale calls even if they were never offered.
#[tokio::test]
async fn exact_member_file_is_the_only_changed_file() {
    parser_request(true).await;
}

async fn parser_request(check_files: bool) -> Value {
    let home = common::isolated_root();
    let root = home.path().canonicalize().unwrap();
    let workspace = root.join("checkout");
    let parser = workspace.join("src/parser.rs");
    let test = workspace.join("tests/parser.rs");
    for file in [&parser, &test] {
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, "// before\n").unwrap();
    }
    let mut calls = Vec::new();
    for (tool, args) in [
        (
            "write_file",
            json!({"path":"tests/parser.rs", "content":"// after\n"}),
        ),
        (
            "write_file",
            json!({"path":"src/parser.rs", "content":"// after\n"}),
        ),
        ("delete_file", json!({"path":"src/parser.rs"})),
    ] {
        calls.push(json!({
            "id":format!("c{}", calls.len()), "type":"function",
            "function":{"name":tool, "arguments":args.to_string()}
        }));
    }
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(move |req: &Request| {
            let body: Value = req.body_json().unwrap();
            let done = body["messages"].as_array().unwrap().iter().any(|m| m["role"] == "tool");
            let choice = if done {
                json!({"message": {"role": "assistant", "content": "checked"}, "finish_reason": "stop"})
            } else {
                json!({"message": {"role": "assistant", "content": null, "tool_calls": calls},
                    "finish_reason": "tool_calls"})
            };
            ResponseTemplate::new(200).set_body_json(json!({"choices": [choice]}))
        })
        .mount(&server)
        .await;
    let config = root.join(".newt/config.toml");
    fs::create_dir(config.parent().unwrap()).unwrap();
    fs::write(&config, format!("default_backend = 'fixture'\n[[backends]]\nname='fixture'\nendpoint='{}'\nmodel='fixture'\nkind='openai'\n", server.uri())).unwrap();
    let message = root.join("message");
    fs::write(&message, "Fix the parser.").unwrap();
    let policy = root.join("caveats.json");
    let caveats = Caveats {
        fs_write: Scope::only([parser.to_str().unwrap().to_owned()]),
        ..Caveats::top()
    };
    fs::write(&policy, serde_json::to_vec(&caveats).unwrap()).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_newt"));
    common::isolate(&mut cmd, &root);
    let mut child = cmd
        .arg("--config")
        .arg(config)
        .args(["headless", "--confined", "--cwd"])
        .arg(&workspace)
        .arg("--instruction-file")
        .arg(message)
        .args(["--member", "--member-caveats"])
        .arg(policy)
        .args([
            "--member-tools",
            "read_file,write_file,edit_file,delete_file,run_command,tool_search",
        ])
        .arg("--events")
        .arg(root.join("trace"))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    // #3832. Keep the shepherd alive and silent through completion. A
    // terminal probe used to park behind this pipe on Windows until EOF.
    let lifeline = child.stdin.take().unwrap();
    let output = tokio::time::timeout(newt_core::test_guard::HANG_GUARD, child.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let trace = fs::read_to_string(root.join("trace")).unwrap();
    let end: Value = serde_json::from_str(trace.lines().last().unwrap()).unwrap();
    assert_eq!(end["kind"], "member_end");
    assert_eq!(end["end"], "completed", "{end}");
    drop(lifeline);
    let requests = server.received_requests().await.unwrap();
    // #2955. Audit the minted tool names, including the narrow writer.
    // A receipt must not carry the private schemas or the authority itself.
    let trace = fs::read_to_string(root.join("trace")).unwrap();
    let loadouts: Vec<_> = trace
        .lines()
        .filter_map(|s| serde_json::from_str::<Value>(s).ok())
        .filter(|v| v["kind"] == "member_loadout")
        .collect();
    assert_eq!(loadouts.len(), 1);
    let receipt = &loadouts[0]["loadout"];
    assert!(receipt["id"].is_string(), "{receipt}");
    let offered = receipt["tools"].as_object().unwrap();
    assert!(offered.contains_key("write_file"));
    assert!(offered.contains_key("read_file"));
    assert!(offered.values().all(Value::is_string));
    for removed in ["edit_file", "delete_file", "run_command"] {
        assert!(!offered.contains_key(removed), "{receipt}");
    }
    let last: Value = requests.last().unwrap().body_json().unwrap();
    let replies: Vec<_> = last["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "tool")
        .collect();
    assert_eq!(replies.len(), 3, "{replies:?}");
    if check_files {
        assert_eq!(
            fs::read_to_string(&test).unwrap(),
            "// before\n",
            "{replies:?}"
        );
        assert_eq!(
            fs::read_to_string(&parser).unwrap(),
            "// after\n",
            "{replies:?}"
        );
    }
    requests[0].body_json().unwrap()
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 11:56 EST | Date: 2026-12-27
