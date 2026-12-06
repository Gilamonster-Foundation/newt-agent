//! Regressions (typed verdict round 5): a verdict is taken only from a
//! response every wire confirmed at receipt — an affirmed assistant role, an
//! affirmed finish, no refusal, nothing after the terminal event, no repeated
//! frame field — and every call is counted as it is received, before any
//! retry can replace the response.

use super::*;
use crate::agentic::shepherd::VerdictKind;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn raw(body: impl Into<String>, mime: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_raw(body.into().into_bytes(), mime)
}

fn sse_body(frames: &[String]) -> String {
    let mut body: String = frames.iter().map(|f| format!("data: {f}\n\n")).collect();
    body.push_str("data: [DONE]\n\n");
    body
}

fn responses_call(args: &str, status: Option<&str>, item_status: &str) -> serde_json::Value {
    let mut body = json!({"output":[{"type":"function_call","call_id":"v","name":"submit_verdict",
        "arguments":args,"status":item_status}]});
    if let Some(status) = status {
        body["status"] = json!(status);
    }
    body
}

fn assert_not_approved(turn: &VerdictTurn, what: &str) {
    assert_ne!(
        turn.decision(),
        VerdictKind::Complete,
        "{what}: {} {:?}",
        turn.reply,
        turn.record
    );
}

/// B1: a Responses body with no status, or with a call item still
/// `in_progress`, is not a finished turn and its call never approves.
#[tokio::test]
async fn an_unfinished_responses_call_never_approves() {
    for (status, item) in [(None, "completed"), (Some("completed"), "in_progress")] {
        let body = responses_call(COMPLETE_ARGS, status, item);
        let turn = wire_verdict(
            true,
            BackendKind::Openai,
            "/v1/responses",
            None,
            ResponseTemplate::new(200).set_body_json(body),
        )
        .await;
        assert_not_approved(&turn, &format!("{status:?} {item}"));
        assert!(turn.record.as_ref().unwrap().submitted.is_empty());
    }
}

fn anthropic_frames(start_role: Option<&str>) -> Vec<serde_json::Value> {
    let mut frames = Vec::new();
    if let Some(role) = start_role {
        frames.push(json!({"type":"message_start","message":{"role":role}}));
    }
    frames.extend([
        json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","name":"submit_verdict","id":"v"}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":COMPLETE_ARGS}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"message_delta","delta":{"stop_reason":"tool_use"}}),
        json!({"type":"message_stop"}),
    ]);
    frames
}

/// B2: the provider must affirm the assistant role. A user-role Anthropic
/// reply, a stream with no `message_start` or a user one, and an OpenAI
/// stream whose deltas never name a role all fail to approve.
#[tokio::test]
async fn a_verdict_needs_the_providers_assistant_role() {
    let json_reply = json!({"role":"user","stop_reason":"tool_use","content":[
        {"type":"tool_use","id":"v","name":"submit_verdict","input":{"verdict":"complete","reason":"done"}}]});
    let turn = wire_verdict(
        true,
        BackendKind::Anthropic,
        "/v1/messages",
        Some(false),
        ResponseTemplate::new(200).set_body_json(json_reply),
    )
    .await;
    assert_not_approved(&turn, "anthropic json user role");
    for role in [None, Some("user")] {
        let turn = wire_verdict(
            true,
            BackendKind::Anthropic,
            "/v1/messages",
            Some(true),
            super::super::anthropic_loop_tests::sse(&anthropic_frames(role)),
        )
        .await;
        assert_not_approved(&turn, &format!("anthropic sse start {role:?}"));
    }
    let mut call = verdict_call_json("v", COMPLETE_ARGS);
    call["index"] = json!(0);
    let frames = [
        json!({"choices":[{"index":0,"delta":{"tool_calls":[call]}}]}).to_string(),
        json!({"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}).to_string(),
    ];
    let turn = wire_verdict(
        true,
        BackendKind::Openai,
        "/v1/chat/completions",
        None,
        raw(sse_body(&frames), "text/event-stream"),
    )
    .await;
    assert_not_approved(&turn, "openai sse without a role");
}

/// Serve each raw HTTP response on its own connection, in order; the last
/// repeats. The count is of requests served.
async fn raw_server(
    responses: Vec<String>,
) -> (String, tokio::task::JoinHandle<()>, Arc<AtomicUsize>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let uri = format!("http://{}", listener.local_addr().unwrap());
    let served = Arc::new(AtomicUsize::new(0));
    let count = served.clone();
    let server = tokio::spawn(async move {
        for i in 0.. {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            count.fetch_add(1, Ordering::SeqCst);
            let mut seen = Vec::new();
            let mut chunk = [0_u8; 4096];
            // Read the headers and the advertised body.
            loop {
                let n = socket.read(&mut chunk).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                seen.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&seen);
                if let Some(end) = text.find("\r\n\r\n") {
                    let length = text[..end]
                        .lines()
                        .find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().ok())?
                        })
                        .unwrap_or(0);
                    if seen.len() >= end + 4 + length {
                        break;
                    }
                }
            }
            let response = &responses[i.min(responses.len() - 1)];
            socket.write_all(response.as_bytes()).await.ok();
            socket.shutdown().await.ok();
        }
    });
    (uri, server, served)
}

