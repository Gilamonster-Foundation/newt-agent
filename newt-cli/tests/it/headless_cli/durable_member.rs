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

/// The raw `member_end` records in `events`, in order.
#[cfg(unix)]
fn member_ends(events: &std::path::Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(events)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|v| v["kind"] == "member_end")
        .collect()
}

/// Answers the first request with HTTP 500, then every later one with
/// `CountUserTurns`. A durable member must record the failed turn and stay up.
#[cfg(unix)]
struct FailFirstThenCountUserTurns(std::sync::Arc<std::sync::atomic::AtomicUsize>);

#[cfg(unix)]
impl Respond for FailFirstThenCountUserTurns {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        if self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
            return ResponseTemplate::new(500);
        }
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

/// Fails without `--member-durable`: a plain member runs its one objective
/// and exits, so the second message is never answered and its context never
/// carries the first.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_durable_member_answers_each_message_in_one_context_until_stdin_ends() {
    durable_conversation(false, None).await;
}

/// Grounds the durable argv checks against the real child and records which
/// server and model answered when the session overrides the configured default.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_durable_member_answers_from_the_session_route_over_the_config_default() {
    durable_conversation(true, None).await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
/// #749 / #2955. A durable member gets a new job on every message, but
/// the original run limit still bounds its total model dispatches.
async fn a_durable_member_cannot_refresh_its_call_budget() {
    for limit in [(1, 3), (3, 1)] {
        durable_conversation(false, Some(limit)).await;
    }
}

