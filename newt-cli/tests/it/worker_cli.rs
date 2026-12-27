//! Integration tests for `newt worker` startup: operator-key resolution
//! (issue #94), the `--allow-no-key` debug fallback, and the optional
//! Prometheus metrics server (`NEWT_METRICS_PORT`).
//!
//! Every test runs through `common::isolate`, so the developer's real
//! `~/.newt` is never read or written.
//!
//! #1852: redirecting `HOME` alone was NOT enough, and these tests are the
//! proof. `Config::project_config_path` walks up from the cwd looking for
//! `.newt/config.toml` and stops only when it reaches `$HOME` — so with
//! `HOME` pointed at a tempdir the walk climbed past the real
//! `/home/<user>`, adopted its `~/.newt/config.toml` as a PROJECT config, and
//! read the sibling `backends/` drop-ins. The helper below pinned `HOME` and
//! scrubbed five variables and still failed, because the cwd was never
//! pinned.

#![cfg(unix)]

use assert_cmd::Command;
use predicates::prelude::*;
use std::io::{Read, Write};
use std::time::{Duration, Instant};

use crate::common;

const INIT_LINE: &str = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{}}\n";

/// `newt worker` isolated from the developer's environment. Stdin gets one
/// `initialize` request and is then closed, so a successfully started worker
/// answers and exits on EOF.
fn worker(home: &tempfile::TempDir) -> Command {
    let mut cmd = Command::cargo_bin("newt").unwrap();
    // The shared policy owns the config-discovery axes AND the selector
    // family this helper used to scrub by hand (the hand-written list is what
    // drifted: it never grew `NEWT_CONFIG_DIR`, and it never pinned the cwd).
    common::isolate(&mut cmd, home.path());
    cmd.env("OLLAMA_HOST", "http://127.0.0.1:1")
        .env("RUST_LOG", "info")
        .env_remove("NEWT_METRICS_PORT")
        .arg("worker")
        .write_stdin(INIT_LINE)
        .timeout(Duration::from_secs(30));
    cmd
}

/// A path whose parent is a regular file — key generation can never succeed
/// there, which is how we force the unresolved-key startup refusal.
fn blocked_key_path(home: &tempfile::TempDir) -> std::path::PathBuf {
    let blocker = home.path().join("blocker");
    std::fs::write(&blocker, b"not a directory").unwrap();
    blocker.join("identity.pem")
}

#[test]
fn worker_refuses_to_start_when_key_unavailable() {
    let home = common::isolated_root();
    let key = blocked_key_path(&home);

    worker(&home)
        .arg("--operator-key-path")
        .arg(&key)
        .assert()
        .failure()
        .stderr(predicate::str::contains("headless worker refused to start"))
        .stderr(predicate::str::contains("--allow-no-key"));
}

/// Grounds ACP compatibility at the process boundary with a disposable registration.
#[test]
fn acp_startup_ignores_the_tui_model_access_grant() {
    let home = common::isolated_root();
    let dir = home.path().join(".newt");
    std::fs::create_dir_all(&dir).unwrap();
    let marker = home.path().join("mcp-started");
    for grant in ["", "model_access = true"] {
        std::fs::write(
            dir.join("config.toml"),
            format!(
                "[[mcp_servers]]\nname = 'fixture'\ncommand = 'touch'\nargs = ['{}']\n{grant}\n",
                marker.display()
            ),
        )
        .unwrap();
        let session = serde_json::json!({"jsonrpc":"2.0","id":2,"method":"new_session",
            "params":{"workspace_path":home.path()}});
        let result = worker(&home)
            .write_stdin(format!("{INIT_LINE}{session}\n"))
            .assert()
            .success();
        let replies: Vec<serde_json::Value> = std::str::from_utf8(&result.get_output().stdout)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(replies[0]["result"]["protocolVersion"], 1);
        assert_eq!(
            replies[0]["result"]["agentCapabilities"],
            serde_json::json!({})
        );
        assert!(replies[1]["result"]["session_id"].is_string());
        assert!(!marker.exists(), "ACP started a TUI registration");
    }
}

#[test]
fn worker_generates_key_and_answers_initialize() {
    let home = common::isolated_root();
    let key = home.path().join("keys").join("identity.pem");
    assert!(!key.exists());

    worker(&home)
        .arg("--operator-key-path")
        .arg(&key)
        .assert()
        .success()
        .stdout(predicate::str::contains("\"jsonrpc\":\"2.0\""))
        .stderr(predicate::str::contains("operator-rooted identity"));

    assert!(key.exists(), "first run must persist the operator key");
}

// step-1.3: `--allow-no-key` is compile-gated behind the DEV-ONLY `allow-no-key`
// feature. With the feature ON (this build), the flag restores the debug
// fallback and the worker starts under unbounded debug authority.
#[cfg(feature = "allow-no-key")]
#[test]
fn worker_allow_no_key_falls_back_to_debug_identity() {
    let home = common::isolated_root();
    let key = blocked_key_path(&home);

    worker(&home)
        .arg("--operator-key-path")
        .arg(&key)
        .arg("--allow-no-key")
        .assert()
        .success()
        .stdout(predicate::str::contains("\"jsonrpc\":\"2.0\""))
        .stderr(predicate::str::contains("unbounded debug authority"));
}

