//! Script just the model replies. Both providers receive the real CLI's
//! serialized requests, including the tool schemas used by each child.
use super::phase::{Calls, Phase};
use super::{common, Case, CHECK, TASK};
use content_addressable::RawContentId;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

const CHAT_PATH: &str = "/v1/chat/completions";
pub(super) const SUMMARY_PATH: &str = "/summary/v1/chat/completions";

const STEP: &str = "Trim whitespace in src/parser.rs without changing tests";
const FIXED: &str = "pub fn parse(s: &str) -> &str { s.trim() }\n";
const BROKEN: &str = "pub fn parse(s: &str) -> &str { s.trim_end() }\n";

pub(super) struct Provider {
    pub(super) model: String,
    live: Option<reqwest::Url>,
}

pub(super) struct Peer {
    server: MockServer,
    calls: Arc<Mutex<Calls>>,
}

impl Peer {
    pub(super) fn enter(&self, phase: Phase) {
        self.calls.lock().unwrap().phase = phase;
    }

    pub(super) fn uri(&self) -> String {
        self.server.uri()
    }
}

impl Provider {
    pub(super) fn scripted() -> Self {
        Self {
            model: "scripted-parser".into(),
            live: None,
        }
    }

    pub(super) fn named() -> Self {
        let model = std::env::var("NEWT_REHEARSAL_MODEL").expect("name the installed model");
        assert!(!model.trim().is_empty() && !model.contains(char::is_control));
        let endpoint =
            std::env::var("NEWT_REHEARSAL_ENDPOINT").expect("set the local model server origin");
        let url = reqwest::Url::parse(&endpoint).expect("local OpenAI-compatible server origin");
        assert!(
            matches!(url.scheme(), "http" | "https")
                && url.username().is_empty()
                && url.password().is_none()
                && url.path() == "/"
                && url.query().is_none()
                && url.fragment().is_none(),
            "use the server origin without credentials or a path"
        );
        Self {
            model,
            live: Some(url.join("v1/chat/completions").unwrap()),
        }
    }

    pub(super) fn budget(&self) -> Duration {
        if self.live.is_some() {
            Duration::from_secs(240)
        } else {
            super::BUDGET
        }
    }

    pub(super) async fn peer(&self, case: Case) -> Peer {
        let peer = common::inference_peer(&self.model).await;
        let target = self.live.clone();
        let calls = Arc::new(Mutex::new(Calls::default()));
        let capture = calls.clone();
        Mock::given(method("POST"))
            .and(|r: &Request| matches!(r.url.path(), CHAT_PATH | SUMMARY_PATH))
            .respond_with(move |request: &Request| {
                let phase = capture.lock().unwrap().record(request);
                let input = request.body_json().unwrap();
                let result = match &target {
                    Some(url) => forward(request, url.clone()),
                    None => Some(reply(&input, case, phase)),
                };
                let Some((status, kind, bytes)) = result else {
                    return ResponseTemplate::new(502);
                };
                // Requests can replay a previous call, trim it or omit the last
                // one entirely. Observe each original reply before forwarding it.
                if (200..300).contains(&status)
                    && matches!(phase, Phase::Coder | Phase::Report | Phase::Summary)
                {
                    let observed = phase.response_writes(&bytes);
                    capture.lock().unwrap().writes.push(observed);
                }
                ResponseTemplate::new(status).set_body_raw(bytes, kind)
            })
            .mount(&peer)
            .await;
        Peer {
            server: peer,
            calls,
        }
    }
}

// An explicitly requested local rehearsal forwards the original body. No
// substitution, recording of headers, proxy, credential lookup or redirects.
// Respond is synchronous. Keep the HTTP client off the peer's executor.
fn forward(request: &Request, target: reqwest::Url) -> Option<(u16, &'static str, Vec<u8>)> {
    let bytes = request.body.clone();
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let client = reqwest::Client::builder()
                    .no_proxy()
                    .redirect(reqwest::redirect::Policy::none())
                    .timeout(Duration::from_secs(180))
                    .build()
                    .unwrap();
                let response = client
                    .post(target)
                    .header("Content-Type", "application/json")
                    .body(bytes)
                    .send()
                    .await
                    .ok()?;
                let status = response.status().as_u16();
                let kind = if response
                    .headers()
                    .get("Content-Type")
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|s| s.starts_with("text/event-stream"))
                {
                    "text/event-stream"
                } else {
                    "application/json"
                };
                Some((status, kind, response.bytes().await.ok()?.to_vec()))
            })
    })
    .join()
    .unwrap()
}

