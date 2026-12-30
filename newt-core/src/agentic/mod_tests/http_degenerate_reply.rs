//! #3370: exact non-answers use the empty-reply retry without echoing themselves.
use super::*;
use crate::agentic::smart_harness::{AdjudicationSettings, SmartHarness};

const WIRES: [&str; 4] = ["ollama", "openai", "anthropic", "responses"];
const DEGENERATE: &str = "No response requested.";
const ANSWER: &str = "The answer is 42.";

fn response(wire: &str, text: &str, tool: bool) -> serde_json::Value {
    let call = serde_json::json!({"id":"call_1", "type":"function",
        "function":{"name":"resume_context", "arguments":"{}"}});
    match wire {
        "ollama" => {
            let mut message = serde_json::json!({"role":"assistant", "content":text});
            if tool {
                message["tool_calls"] = serde_json::json!([
                    {"function":{"name":"resume_context", "arguments":{}}}]);
            }
            serde_json::json!({"message":message, "done":true,
                "prompt_eval_count":10, "eval_count":5})
        }
        "anthropic" => {
            let mut content = vec![serde_json::json!({"type":"text", "text":text})];
            if tool {
                content.push(serde_json::json!({"type":"tool_use", "id":"call_1",
                    "name":"resume_context", "input":{}}));
            }
            serde_json::json!({"id":"msg_1", "type":"message", "role":"assistant",
                "content":content, "stop_reason":if tool {"tool_use"} else {"end_turn"},
                "usage":{"input_tokens":10, "output_tokens":5}})
        }
        "responses" => {
            let mut output = vec![serde_json::json!({"type":"message", "role":"assistant",
                "content":[{"type":"output_text", "text":text}]})];
            if tool {
                output.push(serde_json::json!({"type":"function_call", "id":"fc_1",
                    "call_id":"call_1", "name":"resume_context", "arguments":"{}"}));
            }
            serde_json::json!({"id":"resp_1", "status":"completed", "output":output,
                "usage":{"input_tokens":10, "output_tokens":5}})
        }
        _ => {
            let mut message = serde_json::json!({"role":"assistant", "content":text});
            if tool {
                message["tool_calls"] = serde_json::json!([call]);
            }
            serde_json::json!({"choices":[{"message":message,
                "finish_reason":if tool {"tool_calls"} else {"stop"}}],
                "usage":{"prompt_tokens":10, "completion_tokens":5}})
        }
    }
}

async fn run(
    wire: &str,
    replies: Vec<serde_json::Value>,
    messages: &[MemMessage],
    cap: usize,
    smart: bool,
) -> (String, Option<crate::TurnEndReason>, Vec<Request>) {
    let _settings = default_loop_settings();
    let server = MockServer::start().await;
    let calls = AtomicUsize::new(0);
    Mock::given(method("POST"))
        .respond_with(move |req: &Request| {
            let i = calls.fetch_add(1, Ordering::SeqCst).min(replies.len() - 1);
            let reply = &replies[i];
            if is_stream(req) && reply["type"] == "message" {
                let mut frames = vec![serde_json::json!({"type":"message_start", "message":reply})];
                for (index, block) in reply["content"].as_array().unwrap().iter().enumerate() {
                    frames.push(serde_json::json!({"type":"content_block_start", "index":index,
                        "content_block":block}));
                    let delta = if block["type"] == "tool_use" {
                        serde_json::json!({"type":"input_json_delta", "partial_json":block["input"].to_string()})
                    } else {
                        serde_json::json!({"type":"text_delta", "text":block["text"]})
                    };
                    frames.push(serde_json::json!({"type":"content_block_delta", "index":index, "delta":delta}));
                    frames.push(serde_json::json!({"type":"content_block_stop", "index":index}));
                }
                frames.push(serde_json::json!({"type":"message_delta",
                    "delta":{"stop_reason":reply["stop_reason"]}, "usage":reply["usage"]}));
                frames.push(serde_json::json!({"type":"message_stop"}));
                let body: String = frames.iter().map(|frame| format!("data: {frame}\n\n")).collect();
                return ResponseTemplate::new(200).set_body_raw(body, "text/event-stream");
            }
            ResponseTemplate::new(200).set_body_json(reply)
        })
        .mount(&server)
        .await;
    let harness = SmartHarness::new(
        agent_harness::Session::new(crate::test_guard::unbudgeted_session_config()).unwrap(),
        Arc::new(|_| Box::pin(async { Ok(("\"answer\"".into(), None)) })),
        AdjudicationSettings::default(),
    )
    .unwrap();
    let (uri, caveats) = (server.uri(), Caveats::top());
    let mut end = None;
    let mut c = ctx(&uri, messages, &caveats);
    c.kind = match wire {
        "ollama" => BackendKind::Ollama,
        "anthropic" => BackendKind::Anthropic,
        _ => BackendKind::Openai,
    };
    c.task = messages
        .iter()
        .rev()
        .find(|message| message.role == crate::Role::User)
        .map_or("", |message| message.content.as_str());
    c.max_tool_rounds = cap;
    c.narration_nudge_cap = 0;
    c.action_nudges = false;
    c.end_reason = Some(&mut end);
    c.smart_harness = smart.then_some(&harness);
    let (reply, streamed, usage, _) = if wire == "responses" {
        openai_responses_complete(c, &mut NoMcp).await
    } else {
        chat_complete(c, &mut NoMcp).await
    }
    .unwrap();
    let requests = server.received_requests().await.unwrap();
    assert!(!streamed);
    assert_eq!(
        usage
            .unwrap_or_else(|| panic!("missing usage on {wire}"))
            .output_tokens,
        5 * requests.len() as u32
    );
    (reply, end, requests)
}

