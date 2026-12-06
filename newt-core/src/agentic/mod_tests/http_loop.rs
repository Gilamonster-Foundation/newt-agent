use super::*;
use crate::{BackendKind, MemMessage};
use newt_policy::caveats::Caveats;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

fn msgs() -> Vec<MemMessage> {
    vec![
        MemMessage::system("you are a test"),
        MemMessage::user("do the thing"),
    ]
}

/// The loop tests' workspace: a path that deliberately does NOT exist.
///
/// These tests are about the LOOP — nudges, wire shapes, retries, round caps —
/// not about the self-verify gate, which #1943 arms by default. Under
/// `cargo test` the process's `.` is this crate's own directory, which ships a
/// `Cargo.toml`, so an armed gate correctly detects `cargo test` and adds a
/// round to every one of these tests. Pointing them at a workspace that
/// affords no verification keeps each measuring what it is named for, and
/// removes an ambient-filesystem dependency they never wanted (#514).
///
/// The gate's own wiring is NOT left unproved by this — that would recreate,
/// in the test suite, exactly the dark gate #1943 exists to end. It is proved
/// against a workspace that DOES afford a check, by
/// `an_armed_self_verify_gate_adds_a_round_when_the_workspace_ships_a_check`.
const NO_CHECKS_WORKSPACE: &str = "newt-core-test-workspace-that-does-not-exist";

/// Default-policy wire fixtures must not borrow a sibling's short progress
/// brake. Acquire before async setup and hold across the complete scenario.
/// Tests of explicit initiative settings keep their own guarded configuration.
pub(super) fn default_loop_settings() -> crate::test_guard::GlobalSettingsGuard {
    let guard = crate::test_guard::GlobalSettingsGuard::acquire();
    crate::initiative::set_initiative_config(Default::default());
    guard
}

fn ctx<'a>(server_uri: &'a str, messages: &'a [MemMessage], caveats: &'a Caveats) -> ChatCtx<'a> {
    ChatCtx {
        workspace: NO_CHECKS_WORKSPACE,
        ..crate::test_chat_ctx::chat_ctx(server_uri, messages, caveats)
    }
}

fn body_json(req: &Request) -> serde_json::Value {
    serde_json::from_slice(&req.body).unwrap_or_default()
}

fn is_stream(req: &Request) -> bool {
    body_json(req)["stream"].as_bool().unwrap_or(false)
}

/// #123: an OpenAI-compatible SSE body replaying one already-accepted answer,
/// for the streaming re-issue of the round that ends the turn. A responder
/// serves this WITHOUT advancing its round counter — the re-issue re-asks a
/// question the loop already had answered, so counting it would turn a
/// `rounds` assertion into a request count.
fn sse_replay(text: &str) -> ResponseTemplate {
    let frame =
        serde_json::json!({"choices": [{"delta": {"content": text}, "finish_reason":"stop"}]});
    let body = format!("data: {frame}\n\ndata: [DONE]\n\n");
    ResponseTemplate::new(200).set_body_raw(body.into_bytes(), "text/event-stream")
}

/// The hang guard on a raw-stream test. A reader whose interrupt arm is broken
/// never sees EOF from `serve_stream_parts`, so without a guard the test would
/// hang instead of failing. It is the shared guard, not a budget: the test
/// completes on the stream's own event (EOF, `message_stop`, or the interrupt),
/// and the former 10 s bound was crossed by machine load alone — 16 MiB of
/// loopback padding under a 32-thread nextest run beside a build.
pub(super) const RAW_STREAM_TEST_BOUND: std::time::Duration = crate::test_guard::HANG_GUARD;

/// A raw HTTP/1.1 stream for what wiremock cannot drive: chunk boundaries, and
/// an interrupt that lands inside a stream's read loop rather than its send.
///
/// Each part is written and drained before the next, so it arrives as its own
/// `chunk()`; parts are bytes, so a boundary can fall inside a character. With `interrupt`, the server then writes padding far past the
/// socket buffers (`:` comment lines, which neither the SSE nor the NDJSON
/// reader parses), so the reader is provably inside its chunk loop; only then
/// does it trip the flag, and it holds the connection open with no EOF.
/// Without `interrupt`, the body ends after the last part.
pub(super) async fn serve_stream_parts(
    parts: &[&[u8]],
    interrupt: Option<Arc<AtomicBool>>,
) -> (String, tokio::task::JoinHandle<()>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let parts: Vec<Vec<u8>> = parts.iter().map(|part| part.to_vec()).collect();
    let server = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        sock.set_nodelay(true).unwrap();
        let mut scratch = [0u8; 8192];
        assert!(
            sock.read(&mut scratch).await.unwrap() > 0,
            "the client asked"
        );
        // No Content-Length and no chunked framing: the body runs to close.
        let head =
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
        sock.write_all(head.as_bytes()).await.unwrap();
        for part in parts {
            sock.write_all(&part).await.unwrap();
            sock.flush().await.unwrap();
            for _ in 0..200 {
                tokio::task::yield_now().await;
            }
        }
        let Some(flag) = interrupt else {
            let _ = sock.shutdown().await;
            return;
        };
        let pad = format!(":{}\n", "x".repeat(64 * 1024 - 2));
        for _ in 0..256 {
            // A reader that already returned stops draining; that is its answer.
            if sock.write_all(pad.as_bytes()).await.is_err() {
                return;
            }
        }
        flag.store(true, Ordering::Relaxed);
        std::future::pending::<()>().await;
    });
    (url, server)
}

