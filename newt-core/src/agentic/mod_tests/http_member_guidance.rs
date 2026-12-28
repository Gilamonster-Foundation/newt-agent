//! The host runs the project check after an edit-only member stops.

use super::*;

/// #3834. A promise to verify used to recommend a hidden editor and
/// demand another tool call even if the approved file was already fixed.
#[tokio::test]
async fn scoped_narration_keeps_both_reminders_within_the_assignment() {
    let _settings = default_loop_settings();
    let pending = "Let me verify the code and the result of the check.";
    for kind in [
        BackendKind::Openai,
        BackendKind::Ollama,
        BackendKind::Anthropic,
    ] {
        let server = MockServer::start().await;
        let response = match kind {
            BackendKind::Ollama => serde_json::json!({
                "message":{"role":"assistant","content":pending},"done":true
            }),
            BackendKind::Anthropic => serde_json::json!({
                "id":"msg_1","type":"message","role":"assistant","model":"test-model",
                "stop_reason":"end_turn","content":[{"type":"text","text":pending}],
                "usage":{"input_tokens":10,"output_tokens":5}
            }),
            _ => {
                serde_json::json!({"choices":[{"message":{"role":"assistant","content":pending},"finish_reason":"stop"}]})
            }
        };
        let replies = ResponseTemplate::new(200).set_body_json(&response);
        let stream = crate::agentic::anthropic_loop_tests::sse_text_reply(&[pending], 10, 5);
        let anthropic = matches!(kind, BackendKind::Anthropic);
        Mock::given(method("POST"))
            .respond_with(move |request: &Request| {
                if anthropic && body_json(request)["stream"] == true {
                    stream.clone()
                } else {
                    replies.clone()
                }
            })
            .mount(&server)
            .await;
        let (uri, messages, caveats) = (server.uri(), msgs(), Caveats::top());
        let mut c = ctx(&uri, &messages, &caveats);
        c.kind = kind;
        c.narration_nudge_cap = 2;
        c.exposure = c.exposure.with_member_writes(
            crate::agentic::shepherd::MemberWrites::new(["src/parser.rs".to_string()]).unwrap(),
        );
        chat_complete(c, &mut NoMcp).await.expect("bounded member");
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 3);
        // #3834. Member instructions must agree with the reduced
        // writer schema on the initial request and after each reminder.
        for r in &requests {
            assert!(!body_json(r).to_string().contains("copy_from"), "{kind:?}");
        }
        for r in &requests[1..] {
            let body = body_json(r);
            let retry = body["messages"].as_array().unwrap().last().unwrap()["content"].to_string();
            assert!(retry.contains(compress::LOOP_GUIDANCE_PREFIX));
            assert!(!retry.contains("edit_file"));
            assert!(!retry.contains("nothing actually happened"));
            assert!(!retry.contains("exactly one tool call"));
            assert!(retry.contains("stop and report"));
            assert!(retry.contains("approved paths"));
        }
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 23:21 EST | Date: 2026-12-27