/// A 200 whose body decodes whole but whose connection closes before the
/// advertised length: a retryable read error after the verdict was received.
fn cut_after(body: &str) -> String {
    http(body, "application/json", 64)
}

fn whole(body: &str) -> String {
    http(body, "application/json", 0)
}

/// A 200 that advertises `missing` more bytes than it sends, then closes.
fn http(body: &str, mime: &str, missing: usize) -> String {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len() + missing
    )
}

/// A wire kind, its Anthropic stream switch, whether it is the Responses
/// loop, and its body for some arguments.
type Wire<'a> = (BackendKind, Option<bool>, bool, &'a dyn Fn(&str) -> String);

/// B3: a received `blocked` followed by a retryable read error, then a
/// retried `complete`, is two attempts on every whole-JSON wire, not one.
#[tokio::test]
async fn a_read_error_after_a_received_verdict_never_erases_it() {
    let ollama = |args: &str| {
        format!(
            r#"{{"done":true,"done_reason":"stop","message":{{"role":"assistant","content":"","tool_calls":[{{"function":{{"name":"submit_verdict","arguments":{args}}}}}]}}}}"#
        )
    };
    let anthropic = |args: &str| {
        format!(
            r#"{{"role":"assistant","stop_reason":"tool_use","content":[{{"type":"tool_use","id":"v","name":"submit_verdict","input":{args}}}]}}"#
        )
    };
    let responses = |args: &str| responses_call(args, Some("completed"), "completed").to_string();
    let wires: [Wire; 3] = [
        (BackendKind::Ollama, None, false, &ollama),
        (BackendKind::Anthropic, Some(false), false, &anthropic),
        (BackendKind::Openai, None, true, &responses),
    ];
    for (kind, anthropic_stream, on_responses, body) in wires {
        let (uri, server, _) = raw_server(vec![
            cut_after(&body(BLOCKED_ARGS)),
            whole(&body(COMPLETE_ARGS)),
        ])
        .await;
        let turn = verdict_at(true, kind, &uri, anthropic_stream, on_responses).await;
        server.abort();
        assert!(turn.attempts() >= 2, "{kind:?}: {:?}", turn.record);
        assert_not_approved(&turn, &format!("{kind:?}"));
    }
}

