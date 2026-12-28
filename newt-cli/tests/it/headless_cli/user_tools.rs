//! #2955. Test both discovery and the real confined Brush helper.

use super::{common, method, path, Mock, Request, ResponseTemplate};
use serde_json::{json, Value};
use std::fs;
use tokio::process::Command;

const DECLARATION: &str = r#"---
name: sample
description: Check one value.
parameters:
  type: object
  properties:
    value: {type: integer}
  required: [value]
caveats:
  exec: {only: [sh]}
---
Check one value.
"#;
const SCRIPT: &str = r#"#!/bin/sh
IFS= read -r request
[ "$request" = '{"value":3}' ] || exit 1
printf '%s\n' '{"status":"success","content":[{"text":"received=3"}]}'
"#;

/// Brush's sh preset omits the built-in test and printf commands. A
/// read-only script must use built-ins without launching either program.
#[tokio::test]
async fn installed_shell_tool_receives_json_and_returns_text() {
    if !newt_core::confined_exec::kernel_fs_fence_available() {
        return;
    }
    let home = common::isolated_root();
    let root = home.path().canonicalize().unwrap();
    let workspace = root.join("checkout");
    let scratch = root.join("scratch");
    let tool = root.join(".newt/tools/sample");
    fs::create_dir(&workspace).unwrap();
    fs::create_dir(&scratch).unwrap();
    fs::create_dir_all(&tool).unwrap();
    fs::write(tool.join("TOOL.md"), DECLARATION).unwrap();
    fs::write(tool.join("run.sh"), SCRIPT).unwrap();

    let server = common::inference_peer("fixture").await;
    Mock::given(method("POST"))
        .and(path("/api/chat"))
        .respond_with(|request: &Request| {
            let body: Value = request.body_json().unwrap();
            let done = body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|msg| msg["role"] == "tool");
            let message = if done {
                json!({"role":"assistant","content":"checked"})
            } else {
                json!({"role":"assistant","content":"","tool_calls":[{
                    "function":{"name":"user_sample","arguments":{"value":3}}
                }]})
            };
            ResponseTemplate::new(200).set_body_json(json!({"message":message,"done":true}))
        })
        .mount(&server)
        .await;
    let config = root.join(".newt/config.toml");
    fs::write(&config, format!("default_backend = 'fixture'\n[[backends]]\nname='fixture'\nendpoint='{}'\nmodel='fixture'\nkind='ollama'\n", server.uri())).unwrap();
    let message = root.join("message");
    fs::write(&message, "Check the sample.").unwrap();
    let events = root.join("events.jsonl");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_newt"));
    common::isolate(&mut cmd, &root);
    // The tools folder cannot itself be writable by the model.
    cmd.env("NEWT_USER_TOOLS", "installed")
        .env("TMPDIR", &scratch)
        .arg("--config")
        .arg(config)
        .args(["headless", "--confined", "--cwd"])
        .arg(&workspace)
        .arg("--instruction-file")
        .arg(message)
        .arg("--events")
        .arg(&events)
        .kill_on_drop(true);
    let output = tokio::time::timeout(newt_core::test_guard::HANG_GUARD, cmd.output())
        .await
        .unwrap()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    // #2955. The installed name used to count as a hallucination even on success.
    let report = super::solve_result_from(&events);
    assert_eq!(report["hallucinations"], 0);
    let requests: Vec<Value> = server
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .filter(|req| req.url.path() == "/api/chat")
        .map(|req| req.body_json().unwrap())
        .collect();
    assert_eq!(requests.len(), 2);
    let tools = requests[0]["tools"].as_array().unwrap();
    assert!(tools.iter().any(|t| t["function"]["name"] == "user_sample"));
    assert!(tools.iter().all(|t| t["function"]["name"] != "spawn_agent"));
    let last = requests[1]["messages"].as_array().unwrap().last().unwrap();
    assert_eq!(last["role"], "tool");
    assert!(
        last["content"].as_str().unwrap().contains("received=3"),
        "{last}"
    );
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:23 EST | Date: 2026-12-27
