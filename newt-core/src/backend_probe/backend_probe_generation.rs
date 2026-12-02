#[allow(unused_imports)]
use super::*;

/// The `anthropic-version` header value both the probe and the `/v1/messages`
/// transport send. ONE const so the two can never drift.
pub const ANTHROPIC_VERSION: &str = "2023-06-01";

pub(super) const MAX_GENERATION_PROBE_BODY_BYTES: usize = 64 * 1024;

pub(super) async fn read_generation_probe_body(
    mut response: reqwest::Response,
) -> Result<(reqwest::StatusCode, Vec<u8>), GenerationFailure> {
    let status = response.status();
    if response
        .content_length()
        .is_some_and(|length| length > MAX_GENERATION_PROBE_BODY_BYTES as u64)
    {
        return Err(GenerationFailure::ResponseTooLarge);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| GenerationFailure::Transport)?
    {
        if body.len().saturating_add(chunk.len()) > MAX_GENERATION_PROBE_BODY_BYTES {
            return Err(GenerationFailure::ResponseTooLarge);
        }
        body.extend_from_slice(&chunk);
    }
    Ok((status, body))
}

pub(super) fn auth_rejection(status: reqwest::StatusCode) -> Option<GenerationCheck> {
    matches!(
        status,
        reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN
    )
    .then(|| GenerationCheck::Rejected(status.as_u16()))
}

/// Result of a minimal real generation request used to gate setup. Model
/// catalogs are discovery only: they can be public even when generation is
/// not authorized.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GenerationCheck {
    Accepted(Option<OpenAiApiSurface>),
    Rejected(u16),
    Unverified(GenerationFailure),
}

/// Terminal-safe reason why a generation probe could not verify an endpoint.
///
/// Provider response bodies and transport error strings never cross this type
/// boundary, so an echoed bearer token, refusal, or control sequence cannot be
/// rendered by setup diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GenerationFailure {
    Transport,
    ResponseTooLarge,
    HttpStatus(u16),
    InvalidJson,
    InvalidEnvelope,
    InvalidResponsesPayload,
    UnsupportedBackend,
}

impl std::fmt::Display for GenerationFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Transport => formatter.write_str("the generation request or response failed"),
            Self::ResponseTooLarge => formatter.write_str("the generation response was too large"),
            Self::HttpStatus(status) => {
                write!(
                    formatter,
                    "HTTP {status} did not accept the generation request"
                )
            }
            Self::InvalidJson => formatter.write_str("the generation response was not valid JSON"),
            Self::InvalidEnvelope => {
                formatter.write_str("the generation response had no valid output envelope")
            }
            Self::InvalidResponsesPayload => {
                formatter.write_str("the Responses generation payload was unusable")
            }
            Self::UnsupportedBackend => {
                formatter.write_str("this backend does not use an HTTP generation probe")
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum RequiredEnvelope {
    OllamaMessage,
    OpenAiChoices,
    AnthropicContent,
}

pub(super) fn classify_generation_response(
    status: reqwest::StatusCode,
    body: &[u8],
    required: RequiredEnvelope,
    api: Option<OpenAiApiSurface>,
) -> GenerationCheck {
    if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
        return GenerationCheck::Rejected(status.as_u16());
    }
    if !status.is_success() {
        return GenerationCheck::Unverified(GenerationFailure::HttpStatus(status.as_u16()));
    }
    let parsed: serde_json::Value = match serde_json::from_slice(body) {
        Ok(value) => value,
        Err(_) => {
            return GenerationCheck::Unverified(GenerationFailure::InvalidJson);
        }
    };
    let valid = match required {
        RequiredEnvelope::OllamaMessage => {
            parsed["message"].is_object()
                && (parsed["message"]["content"].is_string()
                    || parsed["message"]["tool_calls"].is_array())
        }
        RequiredEnvelope::OpenAiChoices => parsed["choices"]
            .as_array()
            .and_then(|choices| choices.first())
            .is_some_and(|choice| {
                let message = &choice["message"];
                message["content"].is_string()
                    || message["reasoning"].is_string()
                    || message["reasoning_content"].is_string()
                    || message["tool_calls"]
                        .as_array()
                        .is_some_and(|calls| !calls.is_empty())
            }),
        RequiredEnvelope::AnthropicContent => parsed["content"]
            .as_array()
            .is_some_and(|items| !items.is_empty()),
    };
    if valid {
        GenerationCheck::Accepted(api)
    } else {
        GenerationCheck::Unverified(GenerationFailure::InvalidEnvelope)
    }
}

