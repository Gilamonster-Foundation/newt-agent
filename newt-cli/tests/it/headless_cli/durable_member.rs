//! A durable member (#3569) answers message after message in one context.
#[cfg(unix)]
use super::*;

/// Answers each request with the number of user messages it carries, so a
/// reply shows whether the second turn saw the first.
#[cfg(unix)]
struct CountUserTurns;

#[cfg(unix)]
impl Respond for CountUserTurns {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
        let users = body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["role"] == "user")
            .count();
        let text = format!("seen {users}");
        let frame =
            serde_json::json!({"choices": [{"delta": {"content": text}, "finish_reason": "stop"}]});
        let usage = serde_json::json!({"choices": [], "usage": {"prompt_tokens": 10, "completion_tokens": 7}});
        let sse = format!("data: {frame}\n\ndata: {usage}\n\ndata: [DONE]\n\n");
        ResponseTemplate::new(200).set_body_raw(sse.into_bytes(), "text/event-stream")
    }
}

/// Reply texts of the `member_end` lines in `events`.
#[cfg(unix)]
fn answers(events: &std::path::Path) -> Vec<String> {
    std::fs::read_to_string(events)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|v| v["kind"] == "member_end")
        .map(|v| v["reply"].as_str().unwrap_or_default().to_string())
        .collect()
}

/// Fails without `--member-durable`: a plain member runs its one objective
/// and exits, so the second message is never answered and its context never
/// carries the first.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_durable_member_answers_each_message_in_one_context_until_stdin_ends() {
    durable_conversation(false).await;
}

/// Grounds the durable argv checks against the real child and records which
/// server and model answered when the session overrides the configured default.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_durable_member_answers_from_the_session_route_over_the_config_default() {
    durable_conversation(true).await;
}

#[cfg(unix)]
async fn durable_conversation(override_default: bool) {
    use newt_core::agentic::flock::MemberAuthority;
    use tokio::io::AsyncWriteExt as _;
    let server = MockServer::start().await;
    let session = MockServer::start().await;
    for peer in [&server, &session] {
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(CountUserTurns)
            .mount(peer)
            .await;
    }
    let root = common::isolated_root();
    let workspace = root.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let config = root.path().join("config.toml");
    std::fs::write(
        &config,
        format!(
            "default_backend = \"fixture\"\n[[backends]]\nname = \"fixture\"\nendpoint = \"{}\"\nmodel = \"fixture\"\nkind = \"openai\"\n",
            server.uri()
        ),
    )
    .unwrap();
    let (name, endpoint, model) = if override_default {
        ("cli", session.uri(), "live-model")
    } else {
        ("fixture", server.uri(), "fixture")
    };
    let authority = MemberAuthority {
        caveats: newt_core::Caveats::top(),
        tools: vec![],
        destination: newt_core::agentic::shepherd::member_destination_id(
            name,
            &endpoint,
            Some(model),
        ),
        route: newt_core::config::BackendOverride {
            name: Some(name.into()),
            endpoint: override_default.then_some(endpoint),
            model: Some(model.into()),
            kind: Some(newt_core::BackendKind::Openai),
            ..Default::default()
        },
    };
    let message = root.path().join("message");
    let events = root.path().join("trace");
    std::fs::write(
        root.path().join("caveats.json"),
        serde_json::to_vec(&authority.caveats).unwrap(),
    )
    .unwrap();
    std::fs::write(&message, "").unwrap();
    let program = assert_cmd::cargo::cargo_bin("newt");
    let mut command = tokio::process::Command::new(program);
    common::isolate(command.as_std_mut(), root.path());
    command.arg("--config").arg(&config);
    newt_cli::shepherd_host::FlockHost::configure_child(
        &mut command,
        &workspace,
        root.path(),
        &authority,
    );
    let mut child = command
        .stderr(std::process::Stdio::inherit())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    for (n, text) in ["first", "second"].into_iter().enumerate() {
        std::fs::write(&message, text).unwrap();
        stdin.write_all(b"\n").await.unwrap();
        stdin.flush().await.unwrap();
        // A hang guard, not a measurement: the answer is what is waited for.
        let mut waited = 0;
        while answers(&events).len() <= n {
            assert_eq!(
                child.try_wait().unwrap(),
                None,
                "member exited before answering"
            );
            assert!(waited < 1200, "no answer to message {n}");
            waited += 1;
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }
    // The harness's own preamble counts as a user message, so only the step
    // between the two answers is the claim: the second turn carried the first.
    let seen: Vec<usize> = answers(&events)
        .iter()
        .map(|a| a.trim_start_matches("seen ").parse().unwrap())
        .collect();
    assert_eq!(seen[1], seen[0] + 1);
    drop(stdin);
    // EOF asks the shepherded child to stop after its last answer.
    assert!(child.wait().await.unwrap().code().is_some());
    if override_default {
        let requests = session.received_requests().await.unwrap();
        assert_eq!(
            requests.len(),
            2,
            "both turns must reach the session endpoint"
        );
        for request in requests {
            assert_eq!(
                request.body_json::<serde_json::Value>().unwrap()["model"],
                "live-model"
            );
        }
        assert!(server.received_requests().await.unwrap().is_empty());
    }
}

/// First asks to write `target`, then, once it has the tool's result, says so.
#[cfg(unix)]
struct WriteThenSay {
    target: std::path::PathBuf,
}

#[cfg(unix)]
impl Respond for WriteThenSay {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
        let has_result = body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["role"] == "tool");
        let frames = if has_result {
            vec![
                serde_json::json!({"choices": [{"delta": {"content": "wrote it"}, "finish_reason": "stop"}]}).to_string(),
            ]
        } else {
            let args = serde_json::json!({"path": self.target, "content": "x"}).to_string();
            vec![
                serde_json::json!({"choices": [{"delta": {"tool_calls": [{"index": 0, "id": "call_1", "type": "function", "function": {"name": "write_file", "arguments": args}}]}}]}).to_string(),
                r#"{"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#.to_string(),
            ]
        };
        let sse: String = frames
            .iter()
            .chain(std::iter::once(&"[DONE]".to_string()))
            .map(|f| format!("data: {f}\n\n"))
            .collect();
        ResponseTemplate::new(200).set_body_raw(sse.into_bytes(), "text/event-stream")
    }
}

