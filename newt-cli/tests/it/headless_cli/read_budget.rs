//! Rehearse small-window paging through the real headless command (#1761).
use super::*;
use serde_json::{json, Value};

#[path = "read_budget/measured.rs"]
mod measured;

fn fixture(peer: &MockServer) -> common::Newt {
    fixture_at(peer, "4096")
}

fn fixture_at(peer: &MockServer, window: &str) -> common::Newt {
    fixture_in(peer, window, "workspace")
}

fn fixture_in(peer: &MockServer, window: &str, dir: &str) -> common::Newt {
    let mut cmd = common::newt();
    let cmd_home = cmd.home().to_owned();
    let workspace = cmd_home.join(dir);
    std::fs::create_dir(&workspace).unwrap();
    let html = format!(
        "<h1>Start</h1>\n{}<h2>End</h2>\n",
        "<!-- document comment -->\n".repeat(330)
    );
    std::fs::write(workspace.join("document.html"), html).unwrap();
    let task = cmd.home().join("task.md");
    std::fs::write(&task, "Convert document.html to Markdown in answer.md.").unwrap();
    let config = cmd.config_dir().join("config.toml");
    std::fs::write(&config, format!(
        "default_backend='fixture'\n[[backends]]\nname='fixture'\nendpoint='{}'\nkind='openai'\nmodel='fixture'\napi='chat_completions'\n",
        peer.uri()
    )).unwrap();
    cmd.arg("--config")
        .arg(config)
        .args(["headless", "--cwd"])
        .arg(&workspace)
        .arg("--instruction-file")
        .arg(task)
        .arg("--events")
        .arg(cmd_home.join("events.jsonl"))
        .args([
            "--confined",
            "--ephemeral",
            "--hermetic",
            "--context-window",
            window,
            "--max-rounds",
            "30",
        ]);
    cmd
}

fn call(name: &str, args: Value, id: usize) -> ResponseTemplate {
    call_with_note(name, args, id, None)
}

fn call_with_note(name: &str, args: Value, id: usize, note: Option<String>) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({"choices":[{
        "message":{"role":"assistant","content":note,"tool_calls":[{
            "id":format!("call_{id}"),"type":"function",
            "function":{"name":name,"arguments":args.to_string()}
        }]},"finish_reason":"tool_calls"
    }]}))
}