#[cfg(unix)]
async fn durable_conversation(override_default: bool, limit: Option<(u64, u32)>) {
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
        caveats: newt_core::Caveats {
            max_calls: limit.map_or(newt_core::CountBound::Unlimited, |(n, _)| {
                newt_core::CountBound::AtMost(n)
            }),
            ..newt_core::Caveats::top()
        },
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
    if let Some((_, allowance)) = limit {
        command.arg("--run-allowance").arg(allowance.to_string());
    }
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
    if limit.is_some() {
        drop(stdin);
        assert_eq!(child.wait().await.unwrap().code(), Some(1));
        let replies = answers(&events);
        assert!(replies[0].starts_with("seen "), "{replies:?}");
        assert_eq!(
            member_ends(&events)[1]["end"],
            serde_json::json!(newt_core::TurnEndReason::RunAllowance)
        );
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
        return;
    }
    // The harness's own preamble counts as a user message, so only the step
    // between the two answers is the claim: the second turn carried the first.
    let seen: Vec<usize> = answers(&events)
        .iter()
        .map(|a| a.trim_start_matches("seen ").parse().unwrap())
        .collect();
    assert_eq!(seen[1], seen[0] + 1);
    drop(stdin);
    // EOF asks the shepherded child to stop after its last answer: the `'turns`
    // loop breaks with `ended by its shepherd`, an `Err` outcome, so the run
    // reports a failed turn and exits 1 (see how `run` derives `clean` in
    // headless.rs).
    assert_eq!(child.wait().await.unwrap().code(), Some(1));
    // #2955. Every answer has its own loadout. An unchanged grant and
    // catalog have the same identity. EOF cannot issue a third receipt.
    let receipts: Vec<_> = std::fs::read_to_string(&events)
        .unwrap()
        .lines()
        .filter_map(|s| serde_json::from_str::<serde_json::Value>(s).ok())
        .filter(|e| e["kind"] == "member_loadout")
        .collect();
    assert_eq!(receipts.len(), 2);
    assert!(receipts[0]["loadout"]["id"].is_string());
    assert_eq!(receipts[0], receipts[1]);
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

/// A member whose destination token no longer matches the backend it resolved
/// is refused before any turn starts, and the trace stays empty: the refusal
/// must not leave a half-run behind.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_durable_member_with_a_wrong_destination_is_refused_and_starts_no_turn() {
    use newt_core::agentic::flock::MemberAuthority;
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
    let authority = MemberAuthority {
        caveats: newt_core::Caveats::top(),
        tools: vec![],
        destination: "wrong".into(),
        route: newt_core::config::BackendOverride {
            name: Some("fixture".into()),
            model: Some("fixture".into()),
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
    let mut command = tokio::process::Command::new(assert_cmd::cargo::cargo_bin("newt"));
    common::isolate(command.as_std_mut(), root.path());
    command.arg("--config").arg(&config);
    newt_cli::shepherd_host::FlockHost::configure_child(
        &mut command,
        &workspace,
        root.path(),
        &authority,
    );
    let out = command.output().await.unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{stderr}");
    assert!(
        stderr.contains("changed after it was started; start it again"),
        "{stderr}"
    );
    assert!(
        server.received_requests().await.unwrap().is_empty(),
        "no turn may start"
    );
    assert!(answers(&events).is_empty());
}

/// A backend that declares no `model = ` still runs, on the model the
/// session's adopted route carries: the member never falls back to nothing.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_durable_member_runs_the_adopted_model_of_a_backend_that_declares_none() {
    use newt_core::agentic::flock::MemberAuthority;
    use tokio::io::AsyncWriteExt as _;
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
            "default_backend = \"fixture\"\n[[backends]]\nname = \"fixture\"\nendpoint = \"{}\"\nkind = \"openai\"\n",
            server.uri()
        ),
    )
    .unwrap();
    let authority = MemberAuthority {
        caveats: newt_core::Caveats::top(),
        tools: vec![],
        destination: newt_core::agentic::shepherd::member_destination_id(
            "fixture",
            &server.uri(),
            Some("served"),
        ),
        route: newt_core::config::BackendOverride {
            name: Some("fixture".into()),
            model: Some("served".into()),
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
    let mut command = tokio::process::Command::new(assert_cmd::cargo::cargo_bin("newt"));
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
    std::fs::write(&message, "hello").unwrap();
    stdin.write_all(b"\n").await.unwrap();
    stdin.flush().await.unwrap();
    // A hang guard, not a measurement: the answer is what is waited for.
    let mut waited = 0;
    while answers(&events).is_empty() {
        assert_eq!(
            child.try_wait().unwrap(),
            None,
            "member exited before answering"
        );
        assert!(waited < 1200, "no answer to the one message");
        waited += 1;
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    drop(stdin);
    let _ = child.wait().await;
    let requests = server.received_requests().await.unwrap();
    assert!(!requests.is_empty());
    for request in requests {
        assert_eq!(
            request.body_json::<serde_json::Value>().unwrap()["model"],
            "served",
            "every request must carry the adopted model"
        );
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

/// #3530: even an explicit unsafe request must stop before a member turn
/// starts. The one-shot path used to miss the durable member's check.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_member_off_the_confined_lane_is_refused_and_starts_no_turn() {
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
    for durable in [None, Some("--member-durable")] {
        common::newt_at(root.path())
            .arg("--config")
            .arg(&config)
            .args(["headless", "--unsafe-host-exec", "--member"])
            .args(durable)
            .arg("--cwd")
            .arg(&workspace)
            .arg("--instruction-file")
            .arg(&message)
            .arg("--events")
            .arg(&events)
            .assert()
            .failure()
            .stderr(predicates::str::contains(format!(
                "{} requires a confined member",
                durable.unwrap_or("--member")
            )));
    }
    assert!(
        server.received_requests().await.unwrap().is_empty(),
        "no turn may start"
    );
    assert!(answers(&events).is_empty());
}

/// A durable member that wrote a file must report its write, exactly as the
/// step record does: `write_calls` counted through `is_workspace_write_call`.
/// On main this is 0.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_durable_members_answer_counts_its_writes() {
    use std::io::Write as _;
    let root = common::isolated_root();
    let workspace = root.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let target = workspace.join("inside.txt");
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
    std::fs::write(&message, "write the file").unwrap();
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
    stdin.write_all(b"\n").unwrap();
    stdin.flush().unwrap();
    let mut waited = 0;
    while member_ends(&events).is_empty() {
        assert!(waited < 1200, "no answer");
        waited += 1;
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    drop(stdin);
    let _ = child.wait();
    let ends = member_ends(&events);
    assert_eq!(
        ends[0]["write_calls"].as_u64(),
        Some(1),
        "a durable member's write must be counted: {ends:?}"
    );
}

/// A durable member whose first turn fails (HTTP 500) records a member_end with
/// an error, stays up, and answers the next message.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_durable_member_reports_a_failed_turn_and_answers_the_next() {
    use newt_core::agentic::flock::MemberAuthority;
    use tokio::io::AsyncWriteExt as _;
    let counts = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(FailFirstThenCountUserTurns(std::sync::Arc::clone(&counts)))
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
    let authority = MemberAuthority {
        caveats: newt_core::Caveats::top(),
        tools: vec![],
        destination: newt_core::agentic::shepherd::member_destination_id(
            "fixture",
            &server.uri(),
            Some("fixture"),
        ),
        route: newt_core::config::BackendOverride {
            name: Some("fixture".into()),
            endpoint: Some(server.uri()),
            model: Some("fixture".into()),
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
    // A genuine failed turn: no retry absorbs the 500.
    command.env("NEWT_HTTP_MAX_RETRIES", "0");
    let mut child = command
        .stderr(std::process::Stdio::inherit())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    // First message: the request 500s, so the end is a failed turn.
    std::fs::write(&message, "first").unwrap();
    stdin.write_all(b"\n").await.unwrap();
    stdin.flush().await.unwrap();
    let mut waited = 0;
    while member_ends(&events).is_empty() {
        assert_eq!(
            child.try_wait().unwrap(),
            None,
            "member exited on the failure"
        );
        assert!(waited < 1200, "no failed-turn record");
        waited += 1;
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let first = member_ends(&events);
    assert!(
        first[0].get("error").is_some_and(|e| e.is_string()),
        "the failed turn must record an error: {first:?}"
    );
    assert_eq!(
        child.try_wait().unwrap(),
        None,
        "member exited after the failure"
    );
    // Second message: the member is still alive and answers it.
    std::fs::write(&message, "second").unwrap();
    stdin.write_all(b"\n").await.unwrap();
    stdin.flush().await.unwrap();
    let mut waited = 0;
    while answers(&events).is_empty() {
        assert_eq!(
            child.try_wait().unwrap(),
            None,
            "member exited before answering"
        );
        assert!(waited < 1200, "no answer to the second message");
        waited += 1;
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    drop(stdin);
    let _ = child.wait().await;
}

/// A durable member whose shepherd ends it mid-turn cancels the turn and
/// exits: it does not wait for the backend, and the cancelled turn records no answer of its own.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_durable_member_ended_mid_turn_cancels_the_turn_and_exits() {
    use newt_core::agentic::flock::MemberAuthority;
    use tokio::io::AsyncWriteExt as _;
    let server = MockServer::start().await;
    // A reply that never arrives within the test: the only way out of the
    // turn is the cancel.
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_delay(2 * newt_core::test_guard::HANG_GUARD))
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
    let authority = MemberAuthority {
        caveats: newt_core::Caveats::top(),
        tools: vec![],
        destination: newt_core::agentic::shepherd::member_destination_id(
            "fixture",
            &server.uri(),
            Some("fixture"),
        ),
        route: newt_core::config::BackendOverride {
            name: Some("fixture".into()),
            endpoint: Some(server.uri()),
            model: Some("fixture".into()),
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
    std::fs::write(&message, "hello").unwrap();
    stdin.write_all(b"\n").await.unwrap();
    stdin.flush().await.unwrap();
    // Wait until the backend has received the request, so the turn is
    // genuinely mid-turn when the shepherd ends the member.
    let started = std::time::Instant::now();
    while server.received_requests().await.unwrap().is_empty() {
        assert!(
            started.elapsed() < newt_core::test_guard::HANG_GUARD,
            "the request never reached the backend"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    drop(stdin);
    let status = tokio::time::timeout(newt_core::test_guard::HANG_GUARD, child.wait())
        .await
        .expect("the member did not end mid-turn")
        .unwrap();
    assert_eq!(
        status.code(),
        Some(1),
        "the same code an idle member whose stdin ends exits with"
    );
    let ends = member_ends(&events);
    assert_eq!(ends.len(), 1, "only the run's closing record: {ends:?}");
    assert_eq!(ends[0]["error"], "ended by its shepherd", "{ends:?}");
    assert_eq!(ends[0]["reply"], "", "{ends:?}");
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 11:56 EST | Date: 2026-12-27