/// A raw HTTP/1.1 server that never answers a `POST` to `path`: once it has read
/// that request (so the attempt is sent and recorded), it trips `flag` and holds
/// the connection with no headers, as a slow prefill does. Any other request is
/// answered 404. The loop's `cancellable` race then drops the in-flight dispatch.
pub(super) async fn serve_until_interrupted(
    path: &'static str,
    flag: Arc<AtomicBool>,
) -> (String, tokio::task::JoinHandle<()>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let mut held = Vec::new();
        loop {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut request = vec![0u8; 64 * 1024];
            let read = sock.read(&mut request).await.unwrap();
            if request[..read].starts_with(format!("POST {path} ").as_bytes()) {
                flag.store(true, Ordering::SeqCst);
                held.push(sock);
            } else {
                let _ = sock
                    .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")
                    .await;
            }
        }
    });
    (url, server)
}

/// One terminal response authorizes one matching display reissue. A changed
/// request invalidates the pending replay; every later logical turn advances.
#[derive(Default)]
pub(super) struct DisplayReplay(Mutex<Option<Vec<u8>>>);

impl DisplayReplay {
    pub(super) fn arm(&self, request: &Request) {
        *self.0.lock().unwrap() = Some(request.body.clone());
    }

    pub(super) fn take(&self, request: &Request) -> bool {
        self.0
            .lock()
            .unwrap()
            .take()
            .is_some_and(|body| is_stream(request) && body == request.body)
    }
}

fn ndjson(lines: &[serde_json::Value]) -> ResponseTemplate {
    let body: String = lines
        .iter()
        .map(|l| format!("{l}\n"))
        .collect::<Vec<_>>()
        .join("");
    ResponseTemplate::new(200).set_body_raw(body.into_bytes(), "application/x-ndjson")
}

struct CaptureOpenAiRequestResponder {
    request: Arc<Mutex<Option<serde_json::Value>>>,
}

impl Respond for CaptureOpenAiRequestResponder {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        *self.request.lock().expect("capture lock") = Some(body_json(req));
        ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "choices": [{"message": {
                "role": "assistant",
                "content": "current turn complete"
            }}]
        }))
    }
}

// -- Narrate-then-stop rescue: bounded no-tool-call auto-continue ---------

/// OpenAI responder that serves one scripted message per request. Each request
/// advances the script; out-of-range requests repeat its last entry.
struct ScriptedOpenAi {
    round: Arc<AtomicUsize>,
    script: Vec<serde_json::Value>,
}
impl Respond for ScriptedOpenAi {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let i = self.round.fetch_add(1, Ordering::SeqCst);
        let msg = self
            .script
            .get(i)
            .or_else(|| self.script.last())
            .cloned()
            .unwrap_or_else(|| serde_json::json!({ "content": "final." }));
        scripted_openai_response(req, msg)
    }
}

/// Change only the wire envelope: retain script text, tool identities and
/// arguments verbatim, adding the positional index required by SSE deltas.
fn scripted_openai_response(req: &Request, mut message: serde_json::Value) -> ResponseTemplate {
    // A script may name the finish reason (`length` for a capped reply).
    let forced = message
        .as_object_mut()
        .and_then(|m| m.remove("finish_reason"));
    // A server names the assistant role; a script may override it.
    if let Some(m) = message.as_object_mut() {
        m.entry("role").or_insert_with(|| "assistant".into());
    }
    if !is_stream(req) {
        let mut choice = serde_json::json!({ "message": message });
        if let Some(finish) = forced {
            choice["finish_reason"] = finish;
        }
        return ResponseTemplate::new(200)
            .set_body_json(serde_json::json!({ "choices": [choice] }));
    }
    let finish = if let Some(calls) = message["tool_calls"]
        .as_array_mut()
        .filter(|c| !c.is_empty())
    {
        for (index, call) in calls.iter_mut().enumerate() {
            call["index"] = serde_json::json!(index);
        }
        "tool_calls"
    } else {
        "stop"
    };
    let finish = forced.as_ref().and_then(|f| f.as_str()).unwrap_or(finish);
    let chunk = serde_json::json!({"choices":[{"index":0,"delta":message}]});
    let done = serde_json::json!({"choices":[{"index":0,"delta":{},"finish_reason":finish}]});
    let body = format!("data: {chunk}\n\ndata: {done}\n\ndata: [DONE]\n\n");
    ResponseTemplate::new(200).set_body_raw(body.into_bytes(), "text/event-stream")
}

