//! #2959 / PR #2985 r1: `/context request` previews what the NEXT ordinary
//! request sends. Each case drives the production binary through the real
//! slash handler and a real following turn against a recording mock, then
//! compares the previewed tool names with the tool names that turn sent.
//!
//! Grounds the mocked `tool_set` parity tests in `newt-core`: those feed both
//! sides the same disposition by hand, so only a real session can catch the
//! command resolving a different mode, disposition or allow list than the
//! ordinary turn does.
#![cfg(target_os = "linux")]

mod common;

use serde_json::{json, Value};
use std::os::unix::fs::DirBuilderExt as _;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

const TASK: &str = "Create the task checkout and implement the approval guard.";

struct Session {
    transcript: String,
    sent_tools: Vec<String>,
    tool_schemas: Value,
    sent_system: Vec<String>,
    requests_before_task: usize,
    requests: usize,
}

fn tool_names(body: &Value) -> Vec<String> {
    let mut names: Vec<String> = body["tools"]
        .as_array()
        .map(|tools| {
            tools
                .iter()
                .filter_map(|t| {
                    t["function"]["name"]
                        .as_str()
                        .or_else(|| t["name"].as_str())
                })
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

/// The previewed table rows between `## Tools (` and `Total`.
fn previewed_tools(transcript: &str) -> Vec<String> {
    let mut names: Vec<String> = transcript
        .lines()
        .map(|l| l.trim_start_matches('>').trim())
        .skip_while(|l| !l.contains("## Tools ("))
        .skip(4)
        .take_while(|l| l.starts_with("| "))
        .filter_map(|l| l.trim_start_matches("| ").split(" |").next())
        .map(str::to_owned)
        .collect();
    names.sort();
    names
}

async fn session(extra_config: &str, script: &str) -> Session {
    session_with_tools(extra_config, script, None).await
}

async fn session_with_tools(
    extra_config: &str,
    script: &str,
    reviewed_preset: Option<&str>,
) -> Session {
    let preset = reviewed_preset.unwrap_or("workspace_edit");
    let root = common::isolated_root();
    let config_dir = root.path().join(".newt");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&config_dir)
        .unwrap();
    let config = config_dir.join("config.toml");
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"data":[{"id":"preview-fixture","context_length":131072}]})),
        )
        .mount(&server)
        .await;
    let bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let capture = Arc::clone(&bodies);
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(move |req: &Request| {
            capture
                .lock()
                .unwrap()
                .push(serde_json::from_slice(&req.body).unwrap());
            ResponseTemplate::new(200).set_body_json(json!({
                "model":"preview-fixture",
                "choices":[{"message":{"role":"assistant","content":"done"},"finish_reason":"stop"}],
                "usage":{"prompt_tokens":32,"completion_tokens":8}
            }))
        })
        .mount(&server)
        .await;
    std::fs::write(
        &config,
        format!(
            r#"default_backend = "fixture"
[[backends]]
name = "fixture"
endpoint = "{}"
model = "preview-fixture"
kind = "openai"
api = "chat_completions"
[tui]
max_tool_rounds = 2
[tui.permissions]
preset = "{preset}"
net = []
prompt = false
[memory]
provider = "rolling_window"
context_tokens = 131072
note_nudge_interval = 0
[context]
manager = "append-only"
[context.features]
semantic = false
experiential = false
scheduled = true
{extra_config}
"#,
            server.uri()
        ),
    )
    .unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_newt"));
    common::isolate(&mut cmd, root.path());
    if reviewed_preset.is_some() {
        cmd.env("NEWT_USER_TOOLS", "reviewed");
    }
    cmd.arg("--config-dir")
        .arg(&config_dir)
        .arg("--config")
        .arg(&config)
        .args([
            "--no-splash",
            "--plain",
            "--ephemeral",
            "--no-agents-file",
            "--no-prompt-for-permissions",
        ])
        .env("TERM", "dumb")
        .env("NO_COLOR", "1")
        .env("NEWT_NO_MODEL_PULL", "1")
        .env("NEWT_NUDGE", "off")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    // #2972: a new session has no controlling terminal, so the transcript is
    // never re-wrapped to a narrow PTY width.
    // SAFETY: `setsid` is async-signal-safe and touches no shared state.
    unsafe {
        cmd.pre_exec(|| match libc::setsid() {
            -1 => Err(std::io::Error::last_os_error()),
            _ => Ok(()),
        });
    }
    let mut child = cmd.spawn().unwrap();
    let mut input = child.stdin.take().unwrap();
    input
        .write_all(format!("{script}\n{TASK}\n/quit\n").as_bytes())
        .await
        .unwrap();
    drop(input);
    let output = tokio::time::timeout(Duration::from_secs(90), child.wait_with_output())
        .await
        .expect("session watchdog; child is killed on drop")
        .unwrap();
    let transcript = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.status.success(), "{transcript}");
    let bodies = bodies.lock().unwrap();
    let task_request = bodies
        .iter()
        .find(|b| {
            b["messages"].as_array().is_some_and(|m| {
                m.iter().any(|m| {
                    m["role"] == "user" && m["content"].as_str().is_some_and(|s| s.contains(TASK))
                })
            })
        })
        .unwrap_or_else(|| panic!("the task request was never sent: {transcript}"));
    Session {
        sent_tools: tool_names(task_request),
        tool_schemas: task_request["tools"].clone(),
        sent_system: task_request["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["role"] == "system")
            .filter_map(|m| m["content"].as_str().map(str::to_owned))
            .collect(),
        requests: bodies.len(),
        requests_before_task: bodies
            .iter()
            .position(|b| b == task_request)
            .expect("task request is in the list"),
        transcript,
    }
}

