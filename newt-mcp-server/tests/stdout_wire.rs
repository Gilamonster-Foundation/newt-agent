//! Regression (#2980 review): the real `newt-mcp-server` binary's stdout is
//! the JSON-RPC wire. The file tools once ran through an executor that painted
//! its call/result display on fd 1, so every `tools/call` was preceded by
//! non-JSON lines.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use serde_json::{json, Value};

fn call_tools(ws: &Path, home: &Path, requests: &[(&str, Value)]) -> Vec<Value> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_newt-mcp-server"))
        .current_dir(ws)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home)
        .env("NEWT_CONFIG_DIR", home.join(".newt"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    for (index, (name, arguments)) in requests.iter().enumerate() {
        let request = json!({
            "jsonrpc": "2.0", "id": index + 1, "method": "tools/call",
            "params": { "name": name, "arguments": arguments }
        });
        writeln!(stdin, "{request}").unwrap();
    }
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let stdout = String::from_utf8(out.stdout).unwrap();

    let frames: Vec<Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|e| panic!("{e}: {line:?}")))
        .collect();
    assert_eq!(frames.len(), requests.len(), "{stdout}");
    frames
}

#[test]
fn file_tool_calls_leave_only_json_lines_on_stdout() {
    let ws = tempfile::TempDir::new().unwrap();
    let home = tempfile::TempDir::new().unwrap();
    std::fs::write(ws.path().join("ok.txt"), "ordinary content\n").unwrap();
    let frames = call_tools(
        ws.path(),
        home.path(),
        &[
            ("read_file", json!({"path":"ok.txt"})),
            ("list_dir", json!({"path":"."})),
            ("grep", json!({"pattern":"ordinary","path":"."})),
        ],
    );
    assert!(
        frames[0].to_string().contains("ordinary content"),
        "{frames:?}"
    );
}

/// Ground the shell_run handler fixtures in the standalone server. Starting
/// its Tokio runtime before worker dispatch used to end the worker stream
/// without a result. Both script forms must return one JSON-RPC frame each.
#[cfg(all(feature = "confine", any(target_os = "linux", target_os = "macos")))]
#[test]
fn brush_scripts_return_results_on_the_standalone_mcp_wire() {
    let home = tempfile::TempDir::new().unwrap();
    let ws = tempfile::TempDir::new().unwrap();
    let cwd = ws.path().canonicalize().unwrap();
    let config = home.path().join(".newt");
    std::fs::create_dir(&config).unwrap();
    std::fs::write(
        config.join("config.toml"),
        format!(
            r#"
[caveats]
fs_read = {{ only = [{}] }}
fs_write = {{ only = [] }}
exec = {{ only = ["echo"] }}
net = "all"
max_calls = {{ at_most = 2 }}
valid_for_generation = "all"
"#,
            json!(cwd)
        ),
    )
    .unwrap();
    std::fs::write(cwd.join("one file.sh"), "printf '%s\\n' \"$1\"; exit 3\n").unwrap();
    let call = |cmd: &str| ("shell_run", json!({"cmd": cmd, "cwd": cwd}));
    let frames = call_tools(
        &cwd,
        home.path(),
        &[
            call("bash -- 'one file.sh' 'two words'"),
            call("bash -c 'echo answered; exit 5'"),
        ],
    );
    for (i, (expected, status)) in [("two words\n", 3), ("answered\n", 5)]
        .into_iter()
        .enumerate()
    {
        let frame = &frames[i];
        assert_eq!(frame["id"], i + 1, "{frame}");
        let result = &frame["result"];
        assert_ne!(result["isError"], true, "{frame}");
        let text = result["content"][0]["text"].as_str().unwrap();
        let receipt: Value = serde_json::from_str(text).unwrap();
        assert_eq!(receipt["stdout"], expected, "{receipt}");
        assert_eq!(receipt["exit_code"], status, "{receipt}");
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 14:46 EST | Date: 2026-12-28