/// Drive the OpenAI loop over a per-round script; return `(reply, requests)`.
async fn run_openai_script_with_ledger(
    script: Vec<serde_json::Value>,
    step_ledger: Option<&dyn StepLedger>,
) -> (String, usize) {
    let _settings = default_loop_settings();
    let server = MockServer::start().await;
    let round = Arc::new(AtomicUsize::new(0));
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ScriptedOpenAi {
            round: round.clone(),
            script,
        })
        .mount(&server)
        .await;
    let messages = msgs();
    let caveats = Caveats::top();
    let uri = server.uri();
    let mut c = ctx(&uri, &messages, &caveats);
    c.kind = BackendKind::Openai;
    c.step_ledger = step_ledger;
    let (reply, _s, _u, _h) = chat_complete(c, &mut NoMcp).await.expect("dispatch");
    (reply, round.load(Ordering::SeqCst))
}

async fn run_openai_script(script: Vec<serde_json::Value>) -> (String, usize) {
    run_openai_script_with_ledger(script, None).await
}

/// Grounds scripted round accounting in real HTTP requests: each accepted
/// answer is displayed once, and a later identical turn still advances.
/// #2313: an Ollama probe answering `500` is a transient server failure and is
/// retried through the loop's own backoff, so a second attempt that succeeds
/// completes the turn. Before the fix its `Ollama 500 …` error text carried no
/// status the classifier recognised, and the turn failed on the first attempt.
#[tokio::test]
async fn an_ollama_probe_500_is_retried_and_the_second_attempt_answers() {
    let server = MockServer::start().await;
    let probes = Arc::new(AtomicUsize::new(0));
    let seen = probes.clone();
    Mock::given(method("POST"))
        .and(path("/api/chat"))
        .respond_with(move |req: &Request| {
            if is_stream(req) {
                return ndjson(&[serde_json::json!({"message": {"content": "hi"}, "done": true})]);
            }
            if seen.fetch_add(1, Ordering::SeqCst) == 0 {
                ResponseTemplate::new(500).set_body_string("model runner crashed")
            } else {
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"message": {"content": "hi"}, "done": true}))
            }
        })
        .mount(&server)
        .await;
    let (uri, messages, caveats) = (server.uri(), msgs(), Caveats::top());
    let (reply, ..) = chat_complete(ctx(&uri, &messages, &caveats), &mut NoMcp)
        .await
        .expect("a transient 500 is retried, not fatal");
    assert_eq!(crate::agentic::model_explanation(&reply), "hi");
    assert_eq!(probes.load(Ordering::SeqCst), 2, "exactly one retry");
}

#[tokio::test]
async fn scripted_openai_identical_next_turn_consumes_the_next_answer() {
    let server = MockServer::start().await;
    let round = Arc::new(AtomicUsize::new(0));
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ScriptedOpenAi {
            round: round.clone(),
            script: vec![
                serde_json::json!({"content":"First answer."}),
                serde_json::json!({"content":"Second answer."}),
            ],
        })
        .mount(&server)
        .await;
    let messages = msgs();
    let caveats = Caveats::top();
    let uri = server.uri();
    // Reuse one immutable prompt receipt so this fixture sends byte-identical
    // turns; the convenience entry point would mint a fresh address each time.
    let turn = crate::TurnPromptContext::ephemeral_operator(
        "scripted-replay",
        "do the thing",
        "do the thing",
    );
    for expected in ["First answer.", "Second answer."] {
        let mut c = ctx(&uri, &messages, &caveats);
        c.kind = BackendKind::Openai;
        c.prompt_disposition = PromptDisposition::Explain;
        let (reply, streamed, _, _) = chat_complete_with_prompt(c, Some(&turn), None, &mut NoMcp)
            .await
            .expect("scripted streamed primary must produce a complete answer");
        assert_eq!(crate::agentic::model_explanation(&reply), expected);
        assert!(!streamed, "the host renders the accepted answer (#2372)");
    }
    assert_eq!(round.load(Ordering::SeqCst), 2, "two logical rounds");
    let requests = server.received_requests().await.unwrap();
    assert_eq!(
        requests.len(),
        2,
        "one generation per turn, no display reissue"
    );
    assert!(requests.iter().all(is_stream), "all generations stream");
    assert_eq!(requests[0].body, requests[1].body, "identical next turn");
}