fn assert_parity(s: &Session) {
    assert!(
        s.transcript
            .contains("next request (preview; nothing sent)"),
        "{}",
        s.transcript
    );
    let previewed = previewed_tools(&s.transcript);
    assert!(!s.sent_tools.is_empty(), "{}", s.transcript);
    assert_eq!(
        previewed, s.sent_tools,
        "previewed tools differ from the ordinary request's\n{}",
        s.transcript
    );
    // The preview never sends: only the task turn reaches the server.
    assert_eq!(s.requests_before_task, 0, "{}", s.transcript);
}

/// #2955. Omitting the session permissions from the preview lost the
/// reviewed specialist even when the next request could delegate.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reviewed_specialist_preview_uses_session_permissions() {
    if !newt_core::confined_exec::kernel_fs_fence_available() {
        return;
    }
    for (preset, allowed) in [("workspace_dev", true), ("workspace_edit", false)] {
        let s = session_with_tools("", "/context request", Some(preset)).await;
        assert_eq!(
            s.sent_tools.iter().any(|name| name == "spawn_agent"),
            allowed,
            "{preset}"
        );
        assert_parity(&s);
    }
}

/// Plan mode narrows an action-shaped turn to the read-only catalog; the
/// preview must show that narrowed set, not the Act set.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plan_mode_preview_matches_the_next_request() {
    let s = session("", "/mode plan\n/context request").await;
    assert_parity(&s);
    assert!(
        !s.sent_tools.contains(&"write_file".to_string()),
        "{}",
        s.transcript
    );
}

/// Plan mode plus an allow list: both ceilings apply to the next request.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plan_mode_with_an_allow_list_preview_matches_the_next_request() {
    let s = session(
        "[tool_exposure]\nallow_list = [\"read_file\", \"write_file\"]",
        "/mode plan\n/context request",
    )
    .await;
    assert_parity(&s);
    assert_eq!(
        s.sent_tools,
        vec!["read_file".to_string()],
        "{}",
        s.transcript
    );
}

/// Read-only exposure.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn read_only_preview_matches_the_next_request() {
    let s = session("[tool_exposure]\nread_only = true", "/context request").await;
    assert_parity(&s);
}

/// Auto: the preview names the working style the next action turn gets
/// (`configured="auto" effective="dev"`), and a second preview still shows it
/// (the pending selection is peeked, never consumed).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn auto_mode_preview_names_the_effective_style_the_next_request_uses() {
    let s = session("", "/mode auto\n/context request\n/context request").await;
    assert_parity(&s);
    let effective = |text: &str| {
        text.lines()
            .find(|l| l.contains("configured=\"auto\""))
            .map(str::to_owned)
    };
    let sent = s
        .sent_system
        .iter()
        .find_map(|t| effective(t))
        .unwrap_or_else(|| panic!("no auto line in the sent system: {}", s.transcript));
    assert!(
        s.transcript.contains(sent.trim()),
        "the preview must carry the same mode line as the request: {sent}\n{}",
        s.transcript
    );
}

/// The protected active-prompt card rides the real request after the leading
/// system messages, so the preview must list it as a labelled component, and
/// must not call anything "as sent".
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn preview_includes_the_active_prompt_card_and_is_labelled_partial() {
    let s = session("", "/context request").await;
    assert!(
        s.sent_system
            .iter()
            .any(|t| t.contains("[NEWT ACTIVE PROMPT v1]")),
        "{}",
        s.transcript
    );
    assert!(s.transcript.contains("| card |"), "{}", s.transcript);
    assert!(
        s.transcript.contains("(preview, partial)"),
        "{}",
        s.transcript
    );
    assert!(s.transcript.contains("Total (partial)"), "{}", s.transcript);
    assert!(!s.transcript.contains("as sent"), "{}", s.transcript);
}