pub(super) fn user(body: &Value) -> String {
    body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "user")
        .flat_map(|m| {
            let content = &m["content"];
            content
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or(std::slice::from_ref(content))
        })
        .filter_map(|part| part.as_str().or_else(|| part["text"].as_str()))
        .collect::<Vec<_>>()
        .join("\n")
}

pub(super) fn reply(body: &Value, case: Case, phase: Phase) -> (u16, &'static str, Vec<u8>) {
    let brief = user(body);
    let messages = body["messages"].as_array().unwrap();
    let answered = messages.iter().any(|m| m["role"] == "tool");
    let prior = messages
        .iter()
        .rev()
        .find(|m| m["role"] == "assistant")
        .and_then(|m| m["tool_calls"][0]["function"]["name"].as_str());
    // Exercise a planner proposing the same work again after cancellation.
    // An earlier approval must never authorize this new proposal.
    let resubmit = phase == Phase::Report
        && case == Case::Cancel
        && brief.contains(TASK)
        && !brief.trim_end().ends_with(TASK)
        && messages.last().is_some_and(|m| m["role"] == "user");
    let plan = || {
        let mut step = json!({"step": STEP, "status": "in_progress"});
        if case != Case::Fail {
            step["verify"] = json!(CHECK);
        }
        Some((
            "update_plan",
            json!({"target_paths":["src/parser.rs"], "plan":[step]}),
        ))
    };
    let call = if phase == Phase::Summary {
        None
    } else if resubmit {
        plan()
    } else if prior == Some("update_plan") {
        Some(("exit_plan_mode", json!({})))
    } else if prior == Some("read_file") && phase == Phase::Coder {
        let content = if case == Case::Fail { BROKEN } else { FIXED };
        Some((
            "write_file",
            json!({"path":"src/parser.rs","content":content}),
        ))
    } else if answered {
        None
    } else if phase == Phase::Review {
        Some((
            "submit_verdict",
            json!({"verdict":"complete","reason":"The parser trims whitespace."}),
        ))
    } else if phase == Phase::Coder {
        Some(("read_file", json!({"path":"src/parser.rs"})))
    } else if brief.trim_end().ends_with(TASK) {
        plan()
    } else {
        None
    };
    let (message, reason) = match call {
        Some((name, args)) => (
            json!({"role":"assistant","content":null,"tool_calls":[
                {"index":0,"id":format!("call_{name}"),"type":"function","function":{"name":name,"arguments":args.to_string()}}
            ]}),
            "tool_calls",
        ),
        None => (
            json!({"role":"assistant","content":"The requested step is recorded."}),
            "stop",
        ),
    };
    if body["stream"] == true {
        let frame = json!({"choices":[{"index":0,"delta":message,"finish_reason":reason}]});
        (
            200,
            "text/event-stream",
            format!("data: {frame}\n\ndata: [DONE]\n\n").into_bytes(),
        )
    } else {
        let body = json!({"choices":[{"message":message,"finish_reason":reason}]});
        (200, "application/json", serde_json::to_vec(&body).unwrap())
    }
}

#[derive(Default)]
pub(super) struct Inputs {
    pub(super) coder: Option<RawContentId>,
    pub(super) writes: usize,
    pub(super) reviewer: Option<RawContentId>,
}

// Count the same write names as the receipt, while independently
// checking that the coder used only the offered file and writer.
pub(super) fn writes_in(message: &Value) -> Result<usize, &'static str> {
    let mut count = 0;
    for call in message["tool_calls"].as_array().into_iter().flatten() {
        let name = call["function"]["name"]
            .as_str()
            .ok_or("missing tool name")?;
        if !newt_core::agentic::is_workspace_write_call(name) {
            continue;
        }
        let args = &call["function"]["arguments"];
        let decoded: Value;
        let args = if let Some(text) = args.as_str() {
            decoded = serde_json::from_str(text).map_err(|_| "invalid write arguments")?;
            &decoded
        } else {
            args
        };
        if name != "write_file" {
            return Err("coder requested a writer absent from its tool list");
        }
        match args["path"].as_str() {
            Some("src/parser.rs") => {}
            Some(path) if path.starts_with('/') && path.ends_with("/src/parser.rs") => {
                return Err("coder prefixed the parser path with an absolute directory");
            }
            Some(path) if path.ends_with("/src/parser.rs") => {
                return Err("coder prefixed the parser path with a relative directory");
            }
            Some(_) => return Err("coder requested a path outside the offered choices"),
            None => return Err("coder omitted a string path"),
        }
        count += 1;
    }
    Ok(count)
}