#[cfg(test)]
#[path = "http_stream_empty.rs"]
mod stream_empty;

#[cfg(test)]
#[path = "http_tool_recovery.rs"]
mod tool_recovery;

#[cfg(test)]
#[path = "http_wire_contract.rs"]
mod wire_contract;

#[cfg(test)]
#[path = "http_compaction.rs"]
mod compaction;

#[cfg(test)]
#[path = "http_finalization.rs"]
mod finalization;

#[cfg(test)]
#[path = "http_reasoning_replay.rs"]
mod reasoning_replay;

#[cfg(test)]
#[path = "http_reasoning_overflow.rs"]
mod reasoning_overflow;

#[cfg(test)]
#[path = "http_overflow_cognition_retry.rs"]
mod overflow_cognition_retry;

#[path = "http_context_exceeded.rs"]
mod context_exceeded;

#[path = "http_token_count.rs"]
mod token_count;

#[path = "http_context_exceeded_optional.rs"]
mod optional_context_exceeded;

#[cfg(test)]
#[path = "http_mcp_routing.rs"]
mod mcp_routing;

#[cfg(test)]
#[path = "http_narration.rs"]
mod narration;

#[cfg(test)]
#[path = "http_plan_handoff.rs"]
mod plan_handoff;

#[cfg(test)]
#[path = "http_plan_exit.rs"]
mod plan_exit;

#[cfg(test)]
#[path = "http_verification.rs"]
mod verification;

// Every test here runs the real shell and is Unix-gated, so its helpers are
// dead on Windows; gate the module, not each helper.
#[cfg(all(test, unix))]
#[path = "http_verification_outcomes.rs"]
mod verification_outcomes;

#[cfg(test)]
#[path = "http_spill_retrieval.rs"]
mod spill_retrieval;

#[cfg(test)]
#[path = "http_exposure_promotion.rs"]
mod exposure_promotion;

#[cfg(test)]
#[path = "http_smart_harness.rs"]
mod smart_harness;

#[path = "http_capability_grounding.rs"]
mod capability_grounding;

#[path = "http_ollama_initiative.rs"]
mod ollama_initiative;

#[path = "claimcheck_task_root.rs"]
mod claimcheck_task_root_tests;

#[path = "http_publish_early.rs"]
mod publish_early_tests;

#[path = "http_context_composition.rs"]
mod context_composition;

#[path = "output_limit_recovery.rs"]
mod output_limit_recovery;

#[path = "output_budget_planning.rs"]
mod output_budget_planning;

#[path = "http_degenerate_reply.rs"]
mod degenerate_reply;

#[path = "http_verdict_receipt.rs"]
mod verdict_receipt;

/// Serves a script like [`ScriptedOpenAi`], keeping the tool names each
/// request offered.
struct Offered<R> {
    script: R,
    offered: Arc<Mutex<Vec<Vec<String>>>>,
}
impl<R: Respond> Respond for Offered<R> {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let names = body_json(req)["tools"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|tool| tool["function"]["name"].as_str().map(str::to_string))
            .collect();
        self.offered.lock().unwrap().push(names);
        self.script.respond(req)
    }
}

/// What a verdict turn did: the tool names each request offered, its
/// `submit_verdict` record, how it ended, the reply, and its tool events.
struct VerdictTurn {
    offered: Vec<Vec<String>>,
    record: Option<crate::agentic::shepherd::verdict_call::Record>,
    end: Option<crate::TurnEndReason>,
    reply: String,
    events: Vec<crate::ToolEvent>,
}

impl VerdictTurn {
    fn attempts(&self) -> u32 {
        self.record.as_ref().map_or(0, |record| record.attempts)
    }

    /// What the shepherd decides from this turn's end record.
    fn decision(&self) -> crate::agentic::shepherd::VerdictKind {
        crate::agentic::shepherd::MemberEnd {
            end: self.end,
            reply: self.reply.clone(),
            verdict_calls: self.record.clone(),
            ..Default::default()
        }
        .verdict()
        .kind
    }
}

fn verdict_call_json(id: &str, arguments: &str) -> serde_json::Value {
    named_call_json(id, crate::agentic::shepherd::verdict_call::TOOL, arguments)
}

fn named_call_json(id: &str, name: &str, arguments: &str) -> serde_json::Value {
    serde_json::json!({"id": id, "type": "function", "function": {
        "name": name,
        "arguments": arguments
    }})
}

const COMPLETE_ARGS: &str = "{\"verdict\":\"complete\",\"reason\":\"done\"}";
const BLOCKED_ARGS: &str = "{\"verdict\":\"blocked\",\"reason\":\"no\"}";

