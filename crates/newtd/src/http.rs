//! OpenAI-compatible role selection for an operator-configured vLLM catalog.

use crate::catalog::Catalog;
use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::middleware::{from_fn_with_state, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use subtle::ConstantTimeEq;

const MAX_REQUEST_BYTES: usize = 8 * 1024 * 1024;

struct Service {
    catalog: Catalog,
    client: reqwest::Client,
    token: String,
}

pub(crate) fn router(catalog: Catalog, token: String) -> anyhow::Result<Router> {
    anyhow::ensure!(
        !token.is_empty() && token.bytes().all(|b| b.is_ascii_graphic()),
        "NEWTD_TOKEN must be a non-empty ASCII bearer credential without whitespace"
    );
    let state = Arc::new(Service {
        catalog,
        token,
        client: reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(300))
            .build()?,
    });

    Ok(Router::new()
        .route("/v1/models", get(models))
        .route("/v1/chat/completions", post(chat))
        .route("/control/v1/plans", post(plan))
        .layer(DefaultBodyLimit::max(MAX_REQUEST_BYTES))
        .route_layer(from_fn_with_state(Arc::clone(&state), authenticate))
        .with_state(state))
}

async fn authenticate(State(state): State<Arc<Service>>, req: Request, next: Next) -> Response {
    let mut headers = req.headers().get_all(header::AUTHORIZATION).iter();
    let credentials = headers
        .next()
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split_once(' '));
    if headers.next().is_none()
        && credentials.is_some_and(|(scheme, token)| {
            scheme.eq_ignore_ascii_case("Bearer")
                && bool::from(token.as_bytes().ct_eq(state.token.as_bytes()))
        })
    {
        return next.run(req).await;
    }
    let mut response = error(
        StatusCode::UNAUTHORIZED,
        "a valid bearer credential is required",
    );
    response
        .headers_mut()
        .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    response
}

fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": { "message": message } }))).into_response()
}

async fn models(State(state): State<Arc<Service>>) -> Json<Value> {
    let items: Vec<_> = state
        .catalog
        .roles()
        .map(|role| json!({"id":role,"object":"model","created":0,"owned_by":"newtd"}))
        .collect();
    Json(json!({"object":"list","data":items}))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PlanRequest {
    roles: Vec<String>,
}

async fn plan(State(state): State<Arc<Service>>, Json(request): Json<PlanRequest>) -> Response {
    match state.catalog.plan(&request.roles) {
        Ok(result) => Json(result).into_response(),
        Err(reason) => error(StatusCode::BAD_REQUEST, &reason.to_string()),
    }
}

async fn chat(State(state): State<Arc<Service>>, Json(mut body): Json<Value>) -> Response {
    let Some(role) = body.get("model").and_then(Value::as_str) else {
        return error(StatusCode::BAD_REQUEST, "model must name a configured role");
    };
    let Some(target) = state.catalog.resolve(role) else {
        return error(StatusCode::NOT_FOUND, "unknown role");
    };
    body["model"] = Value::String(target.model.clone());
    let upstream = match state
        .client
        .post(target.endpoint.clone())
        .header(header::ACCEPT_ENCODING, "identity")
        .json(&body)
        .send()
        .await
    {
        Ok(response) => response,
        Err(_) => return error(StatusCode::BAD_GATEWAY, "worker is unavailable"),
    };
    let status = upstream.status();
    if !status.is_success() {
        let status = if status.is_client_error() || status.is_server_error() {
            status
        } else {
            StatusCode::BAD_GATEWAY
        };
        return error(status, "worker rejected the completion");
    }
    let media_type = upstream
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .map(str::trim);
    let content_type = match media_type {
        Some(value) if value.eq_ignore_ascii_case("text/event-stream") => "text/event-stream",
        Some(value) if value.eq_ignore_ascii_case("application/json") => "application/json",
        _ => {
            return error(
                StatusCode::BAD_GATEWAY,
                "worker returned an unexpected content type",
            )
        }
    };
    if upstream
        .headers()
        .get(header::CONTENT_ENCODING)
        .is_some_and(|v| v != "identity")
    {
        return error(
            StatusCode::BAD_GATEWAY,
            "worker returned an unexpected content encoding",
        );
    }
    (
        status,
        [
            (header::CONTENT_TYPE, content_type),
            (header::CACHE_CONTROL, "no-store"),
        ],
        Body::from_stream(upstream.bytes_stream()),
    )
        .into_response()
}

#[cfg(test)]
#[path = "http_tests.rs"]
mod tests;
