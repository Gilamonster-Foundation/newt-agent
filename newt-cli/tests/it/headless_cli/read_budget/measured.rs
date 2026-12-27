//! #1761. Real request admission after calibration or an exact input count.
use super::*;

/// #1761. A very dense page can fit the local estimate and fail the
/// provider's actual count. Retry from the same authorized source and
/// admit only the shorter page, with a usable continuation.
#[tokio::test(flavor = "multi_thread")]
async fn an_exact_count_overflow_retries_the_read_before_dispatch() {
    let peer = MockServer::start().await;
    let lengths = Arc::new(Mutex::new(Vec::<usize>::new()));
    let probes = lengths.clone();
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions/input_tokens"))
        .respond_with(move |request: &Request| {
            let request: Value = serde_json::from_slice(&request.body).unwrap();
            let page = request["messages"]
                .as_array()
                .unwrap()
                .iter()
                .rev()
                .find(|m| m["role"] == "tool")
                .and_then(|m| m["content"].as_str())
                .unwrap_or("");
            probes.lock().unwrap().push(page.len());
            // Reproduce a dense MIME page measured at 27,401 tokens
            // against the declared 32K window's 26,214-token input limit.
            let tokens = if page.len() > 20_000 {
                27_401
            } else {
                7_000 + page.len() / 2
            };
            ResponseTemplate::new(200).set_body_json(json!({"input_tokens":tokens}))
        })
        .mount(&peer)
        .await;
    let pages = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen = pages.clone();
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(move |request: &Request| {
            let request: Value = serde_json::from_slice(&request.body).unwrap();
            if let Some(page) = request["messages"]
                .as_array()
                .unwrap()
                .iter()
                .rev()
                .find(|m| m["role"] == "tool")
                .and_then(|m| m["content"].as_str())
            {
                seen.lock().unwrap().push(page.to_owned());
                return ResponseTemplate::new(200).set_body_json(json!({"choices":[{
                    "message":{"role":"assistant","content":"done"},"finish_reason":"stop"
                }]}));
            }
            call("read_file", json!({"path":"document.html"}), 1)
        })
        .mount(&peer)
        .await;
    let mut cmd = fixture_at(&peer, "32768");
    let source = "0123456789abcdef\n".repeat(2500);
    std::fs::write(cmd.home().join("workspace/document.html"), &source).unwrap();
    cmd.assert().success();
    let counts = lengths.lock().unwrap();
    assert!(counts.iter().any(|&n| n > 20_000), "{counts:?}");
    let seen = pages.lock().unwrap();
    assert_eq!(seen.len(), 1);
    let page = &seen[0];
    assert!(page.len() <= 20_000 && page.contains("call read_file with offset="));
    assert_eq!(counts.last(), Some(&page.len()));
    let prefix = page.split_once("\n\n[").unwrap().0;
    assert!(!prefix.is_empty() && source.starts_with(prefix));
}

/// #1761. On the third read-only round a long optional reminder alone
/// could put a one-line file count over a declared 4K input window.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_read_only_reminder_cannot_end_a_fitting_turn() {
    let peer = MockServer::start().await;
    let requests = Arc::new(Mutex::new(Vec::<Value>::new()));
    let captured = requests.clone();
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(move |request: &Request| {
            let mut sent = captured.lock().unwrap();
            sent.push(serde_json::from_slice(&request.body).unwrap());
            let n = sent.len();
            let (name, args) = match n {
                1 => ("run_command", json!({"command":"wc -c document.html"})),
                2 => ("read_file", json!({"path":"document.html","limit":75})),
                3 => ("run_command", json!({"command":"wc -l document.html"})),
                _ => {
                    return ResponseTemplate::new(200).set_body_json(json!({"choices":[{
                        "message":{"role":"assistant","content":"done"},"finish_reason":"stop"
                    }]}))
                }
            };
            let prompt = [1669, 1815, 2865][n - 1];
            let usage = json!({"prompt_tokens":prompt,"completion_tokens":50});
            let tool = json!({
                "id":format!("call_{n}"),"type":"function",
                "function":{"name":name,"arguments":args.to_string()}
            });
            ResponseTemplate::new(200).set_body_json(json!({
                "usage":usage,
                "choices":[{
                    "message":{"role":"assistant","content":"","tool_calls":[tool]},
                    "finish_reason":"tool_calls"
                }]
            }))
        })
        .mount(&peer)
        .await;
    let mut cmd = fixture(&peer);
    cmd.assert().success();
    let sent = requests.lock().unwrap();
    assert_eq!(sent.len(), 4);
    assert!(sent[3]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m["tool_call_id"] == "call_3" && m["content"].as_str().unwrap().contains("332")));
}