/// Follow the continuation the model actually saw. Only write the conversion
/// if both headings reached the peer, even if compaction removed earlier pages.
#[tokio::test(flavor = "multi_thread")]
async fn a_small_declared_window_pages_and_delivers_the_document() {
    let peer = MockServer::start().await;
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let pages = seen.clone();
    let discovery = Arc::new(Mutex::new(false));
    let offered = discovery.clone();
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(move |request: &Request| {
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            let result = body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .rev()
                .find(|m| m["role"] == "tool")
                .and_then(|m| m["content"].as_str());
            let mut pages = pages.lock().unwrap();
            *offered.lock().unwrap() |= body["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|def| def["function"]["name"] == "tool_search");
            let Some(page) = result else {
                return call("read_file", json!({"path":"document.html"}), 0);
            };
            if !page.starts_with("wrote answer.md") {
                pages.push(page.to_string());
                if let Some((_, tail)) = page.rsplit_once("call read_file with offset=") {
                    let offset = tail.split_once(' ').unwrap().0.parse::<usize>().unwrap();
                    return call(
                        "read_file",
                        json!({"path":"document.html","offset":offset}),
                        pages.len(),
                    );
                }
                if page.contains("<h2>End</h2>") && pages[0].contains("<h1>Start</h1>") {
                    return call(
                        "write_file",
                        json!({"path":"answer.md","content":"# Start\n\n## End\n"}),
                        pages.len(),
                    );
                }
            }
            ResponseTemplate::new(200).set_body_json(json!({"choices":[{
                "message":{"role":"assistant","content":"done"},"finish_reason":"stop"
            }]}))
        })
        .mount(&peer)
        .await;
    let mut cmd = fixture(&peer);
    let workspace = cmd.home().join("workspace");
    cmd.assert().success();
    assert!(
        *discovery.lock().unwrap(),
        "deferred tools must be discoverable"
    );
    let pages = seen.lock().unwrap();
    assert!(pages.len() >= 2, "expected more than one read: {pages:?}");
    assert_eq!(
        std::fs::read_to_string(workspace.join("answer.md")).unwrap(),
        "# Start\n\n## End\n"
    );
}

/// #1761. Adding a temporary spill store at every window size shortened
/// a 23 KB read to 15,489 characters even at 32K. A full page fits here.
#[tokio::test(flavor = "multi_thread")]
async fn a_large_window_preserves_the_default_read_size() {
    let peer = MockServer::start().await;
    let pages = Arc::new(Mutex::new(Vec::<String>::new()));
    let sent = pages.clone();
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(move |request: &Request| {
            let request: Value = serde_json::from_slice(&request.body).unwrap();
            let last = request["messages"].as_array().unwrap().last().unwrap();
            if last["role"] != "tool" {
                return call("read_file", json!({"path":"document.html"}), 1);
            }
            sent.lock()
                .unwrap()
                .push(last["content"].as_str().unwrap().to_owned());
            ResponseTemplate::new(200).set_body_json(json!({"choices":[{
                "message":{"role":"assistant","content":"done"},"finish_reason":"stop"
            }]}))
        })
        .mount(&peer)
        .await;
    let mut cmd = fixture_at(&peer, "32768");
    let content = format!(
        "<h1>Start</h1>\n{}<h2>End</h2>\n",
        "<!-- document comment -->\n".repeat(890)
    );
    std::fs::write(cmd.home().join("workspace/document.html"), &content).unwrap();
    cmd.assert().success();
    let pages = pages.lock().unwrap();
    assert_eq!(pages.len(), 1);
    assert!(pages[0].contains("<h2>End</h2>"));
    assert!(!pages[0].contains("call read_file with offset="));
}

/// #1761. Keep the active request and output guidance. A workspace with no
/// observed facts should not pay for an empty report and its untrusted wrapper.
#[tokio::test(flavor = "multi_thread")]
async fn a_large_write_can_return_without_an_empty_observation_report() {
    let peer = MockServer::start().await;
    let body = "abc ".repeat(1_430);
    let expected = body.clone();
    let contexts = Arc::new(Mutex::new(Vec::new()));
    let sent = contexts.clone();
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(move |request: &Request| {
            let request: Value = serde_json::from_slice(&request.body).unwrap();
            let mut contexts = sent.lock().unwrap();
            contexts.push((
                request["messages"][0]["content"]
                    .as_str()
                    .unwrap()
                    .to_owned(),
                request["max_tokens"].as_u64().unwrap(),
            ));
            if contexts.len() == 1 {
                return call("write_file", json!({"path":"answer.md", "content":body}), 1);
            }
            ResponseTemplate::new(200).set_body_json(json!({"choices":[{
                "message":{"role":"assistant","content":"done"},"finish_reason":"stop"
            }]}))
        })
        .mount(&peer)
        .await;
    let mut cmd = fixture(&peer);
    let answer = cmd.home().join("workspace/answer.md");
    cmd.assert().success();
    assert_eq!(std::fs::read_to_string(answer).unwrap(), expected);
    let contexts = contexts.lock().unwrap();
    assert_eq!(contexts.len(), 2);
    for (system, cap) in contexts.iter() {
        assert!(system.contains("NEWT ACTIVE PROMPT"));
        // The previous 4K request advised 16,384 tokens but sent only 820.
        assert!(system.contains(&format!("Per-reply output budget: {cap} tokens")));
        assert!(!system.contains("No check observation available"));
    }
}

/// #1761. A three-message tail pulled an older read and its call into the
/// last exchange. The write fits if that optional pair goes into the summary.
#[tokio::test(flavor = "multi_thread")]
async fn the_last_exchange_fits_without_the_previous_read() {
    replay_last_exchange(1_580).await;
}

/// #1761. On a long workspace path the previous read still crowded out
/// the original 6,520-byte write via the copy in the system prompt.
#[tokio::test(flavor = "multi_thread")]
async fn the_read_pin_yields_to_a_write_that_fits_with_a_reread_hint() {
    let next = replay_last_exchange(1_630).await;
    assert!(next.iter().any(|m| m["content"]
        .as_str()
        .is_some_and(|s| s.contains("RE-READ") && s.contains("document.html"))));
    assert!(!next.iter().any(|m| m["content"]
        .as_str()
        .is_some_and(|s| s.contains("<h1>Start</h1>"))));
}

async fn replay_last_exchange(repeats: usize) -> Vec<Value> {
    let peer = MockServer::start().await;
    let payload = "abc ".repeat(repeats);
    let expected = payload.clone();
    let requests = Arc::new(Mutex::new(Vec::<Value>::new()));
    let captured = requests.clone();
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(move |request: &Request| {
            let mut sent = captured.lock().unwrap();
            sent.push(serde_json::from_slice(&request.body).unwrap());
            match sent.len() {
                1 => call_with_note(
                    "read_file",
                    json!({"path":"document.html","limit":6}),
                    1,
                    Some("early progress. ".repeat(64)),
                ),
                2 => call(
                    "write_file",
                    json!({"path":"answer.md", "content":payload}),
                    2,
                ),
                _ => ResponseTemplate::new(200).set_body_json(json!({"choices":[{
                    "message":{"role":"assistant","content":"done"},"finish_reason":"stop"
                }]})),
            }
        })
        .mount(&peer)
        .await;
    // The workspace path is charged to the 4K window. Windows temp paths are
    // longer than Linux ones and pushed this request over, so use a long one
    // everywhere.
    let dir = "w".repeat(80);
    let mut cmd = fixture_in(&peer, "4096", &dir);
    let answer = cmd.home().join(dir).join("answer.md");
    cmd.assert().success();
    assert_eq!(std::fs::read_to_string(answer).unwrap(), expected);
    let sent = requests.lock().unwrap();
    assert_eq!(sent.len(), 3);
    let next = sent[2]["messages"].as_array().unwrap();
    assert!(next.iter().any(|m| m["role"] == "user"
        && m["content"] == "Convert document.html to Markdown in answer.md."));
    assert!(!next.iter().any(|m| m["tool_call_id"] == "call_1"));
    let write = next
        .iter()
        .find(|m| m["tool_calls"][0]["id"] == "call_2")
        .expect("the last write call must remain paired with its result");
    let arguments = write["tool_calls"][0]["function"]["arguments"]
        .as_str()
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(arguments).unwrap()["content"],
        expected
    );
    assert!(next.iter().any(|m| m["tool_call_id"] == "call_2"));
    next.clone()
}