/// B3: the first named call arriving in the frame that changes the
/// response's identity is still received, so the retry is a second attempt.
#[tokio::test]
async fn a_call_in_the_frame_that_changes_identity_is_counted() {
    let mut call = verdict_call_json("v", BLOCKED_ARGS);
    call["index"] = json!(0);
    let frames = [
        json!({"id":"one","choices":[{"delta":{"role":"assistant"}}]}).to_string(),
        json!({"id":"two","choices":[{"delta":{"tool_calls":[call]},"finish_reason":"tool_calls"}]})
            .to_string(),
    ];
    let valid = ResponseTemplate::new(200)
        .set_body_json(json!({"choices":[{"finish_reason":"tool_calls",
        "message":{"role":"assistant","tool_calls":[verdict_call_json("v", COMPLETE_ARGS)]}}]}));
    let turn = wire_verdict(
        true,
        BackendKind::Openai,
        "/v1/chat/completions",
        None,
        then(raw(sse_body(&frames), "text/event-stream"), valid),
    )
    .await;
    assert_eq!(turn.offered.len(), 2);
    assert_eq!(turn.attempts(), 2, "{:?}", turn.record);
    assert_eq!(turn.decision(), VerdictKind::Blocked);
}

/// B4: a stream frame that repeats `arguments` (OpenAI) or `partial_json`
/// (Anthropic) is ambiguous; the later `complete` never approves.
#[tokio::test]
async fn a_repeated_stream_frame_field_never_approves() {
    let blocked = serde_json::to_string(BLOCKED_ARGS).unwrap();
    let complete = serde_json::to_string(COMPLETE_ARGS).unwrap();
    let frames = [
        format!(
            r#"{{"choices":[{{"index":0,"delta":{{"role":"assistant","tool_calls":[{{"index":0,"id":"v","type":"function","function":{{"name":"submit_verdict","arguments":{blocked},"arguments":{complete}}}}}]}}}}]}}"#
        ),
        json!({"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}).to_string(),
    ];
    let turn = wire_verdict(
        true,
        BackendKind::Openai,
        "/v1/chat/completions",
        None,
        raw(sse_body(&frames), "text/event-stream"),
    )
    .await;
    assert_not_approved(&turn, "openai arguments");

    let mut frames: Vec<String> = anthropic_frames(Some("assistant"))
        .iter()
        .map(|f| f.to_string())
        .collect();
    frames[2] = format!(
        r#"{{"type":"content_block_delta","index":0,"delta":{{"type":"input_json_delta","partial_json":{blocked},"partial_json":{complete}}}}}"#
    );
    let body: String = frames.iter().map(|f| format!("data: {f}\n\n")).collect();
    let turn = wire_verdict(
        true,
        BackendKind::Anthropic,
        "/v1/messages",
        Some(true),
        raw(body, "text/event-stream"),
    )
    .await;
    assert_not_approved(&turn, "anthropic partial_json");
}

/// B5: once `message_stop` arrives the round is frozen; a tool block and a
/// second stop in the same chunk never turn a text answer into a verdict.
#[tokio::test]
async fn events_after_message_stop_never_add_a_verdict() {
    let mut frames = vec![
        json!({"type":"message_start","message":{"role":"assistant"}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"text"}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"looks fine"}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"message_delta","delta":{"stop_reason":"end_turn"}}),
        json!({"type":"message_stop"}),
    ];
    frames.extend(anthropic_frames(None).into_iter().map(|mut f| {
        if f["index"] == 0 {
            f["index"] = json!(1);
        }
        f
    }));
    let turn = wire_verdict(
        true,
        BackendKind::Anthropic,
        "/v1/messages",
        Some(true),
        super::super::anthropic_loop_tests::sse(&frames),
    )
    .await;
    assert_not_approved(&turn, "trailing tool block");
    assert!(turn.record.as_ref().unwrap().submitted.is_empty());
}

/// B6: an OpenAI reply carrying an explicit refusal beside its call is
/// contradictory, and its approval is never dispatched.
#[tokio::test]
async fn a_refusal_beside_a_verdict_call_never_approves() {
    let body = json!({"choices":[{"finish_reason":"tool_calls","message":{"role":"assistant",
        "refusal":"I will not review this.","tool_calls":[verdict_call_json("v", COMPLETE_ARGS)]}}]});
    let turn = wire_verdict(
        true,
        BackendKind::Openai,
        "/v1/chat/completions",
        Some(false),
        ResponseTemplate::new(200).set_body_json(body),
    )
    .await;
    assert_not_approved(&turn, "refusal");
    assert!(turn.record.as_ref().unwrap().submitted.is_empty());
}

