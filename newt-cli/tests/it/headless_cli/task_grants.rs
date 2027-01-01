//! `newt headless --grants` and `--require-fence` (#4019): a parent program
//! gives one run less authority than the confined lane, and can rely on it.

use super::{common, method, path, Mock, MockServer, Request, ResponseTemplate};
use serde_json::{json, Value};
use std::fs;

/// The run may write `allowed`, inside its workspace, and nothing else. Both a
/// file tool and a program it starts try `allowed` and then the rest of the
/// workspace, which the lane alone would permit. The parent's environment asks
/// for full access throughout.
#[tokio::test(flavor = "multi_thread")]
async fn a_run_writes_only_inside_the_grants_it_was_given() {
    let mut command = common::newt();
    let root = command.home().canonicalize().unwrap();
    let workspace = root.join("workspace");
    let allowed = workspace.join("allowed");
    fs::create_dir_all(&allowed).unwrap();

    let mut calls = Vec::new();
    for dir in [&allowed, &workspace] {
        let shell = dir.join("from-program");
        let shell = newt_mcp_config::mcp::shell_quote_arg(shell.to_str().unwrap());
        for (name, args) in [
            (
                "write_file",
                json!({"path": dir.join("from-tool"), "content": "x\n"}),
            ),
            (
                "run_command",
                json!({"command": format!("/usr/bin/touch {shell}")}),
            ),
        ] {
            calls.push(
                json!({"id": format!("c{}", calls.len()), "type": "function",
                "function": {"name": name, "arguments": args.to_string()}}),
            );
        }
    }
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(move |req: &Request| {
            let body: Value = req.body_json().unwrap();
            let done = body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m["role"] == "tool");
            let choice = if done {
                json!({"message": {"role": "assistant", "content": "done"}, "finish_reason": "stop"})
            } else {
                json!({"message": {"role": "assistant", "content": null, "tool_calls": calls},
                    "finish_reason": "tool_calls"})
            };
            ResponseTemplate::new(200).set_body_json(json!({"choices": [choice]}))
        })
        .mount(&server)
        .await;
    let config = root.join("config.toml");
    fs::write(
        &config,
        format!(
            "default_backend = 'fixture'\n[[backends]]\nname='fixture'\nendpoint='{}'\nmodel='fixture'\nkind='openai'\n",
            server.uri()
        ),
    )
    .unwrap();
    let task = root.join("task");
    fs::write(&task, "Write the files.").unwrap();
    let grants = root.join("grants.json");
    // Spelled out, because docs/guide/flock.md shows callers this form.
    let handed = json!({
        "fs_read": "all",
        "fs_write": {"only": [allowed]},
        "exec": "all",
        "net": {"only": []},
        "max_calls": "unlimited",
        "valid_for_generation": "all",
    });
    fs::write(&grants, handed.to_string()).unwrap();
    let events = root.join("events");

    let fenced = newt_core::confined_exec::kernel_fs_fence_available();
    let output = command
        .arg("--config")
        .arg(&config)
        .args(["headless", "--cwd"])
        .arg(&workspace)
        .arg("--instruction-file")
        .arg(&task)
        .arg("--grants")
        .arg(&grants)
        .arg("--events")
        .arg(&events)
        .env("NEWT_FULL_ACCESS", "1")
        .env("NEWT_DISABLE_OCAP", "1")
        .env("NEWT_UNSAFE_HOST_EXEC", "1")
        .env("NEWT_WRITE_PATHS", &root)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");

    let requests = server.received_requests().await.unwrap();
    let replies: Value = requests.last().unwrap().body_json().unwrap();
    assert!(allowed.join("from-tool").exists(), "{replies:#}");
    assert!(!workspace.join("from-tool").exists(), "{replies:#}");
    // Without a fence the program is refused, never run unconfined.
    assert_eq!(allowed.join("from-program").exists(), fenced, "{replies:#}");
    assert!(!workspace.join("from-program").exists(), "{replies:#}");

    let first: Value =
        serde_json::from_str(fs::read_to_string(&events).unwrap().lines().next().unwrap()).unwrap();
    assert_eq!(first["kind"], "grants");
    assert_eq!(first["fence"], fenced);
    for axis in ["fs_write", "net"] {
        assert_eq!(first["caveats"][axis], handed[axis], "{axis}");
    }
}

/// Requiring the fence starts the run or refuses it, by what the system can do.
/// The config is missing a model, so a run that starts still ends before any
/// request.
#[test]
fn a_run_that_requires_the_fence_refuses_to_start_without_one() {
    let mut command = common::newt();
    let root = command.home().to_path_buf();
    let task = root.join("task");
    fs::write(&task, "x").unwrap();
    let config = root.join("config.toml");
    fs::write(
        &config,
        "default_backend = 'f'\n[[backends]]\nname='f'\nendpoint='http://127.0.0.1:9'\nkind='openai'\n",
    )
    .unwrap();
    let output = command
        .arg("--config")
        .arg(&config)
        .args(["headless", "--require-fence", "--cwd"])
        .arg(&root)
        .arg("--instruction-file")
        .arg(&task)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert_eq!(
        stderr.contains("--require-fence"),
        !newt_core::confined_exec::kernel_fs_fence_available(),
        "{stderr}"
    );
}

/// Grants have no effect with OCAP off, so the pair is refused.
#[test]
fn grants_and_unsafe_host_exec_are_refused_together() {
    for flags in [&["--grants", "g.json"][..], &["--require-fence"]] {
        let output = common::newt()
            .args(["headless", "--instruction-file", "t", "--unsafe-host-exec"])
            .args(flags)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("cannot be used with"), "{stderr}");
    }
}

// Model: claude-opus-5-6 | Harness: Claude Code | Operator: Shawn Hartsock | Date: 2027-01-01