/// #1761. An oversized non-pageable command output following a completed write
/// must report the input limit and leave the file intact. Never replay the command.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn over_budget_after_a_write_keeps_the_file_and_reports_the_stop() {
    let peer = MockServer::start().await;
    let calls = Arc::new(Mutex::new(0));
    let count = calls.clone();
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(move |_: &Request| {
            let mut sent = count.lock().unwrap();
            *sent += 1;
            match *sent {
                1 => call(
                    "write_file",
                    json!({"path":"answer.md","content":"partial\n"}),
                    1,
                ),
                2 => call(
                    "run_command",
                    json!({"command":"head -c 30000 document.html"}),
                    2,
                ),
                _ => ResponseTemplate::new(200).set_body_json(json!({"choices":[{
                    "message":{"role":"assistant","content":"done"},"finish_reason":"stop"
                }]})),
            }
        })
        .mount(&peer)
        .await;
    let mut cmd = fixture(&peer);
    let workspace = cmd.home().join("workspace");
    // No read_file means a spill would not be retrievable. Keep this explicit
    // operator policy, and report the stop rather than handing back a bad link.
    std::fs::OpenOptions::new()
        .append(true)
        .open(cmd.config_dir().join("config.toml"))
        .and_then(|mut f| {
            std::io::Write::write_all(&mut f,
        b"[prompt]\npreset='pi'\n[tool_exposure]\nallow_list=['write_file','run_command']\n")
        })
        .unwrap();
    let events = cmd.home().join("events.jsonl");
    std::fs::write(
        workspace.join("document.html"),
        "<p>Text here</p>\n".repeat(960),
    )
    .unwrap();
    let result = cmd.assert();
    assert_eq!(*calls.lock().unwrap(), 2);
    assert_eq!(
        std::fs::read_to_string(workspace.join("answer.md")).unwrap(),
        "partial\n"
    );
    assert_eq!(contract_from(&events)["outcome"], "context_exceeded");
    result
        .failure()
        .stdout(predicates::str::contains("input budget"))
        .stdout(predicates::str::contains("already written"));
}

