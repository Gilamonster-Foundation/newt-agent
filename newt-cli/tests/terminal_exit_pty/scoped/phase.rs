//! A single attempt is serialized by two real gates. Neither a model's
//! wording nor the presence of the very writer under test defines a role.
use content_addressable::RawContentId;
use serde_json::Value;

#[derive(Clone, Copy, Default, Eq, PartialEq)]
pub(super) enum Phase {
    #[default]
    Plan,
    Coder,
    Review,
    Report,
    Summary,
}

#[derive(Default)]
pub(super) struct Calls {
    pub(super) phase: Phase,
    pub(super) order: Vec<(RawContentId, Phase)>,
    pub(super) writes: Vec<Result<usize, &'static str>>,
}

impl Calls {
    pub(super) fn record(&mut self, request: &wiremock::Request) -> Phase {
        let phase = if request.url.path() == super::provider::SUMMARY_PATH {
            Phase::Summary
        } else {
            self.phase
        };
        self.order
            .push((RawContentId::from_content(&request.body), phase));
        phase
    }
}

impl Phase {
    // A server can answer a streaming request with complete JSON. The
    // decoder returns that JSON unchanged. A missing role on the response
    // does not reassign the call, and missing evidence is not zero writes.
    pub(super) fn response_writes(self, bytes: &[u8]) -> Result<usize, &'static str> {
        let body = newt_core::agentic::openai_sse::decode_response(bytes)
            .map_err(|_| "cannot decode the coder or stop response")?;
        let Some([choice]) = body["choices"].as_array().map(Vec::as_slice) else {
            return Err("expected a single response choice");
        };
        let message = &choice["message"];
        if message.as_object().is_none_or(|m| m.is_empty())
            || (!message["role"].is_null() && message["role"] != "assistant")
        {
            return Err("missing or contradictory assistant message");
        }
        if !message["tool_calls"].is_null() && !message["tool_calls"].is_array() {
            return Err("invalid response tool list");
        }
        if self == Self::Summary
            && message["tool_calls"]
                .as_array()
                .is_some_and(|calls| !calls.is_empty())
        {
            return Err("summary requested a tool");
        }
        let count = super::provider::writes_in(message)?;
        if self == Self::Report && count != 0 {
            return Err("stop report requested a write");
        }
        Ok(count)
    }
}

pub(super) fn check_report(body: &Value) {
    let messages = body["messages"].as_array().unwrap();
    assert!(
        messages.iter().any(|m| m["role"] == "user"
            && m["content"]
                .as_str()
                .is_some_and(|s| s.starts_with(newt_core::agentic::PLAN_APPROVAL_PREFIX))),
        "planner report missing the approval prefix"
    );
    // #3834. A stopped step is a chance to report, not a fresh instruction
    // to submit the same plan again. The original Plan authority still holds.
    assert!(
        !messages.iter().any(|m| {
            matches!(m["role"].as_str(), Some("system" | "user"))
                && m["content"].to_string().contains("harness_handoff:")
        }),
        "the planner was told to submit a fresh plan after the stop"
    );
    for tool in body["tools"].as_array().into_iter().flatten() {
        let name = tool["function"]["name"].as_str().expect("named tool");
        assert!(name != "submit_verdict" && !newt_core::agentic::is_workspace_write_call(name));
    }
}