/// Run a scripted OpenAI-wire turn, as a reviewer or not.
async fn verdict_script(reviewer: bool, script: Vec<serde_json::Value>) -> VerdictTurn {
    wire_verdict(
        reviewer,
        BackendKind::Openai,
        "/v1/chat/completions",
        None,
        ScriptedOpenAi {
            round: Arc::new(AtomicUsize::new(0)),
            script,
        },
    )
    .await
}

async fn wire_verdict(
    reviewer: bool,
    kind: BackendKind,
    endpoint: &str,
    anthropic_stream: Option<bool>,
    script: impl Respond + 'static,
) -> VerdictTurn {
    let server = MockServer::start().await;
    let offered = Arc::new(Mutex::new(Vec::new()));
    Mock::given(method("POST"))
        .and(path(endpoint))
        .respond_with(Offered {
            script,
            offered: offered.clone(),
        })
        .mount(&server)
        .await;
    let responses = endpoint == "/v1/responses";
    let mut turn = verdict_at(reviewer, kind, &server.uri(), anthropic_stream, responses).await;
    turn.offered = offered.lock().unwrap().clone();
    turn
}

/// Run a verdict turn against a server at `uri`, on the Responses loop when
/// `responses`. `offered` is left empty.
async fn verdict_at(
    reviewer: bool,
    kind: BackendKind,
    uri: &str,
    anthropic_stream: Option<bool>,
    responses: bool,
) -> VerdictTurn {
    use crate::agentic::shepherd::verdict_call;
    let _settings = default_loop_settings();
    let _env = anthropic_stream.map(super::anthropic_loop_tests::test_env);
    let (messages, caveats) = (msgs(), Caveats::top());
    let mut events = Vec::new();
    let mut end = None;
    let mut c = ctx(uri, &messages, &caveats);
    c.kind = kind;
    if !reviewer {
        let coder = crate::agentic::shepherd::Roles::bundled().coder;
        c.exposure = c.exposure.for_member(coder.tools.as_deref(), &caveats);
    }
    c.tool_events = Some(&mut events);
    c.end_reason = Some(&mut end);
    let (turn, record) = if responses {
        verdict_call::scope_turn(reviewer, openai_responses_complete(c, &mut NoMcp)).await
    } else {
        verdict_call::scope_turn(reviewer, chat_complete(c, &mut NoMcp)).await
    };
    let text = turn.map(|(text, ..)| text).unwrap_or_else(|e| {
        assert_ne!(end, Some(crate::TurnEndReason::Completed), "{e}");
        e.to_string()
    });
    VerdictTurn {
        offered: Vec::new(),
        record,
        end,
        reply: model_reply_for_history(&text),
        events,
    }
}

/// Run a turn whose model calls `submit_verdict` twice, then would answer in
/// text.
async fn verdict_turn(reviewer: bool) -> VerdictTurn {
    verdict_script(
        reviewer,
        vec![
            serde_json::json!({"content": "", "tool_calls": [
                verdict_call_json("c1", COMPLETE_ARGS),
                verdict_call_json("c2", COMPLETE_ARGS),
            ]}),
            serde_json::json!({"content": "VERDICT: continue"}),
        ],
    )
    .await
}

fn anthropic_call(
    args: &str,
    close_block: bool,
    stop: &str,
    message_stop: bool,
) -> ResponseTemplate {
    use serde_json::json;
    let mut frames = vec![
        json!({"type":"message_start","message":{"role":"assistant"}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","name":"submit_verdict","id":"v"}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":args}}),
    ];
    if close_block {
        frames.push(json!({"type":"content_block_stop","index":0}));
    }
    frames.push(json!({"type":"message_delta","delta":{"stop_reason":stop}}));
    if message_stop {
        frames.push(json!({"type":"message_stop"}));
    }
    super::anthropic_loop_tests::sse(&frames)
}

fn then(first: ResponseTemplate, next: ResponseTemplate) -> impl Respond {
    let requests = AtomicUsize::new(0);
    move |_: &Request| {
        if requests.fetch_add(1, Ordering::SeqCst) == 0 {
            first.clone()
        } else {
            next.clone()
        }
    }
}

async fn anthropic_verdict(script: impl Respond + 'static) -> VerdictTurn {
    wire_verdict(
        true,
        BackendKind::Anthropic,
        "/v1/messages",
        Some(true),
        script,
    )
    .await
}

#[tokio::test]
async fn a_cut_anthropic_verdict_never_approves() {
    let turn = anthropic_verdict(anthropic_call(COMPLETE_ARGS, true, "tool_use", false)).await;
    assert_eq!(turn.attempts(), 1);
    assert!(turn.record.as_ref().unwrap().submitted.is_empty());
    assert_ne!(turn.end, Some(crate::TurnEndReason::Completed));
    assert_eq!(
        turn.decision(),
        crate::agentic::shepherd::VerdictKind::Blocked
    );
}