/// #1761. The model used head when paging HTML. Give it the retained output
/// through read_file instead of running head again or dropping the turn.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn oversized_shell_output_is_retrievable_through_read_file() {
    let peer = MockServer::start().await;
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let captured = seen.clone();
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(move |request: &Request| {
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            let last = body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .rev()
                .find(|m| m["role"] == "tool")
                .and_then(|m| m["content"].as_str());
            let Some(text) = last else {
                return call(
                    "run_command",
                    json!({"command":"head -c 30000 document.html"}),
                    1,
                );
            };
            let mut results = captured.lock().unwrap();
            results.push(text.to_owned());
            if results.len() == 1 {
                if let Some((_, cid)) = text.split_once("spill:") {
                    let cid: String = cid
                        .chars()
                        .take_while(|c| c.is_ascii_alphanumeric())
                        .collect();
                    return call(
                        "read_file",
                        json!({"path":format!("spill:{cid}"),"offset":332}),
                        2,
                    );
                }
            }
            ResponseTemplate::new(200).set_body_json(json!({"choices":[{
                "message":{"role":"assistant","content":"done"},"finish_reason":"stop"
            }]}))
        })
        .mount(&peer)
        .await;
    let mut cmd = fixture(&peer);
    cmd.assert().success();
    let results = seen.lock().unwrap();
    assert_eq!(results.len(), 2, "{results:?}");
    assert!(results[0].contains("spill:"));
    assert!(results[1].contains("<h2>End</h2>"), "{:?}", results[1]);
}

/// #1761. An operator-selected full catalog still gets a startup diagnostic
/// and a preflight refusal if the first dispatch cannot fit. It is not a run.
#[tokio::test(flavor = "multi_thread")]
async fn explicit_full_catalog_preserves_the_preflight_refusal() {
    let peer = MockServer::start().await;
    let mut cmd = fixture(&peer);
    let config = cmd.config_dir().join("config.toml");
    std::fs::OpenOptions::new()
        .append(true)
        .open(&config)
        .and_then(|mut f| std::io::Write::write_all(&mut f, b"[tool_exposure]\nprofile='full'\n"))
        .unwrap();
    let before = std::fs::read(&config).unwrap();
    cmd.assert().failure().stderr(predicates::str::contains(
        "Keeping the configured prompt and tools",
    ));
    assert_eq!(
        contract_from(&cmd.home().join("events.jsonl"))["outcome"],
        "harness_error"
    );
    assert_eq!(std::fs::read(config).unwrap(), before);
    assert!(!peer
        .received_requests()
        .await
        .unwrap()
        .iter()
        .any(|request| request.url.path() == "/v1/chat/completions"));
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 23:20 EST | Date: 2026-12-26
