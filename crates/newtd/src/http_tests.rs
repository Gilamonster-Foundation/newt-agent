use super::*;
use axum::body::to_bytes;
use axum::http::{header, Request};
use tower::ServiceExt;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const TOKEN: &str = "local-test-credential";
const ADAPTER: &str = "qwen-macos-v1";

fn catalog_config(endpoint: &str) -> String {
    format!(
        "budget_mib = 100\n[profiles.engine]\nworker_peak_mib = 25\nendpoint = '{endpoint}/v1'\nmodel = '{ADAPTER}'\n[roles]\nworker = 'engine'\n"
    )
}

fn catalog(endpoint: &str) -> Catalog {
    Catalog::parse(&catalog_config(endpoint)).unwrap()
}

fn app(endpoint: &str) -> Router {
    router(catalog(endpoint), TOKEN.into()).unwrap()
}

fn post(body: impl Into<Body>) -> Request<Body> {
    Request::post("/v1/chat/completions")
        .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::COOKIE, "private=session")
        .body(body.into())
        .unwrap()
}

async fn bytes(response: Response) -> Vec<u8> {
    to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap()
        .to_vec()
}

#[tokio::test]
async fn authenticate_before_reading_model_catalog_or_parsing_chat() {
    let app = app("http://localhost");
    for request in [
        Request::get("/v1/models").body(Body::empty()).unwrap(),
        Request::post("/v1/chat/completions")
            .header(header::AUTHORIZATION, "Bearer another-user")
            .body(Body::from("invalid json"))
            .unwrap(),
    ] {
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(response.headers()[header::WWW_AUTHENTICATE], "Bearer");
    }
    assert!(router(catalog("http://localhost"), String::new()).is_err());
}

#[tokio::test]
async fn models_exposes_only_role_aliases() {
    let response = app("http://localhost")
        .oneshot(
            Request::get("/v1/models")
                .header(header::AUTHORIZATION, format!("bearer {TOKEN}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = serde_json::from_slice(&bytes(response).await).unwrap();
    assert_eq!(body["object"], "list");
    assert_eq!(body["data"][0]["id"], "worker");
    assert!(!body.to_string().contains(ADAPTER));
}

#[tokio::test]
async fn role_and_request_size_are_checked_before_contacting_worker() {
    let app = app("http://localhost");
    for (body, code) in [
        (json!({"model": ADAPTER}).to_string(), StatusCode::NOT_FOUND),
        (json!({"messages":[]}).to_string(), StatusCode::BAD_REQUEST),
        (
            " ".repeat(MAX_REQUEST_BYTES + 1),
            StatusCode::PAYLOAD_TOO_LARGE,
        ),
    ] {
        assert_eq!(
            app.clone().oneshot(post(body)).await.unwrap().status(),
            code
        );
    }
}

#[tokio::test]
async fn forwards_chat_tools_and_streams_without_client_credentials() {
    let server = MockServer::start().await;
    let tool =
        json!({"type":"function","function":{"name":"read_file","parameters":{"type":"object"}}});
    let chat = json!({"model":"worker","stream":true,"messages":[],"tools":[tool]});
    let events = "data: {\"choices\":[{\"delta\":{\"tool_calls\":[]}}]}\n\ndata: [DONE]\n\n";
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .insert_header("set-cookie", "upstream-session=secret")
                .set_body_raw(events, "text/event-stream"),
        )
        .expect(1)
        .mount(&server)
        .await;
    let response = app(&server.uri())
        .oneshot(post(chat.to_string()))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "text/event-stream"
    );
    assert!(response.headers().get(header::SET_COOKIE).is_none());
    assert_eq!(bytes(response).await, events.as_bytes());
    let requests = server.received_requests().await.unwrap();
    assert!(requests[0].headers.get(header::AUTHORIZATION).is_none());
    assert!(requests[0].headers.get(header::COOKIE).is_none());
    let mut expected = chat;
    expected["model"] = json!(ADAPTER);
    assert_eq!(requests[0].body_json::<Value>().unwrap(), expected);
}

#[tokio::test]
async fn returns_json_from_qualified_worker_and_rejects_redirects() {
    let server = MockServer::start().await;
    let app = app(&server.uri());
    let answer = json!({"model": ADAPTER, "choices":[{"message":{"content":"hello"}}]});
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(&answer))
        .mount(&server)
        .await;
    let chat = json!({"model":"worker","messages":[]}).to_string();
    let response = app.clone().oneshot(post(chat.clone())).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes(response).await).unwrap(),
        answer
    );
    server.reset().await;
    let other = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(307).insert_header("location", other.uri().as_str()))
        .mount(&server)
        .await;
    let response = app.oneshot(post(chat)).await.unwrap();
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    assert!(response.headers().get(header::LOCATION).is_none());
    assert!(other.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn planning_requires_authentication_before_decoding_input() {
    let req = Request::post("/control/v1/plans")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from("{"))
        .unwrap();
    let response = app("http://localhost").oneshot(req).await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

fn plan_request(role: &str) -> Request<Body> {
    Request::post("/control/v1/plans")
        .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({"roles":[role]}).to_string()))
        .unwrap()
}

#[tokio::test]
async fn planning_uses_the_same_role_catalog_without_contacting_workers() {
    let app = app("http://localhost");
    let response = app.clone().oneshot(plan_request("worker")).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let plan: Value = serde_json::from_slice(&bytes(response).await).unwrap();
    assert_eq!(plan["required_mib"], 25);
    assert_eq!(plan["fits"], true);
    assert_eq!(
        app.oneshot(plan_request("missing")).await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );
}

/// REST previews must explain unqualified workers just as an offline plan does.
#[tokio::test]
async fn preview_identifies_the_input_or_capacity_information_needed() {
    let config = catalog_config("http://localhost");
    for (config, role, expected) in [
        (
            config.replace("budget_mib = 100", ""),
            "worker",
            "configure a positive budget_mib for previews",
        ),
        (
            config.replace("worker_peak_mib = 25", ""),
            "worker",
            "requested worker has no qualified worker_peak_mib",
        ),
        (config, "missing", "requested role is not in the catalog"),
    ] {
        let catalog = Catalog::parse(&config).unwrap();
        let response = router(catalog, TOKEN.into())
            .unwrap()
            .oneshot(plan_request(role))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body: Value = serde_json::from_slice(&bytes(response).await).unwrap();
        assert_eq!(body["error"]["message"], expected);
    }
}