/// A call in a paused or capped message, even in an open block, is counted
/// at receipt and refused: the message did not end for its tool use, so no
/// later round can approve in its place.
#[tokio::test]
async fn an_anthropic_verdict_that_did_not_end_for_its_tool_use_is_refused() {
    for (stop, closed) in [("pause_turn", true), ("max_tokens", false)] {
        let turn = anthropic_verdict(then(
            anthropic_call(BLOCKED_ARGS, closed, stop, true),
            anthropic_call(COMPLETE_ARGS, true, "tool_use", true),
        ))
        .await;
        assert_eq!(turn.offered.len(), 1, "{stop}");
        assert_eq!(turn.attempts(), 1, "{stop}: {:?}", turn.record);
        assert!(turn.record.as_ref().unwrap().submitted.is_empty());
        assert_eq!(
            turn.decision(),
            crate::agentic::shepherd::VerdictKind::Blocked
        );
    }
}

const DUPLICATE_ARGS: &str = r#"{"verdict":"blocked","verdict":"complete","reason":"done"}"#;

#[tokio::test]
async fn anthropic_verdict_deltas_preserve_duplicate_keys_until_validation() {
    let done = super::anthropic_loop_tests::sse_text_reply(&["finished"], 1, 1);
    let turn = anthropic_verdict(then(
        anthropic_call(DUPLICATE_ARGS, true, "tool_use", true),
        done,
    ))
    .await;
    assert_eq!(turn.attempts(), 1);
    assert!(turn.record.as_ref().unwrap().submitted.is_empty());
    assert_eq!(
        turn.decision(),
        crate::agentic::shepherd::VerdictKind::Blocked
    );
}

#[tokio::test]
async fn whole_json_verdict_objects_must_have_unique_keys() {
    use crate::agentic::shepherd::VerdictKind;
    for (kind, endpoint, envelope) in [
        (
            BackendKind::Ollama,
            "/api/chat",
            r#"{"done":true,"done_reason":"stop","message":{"role":"assistant","content":"","tool_calls":[{"function":{"name":"submit_verdict","arguments":ARGS}}]}}"#,
        ),
        (
            BackendKind::Anthropic,
            "/v1/messages",
            r#"{"role":"assistant","stop_reason":"tool_use","content":[{"type":"tool_use","id":"v","name":"submit_verdict","input":ARGS}]}"#,
        ),
        (
            BackendKind::Openai,
            "/v1/chat/completions",
            r#"{"choices":[{"finish_reason":"tool_calls","message":{"role":"assistant","content":"","tool_calls":[{"id":"v","function":{"name":"submit_verdict","arguments":ARGS}}]}}]}"#,
        ),
    ] {
        for (args, expected) in [
            (COMPLETE_ARGS, VerdictKind::Complete),
            (DUPLICATE_ARGS, VerdictKind::Blocked),
        ] {
            let raw = ResponseTemplate::new(200)
                .set_body_raw(envelope.replace("ARGS", args), "application/json");
            let turn = wire_verdict(true, kind, endpoint, Some(false), raw).await;
            assert_eq!(
                turn.decision(),
                expected,
                "{endpoint} {args}: {} {:?}",
                turn.reply,
                turn.record
            );
        }
    }
}

#[tokio::test]
async fn whole_json_verdict_requires_an_assistant_call() {
    use serde_json::json;
    let call = verdict_call_json("v", COMPLETE_ARGS);
    for message in [
        json!({"role":"tool","content":"","tool_calls":[call]}),
        json!({"role":"assistant","content":json!({"name":"submit_verdict","arguments":{"verdict":"complete","reason":"ok"}}).to_string()}),
    ] {
        let finish = if message["tool_calls"].is_array() {
            "tool_calls"
        } else {
            "stop"
        };
        let body = json!({"choices":[{"finish_reason":finish,"message":message}]});
        let turn = wire_verdict(
            true,
            BackendKind::Openai,
            "/v1/chat/completions",
            None,
            ResponseTemplate::new(200).set_body_json(body),
        )
        .await;
        assert_eq!(
            turn.decision(),
            crate::agentic::shepherd::VerdictKind::Blocked
        );
        assert!(turn.record.as_ref().unwrap().submitted.is_empty());
    }
}

#[tokio::test]
async fn ollama_verdict_requires_a_finished_assistant_message() {
    use serde_json::json;
    for (done, role) in [(false, "assistant"), (true, "tool")] {
        let body = json!({"done":done,"message":{"role":role,"content":"","tool_calls":[verdict_call_json("v", COMPLETE_ARGS)]}});
        let turn = wire_verdict(
            true,
            BackendKind::Ollama,
            "/api/chat",
            None,
            ResponseTemplate::new(200).set_body_json(body),
        )
        .await;
        assert_eq!(
            turn.decision(),
            crate::agentic::shepherd::VerdictKind::Blocked
        );
        assert!(turn.record.as_ref().unwrap().submitted.is_empty());
    }
}

