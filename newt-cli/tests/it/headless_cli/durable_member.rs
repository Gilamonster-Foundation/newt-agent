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
        let frame = serde_json::json!({"choices": [{"delta": {"content": text}, "finish_reason": "stop"}]});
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
    use std::io::Write as _;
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
    let events = root.path().join("events.jsonl");
    std::fs::write(&message, "").unwrap();
    let program = assert_cmd::cargo::cargo_bin("newt");
    let mut command = std::process::Command::new(program);
    common::isolate(&mut command, root.path());
    command
        .arg("--config")
        .arg(&config)
        .args(["headless", "--confined", "--member", "--member-durable", "--cwd"])
        .arg(&workspace)
        .arg("--instruction-file")
        .arg(&message)
        .arg("--events")
        .arg(&events);
    let mut child = command
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    for (n, text) in ["first", "second"].into_iter().enumerate() {
        std::fs::write(&message, text).unwrap();
        stdin.write_all(b"\n").unwrap();
        stdin.flush().unwrap();
        // A hang guard, not a measurement: the answer is what is waited for.
        let mut waited = 0;
        while answers(&events).len() <= n {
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
    assert!(child.wait().is_ok());
}