#[tokio::test]
async fn degenerate_reply_recovers_on_every_wire_without_echoing_rejected_answer() {
    for wire in WIRES {
        for smart in [false, true] {
            let (reply, end, requests) = run(
                wire,
                vec![
                    response(wire, DEGENERATE, false),
                    response(wire, ANSWER, false),
                ],
                &msgs(),
                8,
                smart,
            )
            .await;
            assert_eq!(
                crate::agentic::model_explanation(&reply),
                ANSWER,
                "{wire}, smart={smart}"
            );
            assert_eq!(end, Some(crate::TurnEndReason::Completed), "{wire}");
            assert_eq!(requests.len(), 2, "{wire}");
            let retry = body_json(&requests[1]).to_string();
            assert!(retry.contains("do the thing"), "{wire}: {retry}");
            assert!(!retry.contains(DEGENERATE), "{wire}: {retry}");
            assert!(retry.contains("no usable answer"), "{wire}: {retry}");
        }
    }
}

#[tokio::test]
async fn tool_narration_with_a_normal_stop_cannot_be_accepted_as_completed() {
    let text = generation_repetition::looping_prose();
    for wire in WIRES {
        let (reply, end, requests) = run(
            wire,
            vec![response(wire, &text, false), response(wire, ANSWER, false)],
            &msgs(),
            8,
            false,
        )
        .await;
        assert_eq!(requests.len(), 2, "{wire}");
        assert!(!body_json(&requests[1])
            .to_string()
            .contains("I need to stop this"));
        assert_eq!(crate::agentic::model_explanation(&reply), ANSWER, "{wire}");
        assert_eq!(end, Some(crate::TurnEndReason::Completed), "{wire}");
    }
}

#[tokio::test]
async fn degenerate_reply_exhaustion_is_bounded_and_never_accepted() {
    for wire in WIRES {
        for cap in [1, 8] {
            let (reply, end, requests) = run(
                wire,
                vec![response(wire, DEGENERATE, false)],
                &msgs(),
                cap,
                false,
            )
            .await;
            assert_eq!(requests.len(), cap.min(3), "{wire}");
            assert_eq!(end, Some(crate::TurnEndReason::Empty), "{wire}: {reply}");
            assert!(reply.contains("no usable answer"), "{wire}: {reply}");
            assert!(
                crate::agentic::model_explanation(&reply).is_empty(),
                "{wire}"
            );
            assert!(!reply.contains(DEGENERATE), "{wire}: {reply}");
            for request in requests {
                assert!(
                    !body_json(&request).to_string().contains(DEGENERATE),
                    "{wire}"
                );
            }
        }
    }
}

#[tokio::test]
async fn degenerate_reply_containing_sentence_is_untouched_on_every_wire() {
    let text = "The log says No response requested. That is the bug.";
    for wire in WIRES {
        let (reply, _, requests) =
            run(wire, vec![response(wire, text, false)], &msgs(), 8, false).await;
        assert_eq!(crate::agentic::model_explanation(&reply), text, "{wire}");
        assert_eq!(requests.len(), 1, "{wire}");
    }
}

#[tokio::test]
async fn degenerate_reply_with_tool_call_preserves_tool_exchange_on_every_wire() {
    for wire in WIRES {
        let (reply, _, requests) = run(
            wire,
            vec![
                response(wire, DEGENERATE, true),
                response(wire, ANSWER, false),
            ],
            &msgs(),
            8,
            false,
        )
        .await;
        assert_eq!(crate::agentic::model_explanation(&reply), ANSWER, "{wire}");
        assert_eq!(requests.len(), 2, "{wire}");
        let retry = body_json(&requests[1]).to_string();
        assert!(retry.contains("resume_context"), "{wire}: {retry}");
        assert!(!retry.contains("no usable answer"), "{wire}: {retry}");
        assert!(
            retry.contains("tool_result")
                || retry.contains("function_call_output")
                || retry.contains("\"role\":\"tool\""),
            "{wire}: {retry}"
        );
    }
}

#[tokio::test]
async fn degenerate_reply_without_a_request_is_not_retried() {
    for wire in WIRES {
        let messages = [MemMessage::system("You are a test.")];
        let (reply, _, requests) = run(
            wire,
            vec![response(wire, DEGENERATE, false)],
            &messages,
            8,
            false,
        )
        .await;
        assert_eq!(
            crate::agentic::model_explanation(&reply),
            DEGENERATE,
            "{wire}"
        );
        assert_eq!(requests.len(), 1, "{wire}");
    }
}

#[tokio::test]
async fn degenerate_reply_shares_the_ollama_empty_retry_budget() {
    let (reply, end, requests) = run(
        "ollama",
        vec![
            response("ollama", "", false),
            response("ollama", DEGENERATE, false),
        ],
        &msgs(),
        8,
        false,
    )
    .await;
    assert_eq!(requests.len(), 3);
    assert_eq!(end, Some(crate::TurnEndReason::Empty));
    assert!(reply.contains("no usable answer"));
    for request in requests {
        assert!(!body_json(&request).to_string().contains(DEGENERATE));
    }
}