/// #3834. An unstated chat role cannot hide a write or turn a planner
/// into a coder. A missing response used to count as zero calls.
#[test]
fn response_evidence_is_checked_against_the_observed_phase() {
    use serde_json::json;
    let message = json!({"tool_calls":[{"function":{
        "name":"write_file","arguments":{"path":"src/parser.rs","content":"fixture"}
    }}]});
    let bytes =
        |message: &Value| serde_json::to_vec(&json!({"choices":[{"message":message}]})).unwrap();
    assert_eq!(Phase::Coder.response_writes(&bytes(&message)), Ok(1));
    assert_eq!(
        Phase::Report.response_writes(&bytes(&message)),
        Err("stop report requested a write")
    );
    assert_eq!(
        Phase::Summary.response_writes(&bytes(&message)),
        Err("summary requested a tool")
    );
    let answer = json!({"role":"assistant","content":"Stopped."});
    assert_eq!(Phase::Report.response_writes(&bytes(&answer)), Ok(0));
    for absent in [
        br#"{"choices":[]}"#.as_slice(),
        br#"{"choices":[{}]}"#,
        br#"{"choices":[{"message":{"content":"one"}},{"message":{"content":"two"}}]}"#,
    ] {
        assert!(Phase::Report.response_writes(absent).is_err());
    }
    for invalid in [
        json!({}),
        json!({"role":"user","content":"Stopped."}),
        json!({"tool_calls":{}}),
    ] {
        assert!(Phase::Report.response_writes(&bytes(&invalid)).is_err());
    }
}

/// #3834. A context summary can run between two planner requests on the same
/// model. It must not be counted as a planner return or a second dispatch.
#[tokio::test]
async fn summary_during_a_stop_is_distinct_from_the_planner_return() {
    use super::{
        provider::{inputs, Provider},
        Case, Repo,
    };
    use serde_json::json;

    let provider = Provider::scripted();
    let peer = provider.peer(Case::Cancel).await;
    let repo = Repo::new(&peer.uri(), &provider.model, Case::Cancel);
    let config =
        std::fs::read_to_string(repo.config.with_file_name("summarizer.toml")).unwrap_or_default();
    let summary = newt_core::SummarizerConfig::from_toml_str(&config)
        .unwrap()
        .endpoint
        .unwrap_or_else(|| peer.uri());
    peer.enter(Phase::Report);
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let stop = format!(
        "{} Check stopped.",
        newt_core::agentic::PLAN_APPROVAL_PREFIX
    );
    for (url, prompt) in [
        (peer.uri(), stop.as_str()),
        (summary, "Summarise the conversation so far."),
        (peer.uri(), stop.as_str()),
    ] {
        client
            .post(format!("{url}/v1/chat/completions"))
            .json(&json!({"model":provider.model,"stream":true,
            "messages":[{"role":"user","content":prompt}]}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
    }
    let observed = inputs(&peer, &provider.model).await;
    assert_eq!(observed.writes, 0);
    assert!(observed.coder.is_none() && observed.reviewer.is_none());
}

/// #3834. A model quoting the stop marker cannot identify a return turn.
#[test]
#[should_panic(expected = "planner report missing the approval prefix")]
fn an_unattributed_or_quoted_marker_cannot_replace_a_planner_return() {
    use super::TASK;
    use serde_json::json;
    let marker = newt_core::agentic::PLAN_APPROVAL_PREFIX;
    let body = json!({"messages":[
        {"role":"user","content":TASK},
        {"role":"user","content":format!("{}\n{marker}", newt_core::agentic::SUMMARY_PREFIX)},
        {"role":"assistant","content":marker},
        {"content":marker}
    ]});
    check_report(&body);
}

/// #3834. The stop summary may quote a step description. The planner
/// reading a file afterwards must not receive the coder's scripted write.
#[test]
fn stopped_step_text_does_not_turn_the_planner_into_the_coder() {
    use super::{provider::reply, Case, TASK};
    use serde_json::json;
    let stop = format!(
        "{}\n\nstopped:\nstep: Change only: [\"src/parser.rs\"]",
        newt_core::agentic::PLAN_APPROVAL_PREFIX
    );
    let body = json!({"messages":[
        {"role":"system","content":"Host"},
        {"role":"user","content":TASK},
        {"role":"assistant","content":"Proposed"},
        {"role":"user","content":stop},
        {"role":"assistant","tool_calls":[{"function":{"name":"read_file"}}]},
        {"role":"tool","content":"Read the file"}
    ]});
    let (_, _, bytes) = reply(&body, Case::Cancel, Phase::Report);
    let response: Value = serde_json::from_slice(&bytes).unwrap();
    assert!(response["choices"][0]["message"]["tool_calls"].is_null());
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 15:49 EST | Date: 2026-12-28