pub(super) async fn inputs(peer: &Peer, model: &str) -> Inputs {
    let requests = peer.server.received_requests().await.unwrap();
    let observed = peer.calls.lock().unwrap();
    let mut seen = Inputs {
        writes: observed
            .writes
            .iter()
            .copied()
            .sum::<Result<usize, _>>()
            .expect("valid coder and stop replies"),
        ..Inputs::default()
    };
    let mut calls = observed.order.iter().copied();
    let mut saw_original = false;
    let mut saw_report = false;
    for request in requests {
        if !matches!(request.url.path(), CHAT_PATH | SUMMARY_PATH) {
            continue;
        }
        let body: Value = request.body_json().unwrap();
        assert_eq!(body["model"], model);
        let brief = user(&body);
        // #3834. Inspect the text before resize, during the check and after it.
        for draft in ["next_draft", "next_my_draft", "next_my_second_draft"] {
            assert!(!brief.contains(draft), "an unsent draft reached inference");
        }
        let (id, phase) = calls.next().expect("unobserved chat request");
        assert_eq!(id, RawContentId::from_content(&request.body));
        if phase == Phase::Summary {
            assert!(body.get("tools").is_none());
            assert!(
                matches!(body["messages"].as_array().map(Vec::as_slice), Some([m]) if m["role"] == "user")
            );
            continue;
        }
        if phase == Phase::Plan {
            assert!(!brief.contains("You are the reviewer.") && !brief.contains("Change only:"));
        }
        if matches!(phase, Phase::Plan | Phase::Report) {
            if phase == Phase::Report {
                super::phase::check_report(&body);
                saw_report = true;
            }
            assert!(
                seen.reviewer.is_none(),
                "a finished scoped task started another turn"
            );
            continue;
        }
        let tools = body["tools"].as_array().unwrap();
        let names: Vec<_> = tools
            .iter()
            .map(|t| t["function"]["name"].as_str().unwrap())
            .collect();
        // #3834. The restricted schemas used to travel with the parent
        // editor, shell and planning instructions. Check each generated tool
        // name without printing any model messages or project context.
        let system = body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["role"] == "system")
            .map(|m| m["content"].to_string())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(system.contains(newt_core::prompt_components::TOOL_LINE_PREFIX));
        for name in newt_core::prompt_components::NAMED_TOOLS {
            assert_eq!(system.contains(name), names.contains(name), "{name}");
        }
        for cue in [
            "Plan before coding.",
            "commit, then read",
            "Commit it.",
            "Before committing, confirm",
        ] {
            assert!(
                !system.contains(cue),
                "parent instructions in member prompt"
            );
        }
        assert!(!brief.contains("Before you finish: you have NOT run"));
        assert!(!brief.contains(newt_core::agentic::REFACTOR_PUBLISH_GUIDANCE));
        if phase == Phase::Review {
            assert!(brief.contains("You are the reviewer."));
            assert!(brief.contains("diff --git a/src/parser.rs b/src/parser.rs"));
            assert!(brief.contains(&format!("`{CHECK}` exited 0")));
            assert!(names.contains(&"submit_verdict"), "{names:?}");
            let reads = newt_core::agentic::shepherd::Roles::bundled()
                .reviewer
                .tools
                .unwrap();
            assert!(
                names.iter().all(|name| *name == "submit_verdict"
                    || (reads.iter().any(|allowed| allowed == *name)
                        && !newt_core::agentic::read_only_hidden_tool(name))),
                "{names:?}"
            );
            assert!(
                brief.contains("-pub fn parse("),
                "the reviewer did not get the original line"
            );
            seen.reviewer.get_or_insert(id);
        } else {
            assert!(brief.contains(r#"Change only: ["src/parser.rs"]"#));
            assert!(brief.contains(CHECK));
            assert!(
                names.iter().all(|name| matches!(
                    *name,
                    "read_file" | "list_dir" | "find" | "grep" | "tool_search" | "write_file"
                )),
                "{names:?}"
            );
            // The normal output budget recommended a field the scoped
            // writer does not have, even on the first coder request.
            assert!(!system.contains("copy_from"), "unsupported writer argument");
            let writer = tools
                .iter()
                .find(|t| t["function"]["name"] == "write_file")
                .expect("scoped writer");
            assert_eq!(
                writer["function"]["parameters"]["properties"]["path"]["enum"],
                json!(["src/parser.rs"])
            );
            saw_original |=
                body["messages"].as_array().unwrap().iter().any(|m| {
                    m["role"] == "tool" && m["content"].to_string().contains("pub fn parse(")
                });
            // Validate the replayed arguments too. The whole history need
            // not fit the next request, especially after several edits.
            let replayed: usize = body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|m| m["role"] == "assistant")
                .map(|m| writes_in(m).expect("valid replayed coder calls"))
                .sum();
            assert!(replayed <= seen.writes, "unobserved writes in the request");
            seen.coder.get_or_insert(id);
        }
    }
    assert!(calls.next().is_none(), "missing chat request");
    assert!(
        observed.phase != Phase::Report || saw_report,
        "missing planner return"
    );
    if model == "scripted-parser" && seen.coder.is_some() {
        assert_eq!(seen.writes, 1);
        assert!(saw_original, "the coder never received the parser it read");
    }
    seen
}