/// #2939: ground the context browser in a real CLI session with a mock
/// provider. Viewing a previous send must not issue a preview or a request.
#[tokio::test]
async fn context_browser_reads_an_actual_send_and_discard_is_immediate() {
    let s = session(
        "",
        &format!(
            "/context record on\n{TASK}\n/context browse 1\n/context record off\n/context browse"
        ),
    )
    .await;
    assert_eq!(s.requests, 2, "{}", s.transcript);
    let (_, viewer) = s
        .transcript
        .split_once("Turn 1 · request 1")
        .expect("recorded first turn");
    let (viewer, after) = viewer
        .split_once("Context recording is off. Cleared")
        .expect("discarded");
    assert!(!after.contains("Turn 1 · request 1"));
    assert!(after.contains("Use /context record on before the next turn."));
    assert!(viewer.contains(TASK), "{viewer}");
    let system = s
        .sent_system
        .first()
        .expect("system message")
        .lines()
        .next()
        .unwrap();
    assert!(viewer.contains(system), "{viewer}");
    assert!(!s.sent_tools.is_empty());
    for tool in s.sent_tools {
        assert!(
            viewer.contains(&format!("tool schema · {tool} · ")),
            "{tool} missing from dispatched schemas"
        );
    }
    assert!(viewer.contains("\"parameters\""));
}

/// #2960. A project preset narrows generated guidance. The operator's
/// verbatim prompt still replaces it, even when it names a hidden tool.
#[tokio::test]
async fn review_preserves_an_explicit_system_prompt() {
    let dir = common::isolated_root();
    let file = dir.path().join("operator.txt");
    let text = "Do not call write_file or run_command.";
    std::fs::write(&file, text).unwrap();
    let cfg = format!("[prompt]\nfile = {:?}\n", file.to_str().unwrap());
    let s = session(&cfg, "/settings caveats review\n/context request").await;
    assert_parity(&s);
    assert_eq!(s.sent_system, [text]);
    assert!(!s.sent_tools.iter().any(|t| t == "write_file"));
}

/// #2960. The schemas and preview followed the preset while the generated
/// instructions still advertised the session's write tools and shell.
fn assert_project_advice(session: &Session) {
    let tools = session
        .sent_system
        .iter()
        .flat_map(|text| text.lines())
        .find(|line| line.contains("You have tools:"))
        .expect("default tool instructions");
    for name in ["read_file", "write_file", "edit_file", "run_command"] {
        let offered = session.sent_tools.iter().any(|t| t == name);
        assert_eq!(tools.contains(name), offered, "advice for {name}: {tools}");
    }
    assert_eq!(
        session
            .sent_system
            .iter()
            .any(|text| text.contains("run_command starts here")),
        session.sent_tools.iter().any(|name| name == "run_command")
    );
}

/// #2960. A session change takes effect on the next ordinary request.
/// The preview, report inputs and phase choices must all use that snapshot.
#[tokio::test]
async fn developer_caveats_shape_the_next_request_and_preview() {
    let lifecycle = r#"[lifecycle]
test="cargo test --lib"
lint="cargo clippy"
check="cargo check --workspace"
clean="cargo clean"
"#;
    let s = session(
        lifecycle,
        "/settings caveats developer\n/settings caveats lint off\n/context request",
    )
    .await;
    assert_parity(&s);
    assert_project_advice(&s);
    assert!(
        !s.sent_tools.iter().any(|n| n == "run_command"),
        "{}",
        s.transcript
    );
    assert!(s.sent_tools.iter().any(|n| n == "write_file"));
    let phase = s
        .tool_schemas
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["function"]["name"] == "lifecycle")
        .expect("configured project commands");
    let params = &phase["function"]["parameters"];
    assert_eq!(
        params["properties"]["phase"]["enum"],
        serde_json::json!(["check", "test"])
    );
    assert!(params["properties"].get("dir").is_none());
    let review = session(
        lifecycle,
        "/settings caveats developer\n/settings caveats write off\n/context request",
    )
    .await;
    assert_parity(&review);
    assert_project_advice(&review);
    assert!(!review.sent_tools.iter().any(|n| matches!(
        n.as_str(),
        "write_file" | "edit_file" | "lifecycle" | "run_command"
    )));
    assert!(review.sent_tools.iter().any(|n| n == "read_file"));
    let restored = session(
        lifecycle,
        "/settings caveats review\n/settings caveats session\n/context request",
    )
    .await;
    assert_parity(&restored);
    assert_project_advice(&restored);
    assert!(restored.sent_tools.iter().any(|n| n == "run_command"));

    let plain_review = session(lifecycle, "/settings caveats review\n/context request").await;
    assert_parity(&plain_review);
    assert_project_advice(&plain_review);
}

/// #3834. A session without any retained member trial must not project the
/// latest chat request as a successful operation or call another model.
#[tokio::test]
async fn missing_member_result_stays_missing() {
    let s = session(
        "",
        "/context record on\n/context result\n/context record off\n/context result",
    )
    .await;
    assert_eq!(s.requests, 1, "{}", s.transcript);
    assert!(
        s.transcript.contains("No recorded member result"),
        "{}",
        s.transcript
    );
    assert!(
        s.transcript
            .contains("Use /context record on before the next turn."),
        "{}",
        s.transcript
    );
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 23:42 EST | Date: 2026-12-27