pub(super) fn openai_chat_probe_body(model: &str, modern_budget: bool) -> serde_json::Value {
    let mut body = serde_json::json!({
        "model": model,
        "messages": [{"role": "user", "content": "Reply with OK."}],
        "stream": false,
    });
    let budget = if modern_budget {
        "max_completion_tokens"
    } else {
        "max_tokens"
    };
    body[budget] = serde_json::json!(8);
    body
}

pub(super) fn rejects_legacy_max_tokens(status: reqwest::StatusCode, body: &[u8]) -> bool {
    if !matches!(status.as_u16(), 400 | 422) {
        return false;
    }
    let text = String::from_utf8_lossy(body).to_ascii_lowercase();
    text.contains("max_tokens")
        && [
            "unsupported",
            "not supported",
            "unknown",
            "unrecognized",
            "unexpected",
            "deprecated",
        ]
        .iter()
        .any(|needle| text.contains(needle))
}

pub(super) async fn send_openai_chat_probe(
    client: &reqwest::Client,
    base: &str,
    model: &str,
    api_key: Option<&str>,
    modern_budget: bool,
) -> Result<(reqwest::StatusCode, Vec<u8>), GenerationCheck> {
    let mut request = client
        .post(format!("{base}/v1/chat/completions"))
        .json(&openai_chat_probe_body(model, modern_budget));
    if let Some(key) = api_key.filter(|key| !key.trim().is_empty()) {
        request = request.bearer_auth(key);
    }
    let response = request
        .send()
        .await
        .map_err(|_| GenerationCheck::Unverified(GenerationFailure::Transport))?;
    if let Some(rejected) = auth_rejection(response.status()) {
        return Err(rejected);
    }
    read_generation_probe_body(response)
        .await
        .map_err(GenerationCheck::Unverified)
}

pub(super) fn classify_responses_generation(
    status: reqwest::StatusCode,
    body: &[u8],
) -> GenerationCheck {
    if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
        return GenerationCheck::Rejected(status.as_u16());
    }
    if !status.is_success() {
        return GenerationCheck::Unverified(GenerationFailure::HttpStatus(status.as_u16()));
    }
    let parsed: serde_json::Value = match serde_json::from_slice(body) {
        Ok(value) => value,
        Err(_) => {
            return GenerationCheck::Unverified(GenerationFailure::InvalidJson);
        }
    };
    // A deliberately tiny probe budget can end a real Responses generation as
    // `incomplete/max_output_tokens`. Treat that as authentication evidence only
    // when the partial body would otherwise be a usable, non-refusal response.
    // Re-running the ONE fail-closed decoder with a synthetic terminal status
    // preserves its top-level-error/refusal/recognized-output invariants instead
    // of accepting any arbitrary non-empty `output` array.
    let mut decodable = parsed.clone();
    if parsed["status"] == "incomplete"
        && parsed["incomplete_details"]["reason"] == "max_output_tokens"
    {
        decodable["status"] = serde_json::Value::String("completed".into());
    }
    match crate::responses_wire::decode_response(&decodable) {
        Ok(_) => GenerationCheck::Accepted(Some(OpenAiApiSurface::Responses)),
        Err(_) => GenerationCheck::Unverified(GenerationFailure::InvalidResponsesPayload),
    }
}

pub(super) async fn send_responses_generation_probe(
    request: reqwest::RequestBuilder,
    api_key: Option<&str>,
) -> GenerationCheck {
    let request = match api_key.filter(|key| !key.trim().is_empty()) {
        Some(key) => request.bearer_auth(key),
        None => request,
    };
    match request.send().await {
        Ok(response) => {
            if let Some(rejected) = auth_rejection(response.status()) {
                return rejected;
            }
            match read_generation_probe_body(response).await {
                Ok((status, body)) => classify_responses_generation(status, &body),
                Err(error) => GenerationCheck::Unverified(error),
            }
        }
        Err(_) => GenerationCheck::Unverified(GenerationFailure::Transport),
    }
}