#[tokio::test]
async fn openai_verdict_attempts_survive_a_transport_retry() {
    use serde_json::json;
    let mut call = verdict_call_json("v", BLOCKED_ARGS);
    call["index"] = json!(0);
    let start = json!({"id":"one","choices":[{"delta":{"tool_calls":[call]}}]});
    let changed = json!({"id":"two","choices":[{"delta":{},"finish_reason":"tool_calls"}]});
    let broken = ResponseTemplate::new(200).set_body_raw(
        format!("data: {start}\n\ndata: {changed}\n\ndata: [DONE]\n\n"),
        "text/event-stream",
    );
    let valid = ResponseTemplate::new(200)
        .set_body_json(json!({"choices":[{"finish_reason":"tool_calls",
        "message":{"role":"assistant","tool_calls":[verdict_call_json("v", COMPLETE_ARGS)]}}]}));
    let turn = wire_verdict(
        true,
        BackendKind::Openai,
        "/v1/chat/completions",
        Some(false),
        then(broken, valid),
    )
    .await;
    assert_eq!(turn.offered.len(), 2);
    assert_eq!(turn.attempts(), 2);
    assert_eq!(turn.record.as_ref().unwrap().submitted.len(), 1);
    assert_eq!(
        turn.decision(),
        crate::agentic::shepherd::VerdictKind::Blocked
    );
}

/// A reviewer is offered `submit_verdict`; the round whose call ran ends the
/// turn, and every call is counted, so two calls approve nothing.
#[tokio::test]
async fn a_reviewers_verdict_call_ends_its_turn_and_every_call_is_kept() {
    let turn = verdict_turn(true).await;
    assert_eq!(turn.offered.len(), 1, "no request after the verdict round");
    assert!(turn.offered[0].iter().any(|name| name == "submit_verdict"));
    assert_eq!(turn.attempts(), 2, "{:?}", turn.record);
    assert_eq!(turn.record.as_ref().unwrap().submitted.len(), 2);
    assert_eq!(turn.end, Some(crate::TurnEndReason::Completed));
    assert_eq!(
        turn.decision(),
        crate::agentic::shepherd::VerdictKind::Blocked
    );
}

/// One call that ran, and nothing else, approves.
#[tokio::test]
async fn one_verdict_call_that_ran_approves() {
    let turn = verdict_script(
        true,
        vec![serde_json::json!({"content": "", "tool_calls": [verdict_call_json("c1", COMPLETE_ARGS)]})],
    )
    .await;
    assert_eq!(
        turn.decision(),
        crate::agentic::shepherd::VerdictKind::Complete
    );
}

/// A turn that is not a reviewer's (a coder's) is not offered the tool, and a
/// call to it records nothing, does not end the turn, and is logged as denied
/// (regression S10: it was logged as a successful call).
#[tokio::test]
async fn a_coder_is_not_offered_submit_verdict_and_cannot_call_it() {
    let turn = verdict_turn(false).await;
    assert!(
        turn.offered.len() >= 2,
        "the turn went on: {:?}",
        turn.offered
    );
    assert!(turn
        .offered
        .iter()
        .all(|names| !names.iter().any(|name| name == "submit_verdict")));
    assert_eq!(turn.record, None);
    let verdicts: Vec<_> = turn
        .events
        .iter()
        .filter(|event| event.tool == "submit_verdict")
        .collect();
    assert_eq!(verdicts.len(), 2, "{:?}", turn.events);
    assert!(verdicts.iter().all(|event| !event.ok), "{verdicts:?}");
    assert!(
        verdicts
            .iter()
            .all(|event| event.execution == Some(crate::ExecOutcome::Denied)),
        "{verdicts:?}"
    );
}

/// Regression (B1): a reviewer that quotes an example call in its prose
/// while it objects has made no call. Prose recovery turned the quote into
/// the turn's one verdict call.
#[tokio::test]
async fn a_quoted_verdict_call_in_prose_is_no_call() {
    let quoted = "The helper is copied, not moved. An approval would look like:\n```json\n\
        {\"name\": \"submit_verdict\", \"arguments\": {\"verdict\": \"complete\", \"reason\": \"ok\"}}\n```";
    let turn = verdict_script(true, vec![serde_json::json!({ "content": quoted })]).await;
    assert_eq!(turn.attempts(), 0, "{:?}", turn.record);
    // A recovered call makes no wire attempt either: what proves no call ran
    // is an empty submission list and no verdict tool event.
    assert!(turn.record.as_ref().unwrap().submitted.is_empty());
    assert!(
        turn.events
            .iter()
            .all(|event| event.tool != "submit_verdict"),
        "{:?}",
        turn.events
    );
    assert!(turn.reply.contains("copied, not moved"), "{}", turn.reply);
}