/// Real fence tier: a durable member asked to write at `target` (relative to
/// the workspace or absolute) answers, and the file is there or not.
#[cfg(unix)]
async fn write_through_a_durable_member(inside: bool) -> bool {
    use std::io::Write as _;
    let root = common::isolated_root();
    let workspace = root.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    // The isolated root is the child's temp dir, which its fence admits, so
    // "outside" is a directory the fence names nowhere.
    let elsewhere = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
    let target = if inside {
        workspace.join("inside.txt")
    } else {
        elsewhere.path().join("outside.txt")
    };
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(WriteThenSay {
            target: target.clone(),
        })
        .mount(&server)
        .await;
    let config = root.path().join("config.toml");
    std::fs::write(
        &config,
        format!(
            "default_backend = \"fixture\"\n[[backends]]\nname = \"fixture\"\nendpoint = \"{}\"\nmodel = \"fixture\"\nkind = \"openai\"\n",
            server.uri()
        ),
    )
    .unwrap();
    let message = workspace.join("message.md");
    let events = root.path().join("events.jsonl");
    std::fs::write(&message, "").unwrap();
    let mut command = std::process::Command::new(assert_cmd::cargo::cargo_bin("newt"));
    common::isolate(&mut command, root.path());
    let mut child = command
        .arg("--config")
        .arg(&config)
        .args([
            "headless",
            "--confined",
            "--member",
            "--member-durable",
            "--cwd",
        ])
        .arg(&workspace)
        .arg("--instruction-file")
        .arg(&message)
        .arg("--events")
        .arg(&events)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    std::fs::write(&message, "write the file").unwrap();
    stdin.write_all(b"\n").unwrap();
    stdin.flush().unwrap();
    let mut waited = 0;
    while answers(&events).is_empty() {
        assert!(waited < 1200, "no answer");
        waited += 1;
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    drop(stdin);
    let _ = child.wait();
    target.exists()
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_durable_member_writes_inside_its_grant() {
    assert!(
        write_through_a_durable_member(true).await,
        "the control write must land"
    );
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_durable_member_cannot_write_outside_its_grant() {
    assert!(!write_through_a_durable_member(false).await);
}

/// A durable member only ever runs on the confined lane. Without the check,
/// `--member-durable --unsafe-host-exec` would start a long-lived member with
/// full host access; it must refuse before any turn begins.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_durable_member_off_the_confined_lane_is_refused_and_starts_no_turn() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(CountUserTurns)
        .mount(&server)
        .await;
    let root = common::isolated_root();
    let workspace = root.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let config = root.path().join("config.toml");
    std::fs::write(
        &config,
        format!(
            "default_backend = \"fixture\"\n[[backends]]\nname = \"fixture\"\nendpoint = \"{}\"\nmodel = \"fixture\"\nkind = \"openai\"\n",
            server.uri()
        ),
    )
    .unwrap();
    let message = workspace.join("message.md");
    std::fs::write(&message, "do something").unwrap();
    let events = root.path().join("events.jsonl");
    let mut command = std::process::Command::new(assert_cmd::cargo::cargo_bin("newt"));
    common::isolate(&mut command, root.path());
    let out = command
        .arg("--config")
        .arg(&config)
        .args([
            "headless",
            "--unsafe-host-exec",
            "--member",
            "--member-durable",
            "--cwd",
        ])
        .arg(&workspace)
        .arg("--instruction-file")
        .arg(&message)
        .arg("--events")
        .arg(&events)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{stderr}");
    assert!(
        stderr.contains("--member-durable requires a confined member"),
        "{stderr}"
    );
    assert!(
        server.received_requests().await.unwrap().is_empty(),
        "no turn may start"
    );
    assert!(answers(&events).is_empty());
}
