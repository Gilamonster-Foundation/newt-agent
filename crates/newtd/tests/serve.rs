//! Exercise discovery and streamed role routing through the daemon's binary entry point.
use std::{convert::Infallible, fs, process::Stdio, sync::Arc, time::Duration};

use axum::{
    body::Body,
    http::{header, HeaderMap, StatusCode},
    routing::post,
    Json, Router,
};
use futures_util::{stream, StreamExt};
use serde_json::{json, Value};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    net::TcpListener,
    process::Command,
    sync::{mpsc, Notify},
    time::timeout,
};

#[tokio::test]
async fn configured_role_streams_without_disclosing_the_controller_token() {
    timeout(Duration::from_secs(20), exercise_gateway())
        .await
        .expect("timed out waiting for daemon startup or a forwarded response frame");
}

async fn exercise_gateway() {
    let (seen_tx, mut seen_rx) = mpsc::unbounded_channel();
    let release_second_frame = Arc::new(Notify::new());
    let gate = release_second_frame.clone();
    let mock = Router::new().route(
        "/v1/chat/completions",
        post(move |headers: HeaderMap, Json(payload): Json<Value>| {
            let gate = gate.clone();
            let seen_tx = seen_tx.clone();
            async move {
                seen_tx.send((headers, payload)).unwrap();
                let first = stream::once(async { Ok::<_, Infallible>("data: first\n\n") });
                let last = stream::once(async move {
                    gate.notified().await;
                    Ok("data: [DONE]\n\n")
                });
                (
                    [(header::CONTENT_TYPE, "text/event-stream")],
                    Body::from_stream(first.chain(last)),
                )
            }
        }),
    );
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream = listener.local_addr().unwrap();
    let upstream_task = tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });

    let temp = tempfile::tempdir().unwrap();
    let config = temp.path().join("catalog.toml");
    fs::write(
        &config,
        format!(
            "budget_mib = 96\n\n[profiles.engine]\nworker_peak_mib = 36\nendpoint = 'http://{upstream}/v1'\nmodel = 'qualified-worker'\n\n[roles]\nplanner = 'engine'\n"
        ),
    )
    .unwrap();
    let mut daemon = Command::new(env!("CARGO_BIN_EXE_newtd"))
        .arg("--config")
        .arg(config)
        .args(["--listen", "127.0.0.1:0"])
        .env("NEWTD_TOKEN", "test-controller-key")
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let banner = BufReader::new(daemon.stdout.take().unwrap())
        .lines()
        .next_line()
        .await
        .unwrap()
        .expect("daemon exited before binding its listener");
    let address = banner.strip_prefix("Listening on ").unwrap();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let models = format!("{address}/v1/models");
    let unauthorized = client.get(&models).send().await.unwrap();
    assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);
    let models = client
        .get(&models)
        .bearer_auth("test-controller-key")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert!(models["data"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m["id"] == "planner"));

    let plan = client
        .post(format!("{address}/control/v1/plans"))
        .bearer_auth("test-controller-key")
        .json(&json!({"roles":["planner"]}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(plan["required_mib"], 36);
    assert_eq!(plan["fits"], true);

    let mut request = json!({
        "model": "planner", "stream": true,
        "messages": [{"role":"user","content":"Report the status"}],
        "tools": [{"type":"function","function":{"name":"status","parameters":{"type":"object"}}}]
    });
    let mut response = client
        .post(format!("{address}/v1/chat/completions"))
        .bearer_auth("test-controller-key")
        .json(&request)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "text/event-stream"
    );
    let mut first_event = Vec::new();
    while !first_event.ends_with(b"\n\n") {
        first_event.extend_from_slice(&response.chunk().await.unwrap().expect("first SSE event"));
    }
    assert_eq!(first_event, b"data: first\n\n");
    release_second_frame.notify_one();
    assert_eq!(response.text().await.unwrap(), "data: [DONE]\n\n");

    let (headers, payload) = seen_rx.recv().await.unwrap();
    assert!(!headers.contains_key(header::AUTHORIZATION));
    request["model"] = json!("qualified-worker");
    assert_eq!(payload, request);
    daemon.kill().await.unwrap();
    upstream_task.abort();
}