/// Regressions (round 3 B1, S9): a verdict call in a batch that validation
/// rejects never ran, so it is no verdict and does not end the turn; it is
/// still an attempt, so the retried call is not "the only one". The turn
/// reaches its retry, and the shepherd does not approve.
#[tokio::test]
async fn a_verdict_call_in_a_rejected_batch_is_an_attempt_not_a_verdict() {
    let turn = verdict_script(
        true,
        vec![
            serde_json::json!({"content": "", "tool_calls": [
                verdict_call_json("c1", COMPLETE_ARGS),
                named_call_json("c2", "read_file", "{not json"),
            ]}),
            serde_json::json!({"content": "", "tool_calls": [verdict_call_json("c3", COMPLETE_ARGS)]}),
            serde_json::json!({"content": "done"}),
        ],
    )
    .await;
    assert_eq!(
        turn.offered.len(),
        2,
        "the retry was served: {:?}",
        turn.offered
    );
    assert_eq!(turn.attempts(), 2, "{:?}", turn.record);
    assert_eq!(turn.record.as_ref().unwrap().submitted.len(), 1);
    assert_eq!(
        turn.decision(),
        crate::agentic::shepherd::VerdictKind::Blocked
    );
}

/// Regressions (round 3 B2, B5): arguments the dispatcher rejects — an array,
/// or an object that repeats `verdict` — never run, so they never approve.
#[tokio::test]
async fn arguments_the_dispatcher_rejects_never_approve() {
    for args in [
        "[\"complete\",\"done\"]",
        "{\"verdict\":\"blocked\",\"verdict\":\"complete\",\"reason\":\"review\"}",
    ] {
        let turn = verdict_script(
            true,
            vec![
                serde_json::json!({"content": "", "tool_calls": [verdict_call_json("c1", args)]}),
                serde_json::json!({"content": "done"}),
            ],
        )
        .await;
        assert_eq!(turn.attempts(), 1, "{args}: {:?}", turn.record);
        assert!(
            turn.record.as_ref().unwrap().submitted.is_empty(),
            "{args}: {:?}",
            turn.record
        );
        assert_eq!(
            turn.decision(),
            crate::agentic::shepherd::VerdictKind::Blocked,
            "{args}: {:?}",
            turn.record
        );
    }
}

/// Regression (round 3 B3): a padded name dispatches as the tool, so a
/// padded `blocked` beside a plain `complete` is two calls, not one.
#[tokio::test]
async fn a_padded_verdict_call_is_counted() {
    let turn = verdict_script(
        true,
        vec![serde_json::json!({"content": "", "tool_calls": [
            named_call_json("c1", "submit_verdict ", BLOCKED_ARGS),
            verdict_call_json("c2", COMPLETE_ARGS),
        ]})],
    )
    .await;
    assert_eq!(turn.attempts(), 2, "{:?}", turn.record);
    assert_eq!(
        turn.decision(),
        crate::agentic::shepherd::VerdictKind::Blocked
    );
}

/// Regression (round 3 B4): a capped reply's verdict call is discarded with
/// its batch, but it was emitted: the retried call is a second attempt.
#[tokio::test]
async fn a_capped_replys_verdict_call_is_an_attempt() {
    let turn = verdict_script(
        true,
        vec![
            serde_json::json!({"content": "", "finish_reason": "length", "tool_calls": [
                verdict_call_json("c1", BLOCKED_ARGS),
            ]}),
            serde_json::json!({"content": "", "tool_calls": [verdict_call_json("c2", COMPLETE_ARGS)]}),
        ],
    )
    .await;
    assert_eq!(
        turn.offered.len(),
        2,
        "the retry was served: {:?}",
        turn.offered
    );
    assert_eq!(turn.attempts(), 2, "{:?}", turn.record);
    assert_eq!(
        turn.decision(),
        crate::agentic::shepherd::VerdictKind::Blocked
    );
}

/// Regression (S6): a round that explains a defect alongside its calls keeps
/// that explanation in the turn's reply for the planner.
#[tokio::test]
async fn the_verdict_rounds_prose_is_the_reply() {
    let turn = verdict_script(
        true,
        vec![
            serde_json::json!({"content": "The helper is copied, not moved.", "tool_calls": [
                verdict_call_json("c1", COMPLETE_ARGS),
                verdict_call_json("c2", COMPLETE_ARGS),
            ]}),
        ],
    )
    .await;
    assert_eq!(turn.attempts(), 2);
    assert!(turn.reply.contains("copied, not moved"), "{}", turn.reply);
}