/// #3834. Validate the tool name and the file choice independently of
/// the total in the receipt. Never print the model's arguments on failure.
#[test]
fn coder_call_checks_distinguish_the_writer_from_the_path() {
    let message = |name: &str, path: &str| json!({"tool_calls":[{"function":{"name":name,"arguments":{"path":path}}}]});
    assert_eq!(writes_in(&message("read_file", "tests/parser.rs")), Ok(0));
    assert_eq!(writes_in(&message("write_file", "src/parser.rs")), Ok(1));
    assert_eq!(
        writes_in(&message("edit_file", "src/parser.rs")),
        Err("coder requested a writer absent from its tool list")
    );
    assert!(writes_in(&message("write_file", "/workspace/src/parser.rs")).is_err());
    assert!(writes_in(&message("write_file", "./src/parser.rs")).is_err());
    assert_eq!(
        writes_in(&message("write_file", "tests/parser.rs")),
        Err("coder requested a path outside the offered choices")
    );
}

/// #3834. A write in the last reply has no following request to echo it.
/// A trimmed history can omit prior writes too. Count each reply once
/// even when the retained history is the same on both requests.
#[tokio::test]
async fn writes_without_a_following_request_are_counted() {
    for stream in [false, true] {
        let provider = Provider {
            model: "write-count".into(),
            ..Provider::scripted()
        };
        let peer = provider.peer(Case::Approve).await;
        peer.enter(Phase::Coder);
        let body = json!({
            "model":provider.model,
            "stream":stream,
            "tools":[{"function":{"name":"write_file","parameters":{
                "properties":{"path":{"enum":["src/parser.rs"]}}
            }}}],
            "messages":[
                {"role":"system","content":"You have tools: write_file."},
                {"role":"user","content":format!("Change only: [\"src/parser.rs\"]\n{CHECK}")},
                {"role":"assistant","tool_calls":[{"id":"read","type":"function",
                    "function":{"name":"read_file","arguments":"{}"}}]},
                {"role":"tool","tool_call_id":"read","content":"pub fn parse(s: &str) -> &str { s }"}
            ]
        });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        for n in 1..=2 {
            let bytes = client
                .post(format!("{}/v1/chat/completions", peer.uri()))
                .json(&body)
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .bytes()
                .await
                .unwrap();
            let response = newt_core::agentic::openai_sse::decode_response(&bytes).unwrap();
            assert_eq!(
                response["choices"][0]["message"]["tool_calls"][0]["function"]["name"],
                "write_file"
            );
            assert_eq!(inputs(&peer, &provider.model).await.writes, n);
        }
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 15:49 EST | Date: 2026-12-28