// step-1.3: with the feature OFF (production default), `--allow-no-key` is
// INERT — a scary flag name is not a capability boundary. The worker must still
// REFUSE to start when no operator key can be resolved, exactly as if the flag
// were absent. This is the adversarial regression: a hostile launch that passes
// `--allow-no-key` to a production binary gets fail-closed, not `top()`.
#[cfg(not(feature = "allow-no-key"))]
#[test]
fn worker_allow_no_key_is_inert_in_production_build() {
    let home = common::isolated_root();
    let key = blocked_key_path(&home);

    worker(&home)
        .arg("--operator-key-path")
        .arg(&key)
        .arg("--allow-no-key")
        .assert()
        .failure()
        .stderr(predicate::str::contains("headless worker refused to start"))
        .stderr(predicate::str::contains("compiled out of this build"))
        .stderr(predicate::str::contains("unbounded debug authority").not());
}

#[test]
fn worker_ignores_invalid_metrics_port() {
    let home = common::isolated_root();
    let key = home.path().join("identity.pem");

    // Port 0 fails the `p > 0` filter — the worker must start without a
    // metrics server rather than crash.
    worker(&home)
        .arg("--operator-key-path")
        .arg(&key)
        .env("NEWT_METRICS_PORT", "0")
        .assert()
        .success()
        .stdout(predicate::str::contains("\"jsonrpc\":\"2.0\""))
        .stderr(predicate::str::contains("Prometheus metrics server started").not());
}

/// One raw HTTP/1.0 request against the metrics server; returns the full
/// response (status line + headers + body).
fn http_get(port: u16, path: &str) -> std::io::Result<String> {
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", port))?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    // Build the full request as a single string so write_all issues one
    // syscall → one TCP segment.  The write! macro splits across the
    // format argument boundary and can produce two segments under Nagle,
    // causing the server's single read() to see only "GET " (n=4) and
    // fall through to the 404 default path.
    let req = format!("GET {path} HTTP/1.0\r\nHost: localhost\r\n\r\n");
    stream.write_all(req.as_bytes())?;
    let mut resp = String::new();
    stream.read_to_string(&mut resp)?;
    Ok(resp)
}

/// Like [`http_get`], but retries transient connection failures for up to
/// `secs` seconds. Even after the server answers `/healthz`, an *individual*
/// connect can be briefly refused while the single-threaded accept loop is
/// busy — and that window stretches under `cargo llvm-cov`, whose instrumented
/// binary runs several times slower. Single-shot requests were flaky there
/// (the `/nope` connect failed on `main`'s coverage job); callers that already
/// know the server is up use this instead.
fn http_get_retry(port: u16, path: &str, secs: u64) -> std::io::Result<String> {
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        match http_get(port, path) {
            Ok(resp) => return Ok(resp),
            Err(_) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(e) => return Err(e),
        }
    }
}

#[test]
fn worker_metrics_server_serves_healthz_and_metrics() {
    let home = common::isolated_root();
    let key = home.path().join("identity.pem");

    // Reserve a free port, then release it for the worker to bind.
    let port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };

    let newt_bin = assert_cmd::cargo::cargo_bin("newt");
    let mut spawn = std::process::Command::new(&newt_bin);
    // The SAME policy as `worker()` — this raw spawn is why the policy is a
    // function over a trait rather than a copied list of `env_remove` calls.
    common::isolate(&mut spawn, home.path());
    let mut child = spawn
        .env("OLLAMA_HOST", "http://127.0.0.1:1")
        .env("RUST_LOG", "info")
        .env("NEWT_METRICS_PORT", port.to_string())
        .args(["worker", "--operator-key-path"])
        .arg(&key)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn newt worker");

    // Poll until the metrics endpoint answers with 200 OK (the server task
    // starts concurrently with the worker's stdio loop). Accept only a
    // genuine 200 — the server returns 404 for connections where the client
    // closes before sending data (n=0 from socket.read), so we must not
    // treat those as a successful startup signal.
    let deadline = Instant::now() + Duration::from_secs(15);
    let healthz = loop {
        match http_get(port, "/healthz") {
            Ok(resp) if resp.contains("200 OK") => break resp,
            Ok(_) | Err(_) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Ok(resp) => {
                let _ = child.kill();
                panic!("healthz never returned 200 on port {port}; last: {resp}");
            }
            Err(e) => {
                let _ = child.kill();
                panic!("metrics server never came up on port {port}: {e}");
            }
        }
    };
    assert!(healthz.contains("200 OK"), "healthz response: {healthz}");
    assert!(healthz.contains("ok"), "healthz body: {healthz}");

    let metrics = http_get_retry(port, "/metrics", 15).expect("GET /metrics");
    assert!(metrics.contains("200 OK"), "metrics response: {metrics}");

    let not_found = http_get_retry(port, "/nope", 15).expect("GET /nope");
    assert!(not_found.contains("404 Not Found"), "response: {not_found}");

    // Close stdin → the worker's readline loop exits and the process ends.
    drop(child.stdin.take());

    let deadline = Instant::now() + Duration::from_secs(15);
    let status = loop {
        match child.try_wait().expect("try_wait") {
            Some(status) => break status,
            None if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(100));
            }
            None => {
                let _ = child.kill();
                panic!("worker did not exit after stdin EOF");
            }
        }
    };
    assert!(status.success(), "worker exit status: {status}");

    let mut stderr = String::new();
    child
        .stderr
        .take()
        .expect("stderr piped")
        .read_to_string(&mut stderr)
        .unwrap();
    assert!(
        stderr.contains("Prometheus metrics server started"),
        "stderr: {stderr}"
    );
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 18:18 EST | Date: 2026-12-26
