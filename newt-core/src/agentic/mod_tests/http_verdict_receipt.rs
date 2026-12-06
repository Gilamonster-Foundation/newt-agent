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
/// repeats.
async fn raw_server(responses: Vec<String>) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let uri = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        for i in 0.. {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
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
    (uri, server)
}

/// A 200 whose body decodes whole but whose connection closes before the
/// advertised length: a retryable read error after the verdict was received.
fn cut_after(body: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len() + 64
    )
}

fn whole(body: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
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
        let (uri, server) = raw_server(vec![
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