pub(super) async fn send_generation_probe(
    request: reqwest::RequestBuilder,
    api_key: Option<&str>,
    required: RequiredEnvelope,
    api: Option<OpenAiApiSurface>,
) -> GenerationCheck {
    let request = match api_key.filter(|key| !key.trim().is_empty()) {
        Some(key) => request.bearer_auth(key),
        None => request,
    };
    match request.send().await {
        Ok(response) => {
            if let Some(rejected) = auth_rejection(response.status()) {
                return rejected;
            }
            match read_generation_probe_body(response).await {
                Ok((status, body)) => classify_generation_response(status, &body, required, api),
                Err(error) => GenerationCheck::Unverified(error),
            }
        }
        Err(_) => GenerationCheck::Unverified(GenerationFailure::Transport),
    }
}

/// Verify a selected endpoint/model with a minimal real generation request.
/// `api = None` auto-negotiates an OpenAI-compatible endpoint by trying Chat
/// Completions first and Responses only when Chat is absent or explicitly
/// redirects to Responses.
pub async fn verify_generation(
    client: &reqwest::Client,
    kind: BackendKind,
    api: Option<OpenAiApiSurface>,
    endpoint: &str,
    model: &str,
    api_key: Option<&str>,
) -> GenerationCheck {
    let base = endpoint.trim_end_matches('/');
    match kind {
        BackendKind::Ollama => {
            let body = serde_json::json!({
                "model": model,
                "messages": [{"role": "user", "content": "hello"}],
                "stream": false,
                "options": {"num_predict": 1},
            });
            send_generation_probe(
                client.post(format!("{base}/api/chat")).json(&body),
                api_key,
                RequiredEnvelope::OllamaMessage,
                None,
            )
            .await
        }
        BackendKind::Openai => {
            if api != Some(OpenAiApiSurface::Responses) {
                let (mut status, mut body) =
                    match send_openai_chat_probe(client, base, model, api_key, false).await {
                        Ok(result) => result,
                        Err(result) => return result,
                    };
                if rejects_legacy_max_tokens(status, &body) {
                    (status, body) =
                        match send_openai_chat_probe(client, base, model, api_key, true).await {
                            Ok(result) => result,
                            Err(result) => return result,
                        };
                }
                if status.is_success() || api == Some(OpenAiApiSurface::ChatCompletions) {
                    return classify_generation_response(
                        status,
                        &body,
                        RequiredEnvelope::OpenAiChoices,
                        Some(OpenAiApiSurface::ChatCompletions),
                    );
                }
                let text = String::from_utf8_lossy(&body);
                if status != reqwest::StatusCode::NOT_FOUND && !is_responses_only_error(&text) {
                    return classify_generation_response(
                        status,
                        &body,
                        RequiredEnvelope::OpenAiChoices,
                        Some(OpenAiApiSurface::ChatCompletions),
                    );
                }
            }
            let body = crate::responses_wire::generation_probe_body(model);
            send_responses_generation_probe(
                client.post(format!("{base}/v1/responses")).json(&body),
                api_key,
            )
            .await
        }
        BackendKind::Anthropic => {
            let body = serde_json::json!({
                "model": model,
                "messages": [{"role": "user", "content": "hello"}],
                "max_tokens": 1,
            });
            let request = client
                .post(format!("{base}/v1/messages"))
                .header("anthropic-version", ANTHROPIC_VERSION)
                .json(&body);
            let request = match api_key.filter(|key| !key.trim().is_empty()) {
                Some(key) => request.header("x-api-key", key),
                None => request,
            };
            match request.send().await {
                Ok(response) => {
                    if let Some(rejected) = auth_rejection(response.status()) {
                        return rejected;
                    }
                    match read_generation_probe_body(response).await {
                        Ok((status, body)) => classify_generation_response(
                            status,
                            &body,
                            RequiredEnvelope::AnthropicContent,
                            None,
                        ),
                        Err(error) => GenerationCheck::Unverified(error),
                    }
                }
                Err(_) => GenerationCheck::Unverified(GenerationFailure::Transport),
            }
        }
        BackendKind::Embedded => GenerationCheck::Unverified(GenerationFailure::UnsupportedBackend),
    }
}