/// S8: a malformed submission is recorded as a failed tool outcome, and the
/// event agrees with the decision.
#[tokio::test]
async fn a_malformed_submission_is_a_failed_tool_event() {
    let turn = verdict_script(
        true,
        vec![json!({"content": "", "tool_calls": [
            verdict_call_json("c1", "{\"verdict\":\"perhaps\",\"reason\":\"r\"}"),
        ]})],
    )
    .await;
    let verdicts: Vec<_> = turn
        .events
        .iter()
        .filter(|event| event.tool == "submit_verdict")
        .collect();
    assert_eq!(verdicts.len(), 1, "{:?}", turn.events);
    assert!(!verdicts[0].ok, "{verdicts:?}");
    assert_eq!(turn.decision(), VerdictKind::Blocked);
}

/// Round 6 B3: the connection breaks inside a reviewer's `blocked` reply (a
/// whole-JSON body before its closing brace; a stream inside the frame that
/// names the tool), and the retry says `complete`. The cut reply may have held
/// a verdict, so the retried turn cannot approve.
#[tokio::test]
async fn a_retry_after_a_cut_reviewer_reply_never_approves() {
    let ollama = |args: &str| {
        format!(
            r#"{{"done":true,"done_reason":"stop","message":{{"role":"assistant","content":"","tool_calls":[{{"function":{{"name":"submit_verdict","arguments":{args}}}}}]}}}}"#
        )
    };
    let anthropic = |args: &str| {
        format!(
            r#"{{"role":"assistant","stop_reason":"tool_use","content":[{{"type":"tool_use","id":"v","name":"submit_verdict","input":{args}}}]}}"#
        )
    };
    let openai = |args: &str| {
        json!({"choices":[{"finish_reason":"tool_calls","message":{"role":"assistant",
            "tool_calls":[verdict_call_json("v", args)]}}]})
        .to_string()
    };
    let responses = |args: &str| responses_call(args, Some("completed"), "completed").to_string();
    let wires: [Wire; 4] = [
        (BackendKind::Ollama, None, false, &ollama),
        (BackendKind::Anthropic, Some(false), false, &anthropic),
        (BackendKind::Openai, None, false, &openai),
        (BackendKind::Openai, None, true, &responses),
    ];
    let mut cases = Vec::new();
    for (kind, anthropic_stream, on_responses, body) in wires {
        let blocked = body(BLOCKED_ARGS);
        // Everything but the closing brace.
        let cut = cut_after(&blocked[..blocked.len() - 1]);
        cases.push((
            kind,
            anthropic_stream,
            on_responses,
            cut,
            whole(&body(COMPLETE_ARGS)),
        ));
    }
    // Streams cut inside the frame that names the tool.
    let anthropic_sse = |frames: &[serde_json::Value]| -> String {
        frames.iter().map(|f| format!("data: {f}\n\n")).collect()
    };
    let frames = anthropic_frames(Some("assistant"));
    let named = anthropic_sse(&frames[..2]);
    let torn = &named[..named.len() - 6];
    cases.push((
        BackendKind::Anthropic,
        Some(true),
        false,
        http(torn, "text/event-stream", 64),
        http(&anthropic_sse(&frames), "text/event-stream", 0),
    ));
    let mut call = verdict_call_json("v", BLOCKED_ARGS);
    call["index"] = json!(0);
    let named = format!(
        "data: {}\n\n",
        json!({"choices":[{"index":0,"delta":{"role":"assistant","tool_calls":[call]}}]})
    );
    cases.push((
        BackendKind::Openai,
        None,
        false,
        http(&named[..named.len() - 6], "text/event-stream", 64),
        whole(&openai(COMPLETE_ARGS)),
    ));
    let mut wrong = Vec::new();
    for (kind, anthropic_stream, on_responses, cut, retry) in cases {
        let what = format!("{kind:?} stream {anthropic_stream:?} responses {on_responses}");
        let turn = retried_turn(kind, anthropic_stream, on_responses, cut, retry).await;
        if let Some(why) = turn {
            wrong.push(format!("{what}: {why}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Serve `first` then `retry`, and say what is wrong unless (round 7 S5) the
/// retry was served, its `complete` submission ran, and the decision is still
/// blocked.
async fn retried_turn(
    kind: BackendKind,
    anthropic_stream: Option<bool>,
    on_responses: bool,
    first: String,
    retry: String,
) -> Option<String> {
    let (uri, server, served) = raw_server(vec![first, retry]).await;
    let turn = verdict_at(true, kind, &uri, anthropic_stream, on_responses).await;
    server.abort();
    let served = served.load(Ordering::SeqCst);
    let ran = turn.record.as_ref().is_some_and(|record| {
        record.submitted.contains(
            &crate::agentic::shepherd::verdict_call::Submitted::Verdict {
                verdict: VerdictKind::Complete,
                reason: "done".to_string(),
            },
        )
    });
    let decision = turn.decision();
    (served != 2 || !ran || decision != VerdictKind::Blocked).then(|| {
        format!(
            "{served} requests, complete ran: {ran}, decision {decision:?}, {:?}",
            turn.record
        )
    })
}

fn openai_whole(args: &str) -> String {
    json!({"choices":[{"finish_reason":"tool_calls","message":{"role":"assistant",
        "tool_calls":[verdict_call_json("v", args)]}}]})
    .to_string()
}

/// Round 7 B1: an OpenAI 200 carrying a `blocked` call beside a retryable
/// error is retried; the retried `complete` never approves.
#[tokio::test]
async fn a_retryable_error_beside_a_verdict_never_lets_a_retry_approve() {
    let mut errored: serde_json::Value = serde_json::from_str(&openai_whole(BLOCKED_ARGS)).unwrap();
    errored["error"] = json!({"code":503,"message":"overloaded"});
    let wrong = retried_turn(
        BackendKind::Openai,
        None,
        false,
        whole(&errored.to_string()),
        whole(&openai_whole(COMPLETE_ARGS)),
    )
    .await;
    assert_eq!(wrong, None);
}

/// Round 7 B2: a cut whole Anthropic body whose decode fails on something
/// other than its early end (a nesting limit after a received `blocked`)
/// still never lets the retry approve.
#[tokio::test]
async fn a_cut_body_that_fails_to_decode_never_lets_a_retry_approve() {
    let anthropic = |args: &str| {
        format!(
            r#"{{"role":"assistant","stop_reason":"tool_use","content":[{{"type":"tool_use","id":"v","name":"submit_verdict","input":{args}}}]}}"#
        )
    };
    let blocked = anthropic(BLOCKED_ARGS);
    let nested = format!(
        r#"{},{{"type":"tool_use","id":"w","name":"read_file","input":{}"#,
        &blocked[..blocked.len() - 2],
        "[".repeat(200)
    );
    let wrong = retried_turn(
        BackendKind::Anthropic,
        Some(false),
        false,
        cut_after(&nested),
        whole(&anthropic(COMPLETE_ARGS)),
    )
    .await;
    assert_eq!(wrong, None);
}

/// Round 7 S3: an OpenAI stream cut between whole frames after the first
/// part of the tool's name never lets the retry approve.
#[tokio::test]
async fn a_stream_cut_after_part_of_the_name_never_lets_a_retry_approve() {
    let mut call = verdict_call_json("v", "");
    call["index"] = json!(0);
    call["function"]["name"] = json!("submit_");
    let frame = format!(
        "data: {}\n\n",
        json!({"choices":[{"index":0,"delta":{"role":"assistant","tool_calls":[call]}}]})
    );
    let wrong = retried_turn(
        BackendKind::Openai,
        None,
        false,
        http(&frame, "text/event-stream", 64),
        whole(&openai_whole(COMPLETE_ARGS)),
    )
    .await;
    assert_eq!(wrong, None);
}

/// Round 7 control: a retry after a request that received nothing, in a
/// later round than one that received a whole evidence read, still approves.
#[tokio::test]
async fn a_retry_that_received_nothing_still_approves() {
    let read = json!({"choices":[{"finish_reason":"tool_calls","message":{"role":"assistant",
        "tool_calls":[named_call_json("r", "read_file", "{\"path\":\"src/lib.rs\"}")]}}]});
    let (uri, server, served) = raw_server(vec![
        whole(&read.to_string()),
        String::new(),
        whole(&openai_whole(COMPLETE_ARGS)),
    ])
    .await;
    let turn = verdict_at(true, BackendKind::Openai, &uri, None, false).await;
    server.abort();
    assert_eq!(served.load(Ordering::SeqCst), 3);
    assert_eq!(turn.decision(), VerdictKind::Complete, "{:?}", turn.record);
}

/// A 429 with an error body, as an honest provider sends when it rate-limits.
fn rate_limited() -> String {
    let body = r#"{"error":{"type":"rate_limit_error","message":"slow down"}}"#;
    format!(
        "HTTP/1.1 429 Too Many Requests\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// Round 7b: no wire reads calls from a non-2xx body, so a 429 body then a
/// retried, valid `complete` approves on every wire.
#[tokio::test]
async fn a_rate_limit_body_then_a_retry_still_approves() {
    let ollama = format!(
        r#"{{"done":true,"done_reason":"stop","message":{{"role":"assistant","content":"","tool_calls":[{{"function":{{"name":"submit_verdict","arguments":{COMPLETE_ARGS}}}}}]}}}}"#
    );
    let anthropic = format!(
        r#"{{"role":"assistant","stop_reason":"tool_use","content":[{{"type":"tool_use","id":"v","name":"submit_verdict","input":{COMPLETE_ARGS}}}]}}"#
    );
    let anthropic_sse: String = anthropic_frames(Some("assistant"))
        .iter()
        .map(|f| format!("data: {f}\n\n"))
        .collect();
    let cases = [
        (BackendKind::Ollama, None, false, whole(&ollama)),
        (
            BackendKind::Anthropic,
            Some(false),
            false,
            whole(&anthropic),
        ),
        (
            BackendKind::Anthropic,
            Some(true),
            false,
            http(&anthropic_sse, "text/event-stream", 0),
        ),
        (
            BackendKind::Openai,
            None,
            false,
            whole(&openai_whole(COMPLETE_ARGS)),
        ),
        (
            BackendKind::Openai,
            None,
            true,
            whole(&responses_call(COMPLETE_ARGS, Some("completed"), "completed").to_string()),
        ),
    ];
    let mut wrong = Vec::new();
    for (kind, anthropic_stream, on_responses, retry) in cases {
        let (uri, server, served) = raw_server(vec![rate_limited(), retry]).await;
        let turn = verdict_at(true, kind, &uri, anthropic_stream, on_responses).await;
        server.abort();
        let served = served.load(Ordering::SeqCst);
        let decision = turn.decision();
        if served != 2 || decision != VerdictKind::Complete {
            wrong.push(format!(
                "{kind:?} stream {anthropic_stream:?} responses {on_responses}: \
                 {served} requests, decision {decision:?}, {:?}",
                turn.record
            ));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Round 7b control: a 2xx body cut mid-way, then retried, still blocks.
#[tokio::test]
async fn a_cut_success_body_then_a_retry_still_blocks() {
    let blocked = openai_whole(BLOCKED_ARGS);
    let wrong = retried_turn(
        BackendKind::Openai,
        None,
        false,
        cut_after(&blocked[..blocked.len() / 2]),
        whole(&openai_whole(COMPLETE_ARGS)),
    )
    .await;
    assert_eq!(wrong, None);
}

/// Round 6 B6: a provider error in the body outranks the verdict beside it,
/// on every whole-JSON wire that can carry both.
#[tokio::test]
async fn a_provider_error_beside_a_verdict_never_approves() {
    let ollama = json!({"done":true,"done_reason":"stop","error":"model crashed",
        "message":{"role":"assistant","content":"","tool_calls":[
            {"function":{"name":"submit_verdict","arguments":{"verdict":"complete","reason":"done"}}}]}});
    let anthropic = json!({"role":"assistant","stop_reason":"tool_use",
        "error":{"type":"overloaded_error","message":"overloaded"},
        "content":[{"type":"tool_use","id":"v","name":"submit_verdict",
            "input":{"verdict":"complete","reason":"done"}}]});
    let mut responses = responses_call(COMPLETE_ARGS, Some("completed"), "completed");
    responses["error"] = json!({"code":"server_error","message":"boom"});
    let mut submitted = Vec::new();
    for (kind, endpoint, body) in [
        (BackendKind::Ollama, "/api/chat", ollama),
        (BackendKind::Anthropic, "/v1/messages", anthropic),
        (BackendKind::Openai, "/v1/responses", responses),
    ] {
        let turn = wire_verdict(
            true,
            kind,
            endpoint,
            Some(false),
            ResponseTemplate::new(200).set_body_json(body),
        )
        .await;
        if !turn.record.as_ref().unwrap().submitted.is_empty()
            || turn.decision() == VerdictKind::Complete
        {
            submitted.push(endpoint);
        }
    }
    assert!(
        submitted.is_empty(),
        "a verdict ran beside an error: {submitted:?}"
    );
}

/// Round 6 S7: an output cap that cuts an ordinary evidence read keeps the
/// budget-recovery path; the reviewer is asked again and its verdict counts.
#[tokio::test]
async fn a_capped_evidence_read_is_recovered_not_refused() {
    let read = |status: &str| {
        json!({"type":"function_call","call_id":"r","name":"read_file",
            "arguments":"{\"path\":\"src/li","status":status})
    };
    let capped_responses = json!({"status":"incomplete",
        "incomplete_details":{"reason":"max_output_tokens"},"output":[read("in_progress")]});
    let capped_anthropic = json!({"role":"assistant","stop_reason":"max_tokens","content":[
        {"type":"tool_use","id":"r","name":"read_file","input":{"path":"src/lib.rs"}}]});
    let mut refused = Vec::new();
    let done_anthropic = json!({"role":"assistant","stop_reason":"tool_use","content":[
        {"type":"tool_use","id":"v","name":"submit_verdict",
            "input":{"verdict":"complete","reason":"done"}}]});
    for (kind, endpoint, capped, done) in [
        (
            BackendKind::Openai,
            "/v1/responses",
            capped_responses,
            responses_call(COMPLETE_ARGS, Some("completed"), "completed"),
        ),
        (
            BackendKind::Anthropic,
            "/v1/messages",
            capped_anthropic,
            done_anthropic,
        ),
    ] {
        let turn = wire_verdict(
            true,
            kind,
            endpoint,
            Some(false),
            then(
                ResponseTemplate::new(200).set_body_json(capped),
                ResponseTemplate::new(200).set_body_json(done),
            ),
        )
        .await;
        if turn.offered.len() != 2 || turn.decision() != VerdictKind::Complete {
            refused.push(format!(
                "{endpoint}: {} requests: {}",
                turn.offered.len(),
                turn.reply
            ));
        }
    }
    assert!(refused.is_empty(), "{refused:#?}");
}

/// Round 6 S8: the control for the Responses cases above. One completed call
/// is one submission and approves.
#[tokio::test]
async fn one_completed_responses_call_approves() {
    let turn = wire_verdict(
        true,
        BackendKind::Openai,
        "/v1/responses",
        None,
        ResponseTemplate::new(200).set_body_json(responses_call(
            COMPLETE_ARGS,
            Some("completed"),
            "completed",
        )),
    )
    .await;
    let record = turn.record.clone().unwrap();
    assert_eq!(record.attempts, 1);
    assert_eq!(
        record.submitted,
        [crate::agentic::shepherd::verdict_call::Submitted::Verdict {
            verdict: VerdictKind::Complete,
            reason: "done".to_string(),
        }]
    );
    assert_eq!(turn.decision(), VerdictKind::Complete);
}
