//! Integration tests for `newt doctor` against mocked HTTP backends.
//!
//! Backend and DGX probes are pointed at `wiremock` servers so the assertions
//! exercise the real probe code paths (`/api/tags` for Ollama-flavored
//! endpoints, `/v1/models` for vLLM) without any live service. `HOME` and the
//! working directory are redirected to tempdirs so MCP discovery never reads
//! the developer's real `~/.claude.json` / `./.mcp.json`.

use crate::common;

use assert_cmd::Command;
use predicates::prelude::*;
use std::io::Write;
use std::path::{Path, PathBuf};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// Write a config TOML to a tempfile the test owns.
fn write_config(contents: &str) -> tempfile::NamedTempFile {
    let mut f = tempfile::NamedTempFile::new().unwrap();
    f.write_all(contents.as_bytes()).unwrap();
    f.flush().unwrap();
    f
}

/// `newt doctor --config <f>` under the hermetic setup (fake `$HOME`, tempdir
/// cwd so no `./.mcp.json`, no DGX env overrides) plus an unreachable
/// loopback `OLLAMA_HOST` for the discovery step, which doctor reports.
fn doctor(config: &tempfile::NamedTempFile, home: &tempfile::TempDir) -> Command {
    let mut cmd = common::newt_at(home.path());
    cmd.env("OLLAMA_HOST", "http://127.0.0.1:1").args([
        "--config",
        config.path().to_str().unwrap(),
        "doctor",
    ]);
    cmd
}

fn path_with_front(front: &Path) -> std::ffi::OsString {
    let mut paths = vec![front.to_path_buf()];
    if let Some(existing) = std::env::var_os("PATH") {
        paths.extend(std::env::split_paths(&existing));
    }
    std::env::join_paths(paths).unwrap()
}

fn write_provider_probe(dir: &Path, name: &str, exit_code: i32) -> String {
    let command_name = provider_probe_name(name);
    let path = dir.join(&command_name);
    write_provider_probe_file(&path, exit_code);
    command_name
}

#[cfg(windows)]
fn provider_probe_name(name: &str) -> String {
    format!("{name}.cmd")
}

#[cfg(not(windows))]
fn provider_probe_name(name: &str) -> String {
    name.to_string()
}

#[cfg(windows)]
fn write_provider_probe_file(path: &PathBuf, exit_code: i32) {
    std::fs::write(path, format!("@echo off\r\nexit /b {exit_code}\r\n")).unwrap();
}

#[cfg(not(windows))]
fn write_provider_probe_file(path: &PathBuf, exit_code: i32) {
    use std::os::unix::fs::PermissionsExt;

    std::fs::write(path, format!("#!/bin/sh\nexit {exit_code}\n")).unwrap();
    let mut permissions = std::fs::metadata(path).unwrap().permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(path, permissions).unwrap();
}

async fn chat_gateway(chat_status: u16) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": [{"id": "test-model", "max_model_len": 131072}]
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions/input_tokens"))
        .respond_with(ResponseTemplate::new(403).set_body_string("private-counter-body"))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(chat_status).set_body_json(serde_json::json!({
                "choices": [{"message": {"content": "private-chat-body"}}]
            })),
        )
        .mount(&server)
        .await;
    server
}

#[tokio::test(flavor = "multi_thread")]
async fn doctor_distinguishes_a_forbidden_counter_from_forbidden_chat() {
    for chat_status in [200, 403, 500] {
        let server = chat_gateway(chat_status).await;
        let config = write_config(&format!(
            r#"
[[backends]]
name = "gateway"
endpoint = "{}"
kind = "openai"
api = "chat_completions"
model = "test-model"
api_key_env = "DOCTOR_TEST_KEY"
tiers = ["FAST"]
"#,
            server.uri()
        ));
        let home = common::isolated_root();
        let result = doctor(&config, &home)
            .env("DOCTOR_TEST_KEY", "doctor-test-bearer")
            .assert()
            .success();
        let out = String::from_utf8_lossy(&result.get_output().stdout);
        assert!(
            out.contains("Model \"test-model\"")
                && out.contains("/v1/chat/completions/input_tokens")
                && out.contains("403"),
            "{out}"
        );
        assert_eq!(
            out.contains("server_token_count = false"),
            chat_status == 200,
            "{out}"
        );
        assert!(!out.contains("private-") && !out.contains("doctor-test-bearer"));
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 3);
        for req in &requests[1..] {
            assert_eq!(req.headers["authorization"], "Bearer doctor-test-bearer");
            assert_eq!(
                req.body_json::<serde_json::Value>().unwrap()["model"],
                "test-model"
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn doctor_in_chat_diagnoses_the_active_backend_without_editing() {
    let server = chat_gateway(200).await;
    let home = common::isolated_root();
    let original = format!(
        r#"default_backend = "gateway"
[[backends]]
name = "gateway"
kind = "openai"
api = "chat_completions"
model = "test-model"
endpoint = "{}"
"#,
        server.uri()
    );
    let config = write_config(&original);
    let result = common::newt_at(home.path())
        .env("NEWT_NO_MODEL_PULL", "1")
        .args([
            "--no-splash",
            "--ephemeral",
            "--no-prompt-for-permissions",
            "--config",
        ])
        .arg(config.path())
        .write_stdin("hello?\n/doctor\n/status doctor\n/exit\n")
        .assert()
        .success();
    let out = String::from_utf8_lossy(&result.get_output().stdout);
    assert!(out.contains("still pending"), "{out}");
    assert_eq!(
        out.matches("server_token_count = false").count(),
        2,
        "{out}"
    );
    assert!(out.contains("newt doctor --fix"), "{out}");
    assert_eq!(std::fs::read_to_string(config.path()).unwrap(), original);
    let requests = server.received_requests().await.unwrap();
    let probes: Vec<_> = requests
        .iter()
        .filter(|r| r.url.path().starts_with("/v1/chat/completions"))
        .collect();
    assert_eq!(probes.len(), 5);
    assert_eq!(probes[0].url.path(), "/v1/chat/completions/input_tokens");
    for request in &probes[1..] {
        let body = request.body_json::<serde_json::Value>().unwrap();
        assert_eq!(
            body["messages"],
            serde_json::json!([{"role":"user", "content":"Reply with OK."}])
        );
        assert_eq!(body["max_tokens"], 8);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn doctor_skips_disabled_counting_and_responses() {
    let server = chat_gateway(200).await;
    let home = common::isolated_root();
    let config = write_config(&format!(
        r#"
[[backends]]
name = "local"
endpoint = "{0}"
kind = "openai"
model = "test-model"
[backends.capability.chat_completions]
server_token_count = false
[[backends]]
name = "responses"
endpoint = "{0}"
kind = "openai"
api = "responses"
model = "test-model"
"#,
        server.uri()
    ));
    doctor(&config, &home)
        .assert()
        .success()
        .stdout(predicate::str::contains("Server counting is off"));
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 2);
    assert!(requests.iter().all(|r| r.url.path() == "/v1/models"));
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn doctor_repairs_only_a_confirmed_operator_dropin() {
    use std::time::Duration;
    let server = chat_gateway(200).await;
    let home = common::isolated_root();
    let root = home.path().join(".newt");
    std::fs::create_dir_all(root.join("backends")).unwrap();
    let path = root.join("backends/gateway.toml");
    let original = format!(
        r#"record = "operator_v1"
kind = "openai"
endpoint = "{}"
model = "test-model"
[capability.chat_completions]
cognition = true
server_token_count = true # keep
"#,
        server.uri()
    );
    std::fs::write(&path, &original).unwrap();
    std::fs::write(root.join("config.toml"), "default_backend = 'gateway'\n").unwrap();
    let mut piped = common::newt_at(home.path());
    piped
        .env("OLLAMA_HOST", "http://127.0.0.1:1")
        .arg("--config-dir")
        .arg(&root)
        .args(["doctor", "--fix"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--fix needs a terminal"));
    for answer in ["n\n", "y\n"] {
        let pty = tests_pty::Pty::open_with_cursor_reply(1, 1);
        let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_newt"));
        common::isolate(&mut cmd, home.path());
        let child = cmd
            .current_dir(home.path())
            .arg("--config-dir")
            .arg(&root)
            .args(["doctor", "--fix"])
            .env("OLLAMA_HOST", "http://127.0.0.1:1")
            .env("TERM", "xterm-256color")
            .kill_on_drop(true)
            .stdin(pty.slave_stdio())
            .stdout(pty.slave_stdio())
            .stderr(pty.slave_stdio())
            .spawn()
            .unwrap();
        drop(cmd);
        assert!(
            pty.wait_for_screen("Use local token estimates", Duration::from_secs(15)),
            "{}",
            pty.screen()
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
        assert!(!path.with_extension("toml.bak").exists());
        pty.type_in(answer);
        let result = tokio::time::timeout(Duration::from_secs(20), child.wait_with_output())
            .await
            .unwrap()
            .unwrap();
        assert!(result.status.success(), "{}", pty.screen());
    }
    assert_eq!(
        std::fs::read_to_string(path.with_extension("toml.bak")).unwrap(),
        original
    );
    assert_eq!(
        std::fs::read_to_string(path).unwrap(),
        original.replace("true # keep", "false # keep")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn doctor_reports_backend_and_provider_statuses() {
    let ok_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/tags"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"models": []})))
        .expect(1)
        .mount(&ok_server)
        .await;

    let err_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/tags"))
        .respond_with(ResponseTemplate::new(500))
        .expect(1)
        .mount(&err_server)
        .await;

    // #1212: an openai-kind backend must be probed via /v1/models (it
    // false-404'd via /api/tags before the fix — this mock serves ONLY the
    // openai surface, so the old probe path fails loudly here).
    let openai_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({"data": [{"id": "test-model"}]})),
        )
        .expect(1)
        .mount(&openai_server)
        .await;

    let provider_dir = tempfile::tempdir().unwrap();
    let present_command = write_provider_probe(provider_dir.path(), "newt-provider-present", 0);
    let broken_command = write_provider_probe(provider_dir.path(), "newt-provider-broken", 1);

    let config = write_config(&format!(
        r#"
[[backends]]
name = "good"
endpoint = "{ok}"
model = "m"
tiers = ["FAST"]

[[backends]]
name = "bad-status"
endpoint = "{err}"
model = "m"
tiers = ["FAST"]

[[backends]]
name = "vllm-like"
endpoint = "{openai}"
model = "test-model"
kind = "openai"
tiers = ["FAST"]

[[backends]]
name = "down"
endpoint = "http://127.0.0.1:1"
model = "m"
tiers = ["FAST"]

default_tier_order = ["FAST"]

[[providers]]
name = "present"
command = "{present_command}"
tiers = ["FAST"]

[[providers]]
name = "broken"
command = "{broken_command}"
tiers = ["FAST"]

[[providers]]
name = "absent"
command = "newt-test-no-such-binary"
tiers = ["FAST"]
"#,
        ok = ok_server.uri(),
        err = err_server.uri(),
        openai = openai_server.uri(),
        present_command = present_command,
        broken_command = broken_command,
    ));
    let home = common::isolated_root();

    let mut cmd = doctor(&config, &home);
    cmd.env("PATH", path_with_front(provider_dir.path()));

    cmd.assert()
        .success()
        // Absent kind → label "auto" and detect_endpoint (race tags vs models).
        .stdout(predicate::str::contains(format!(
            "good ({}, auto) — OK (detected ollama, 0 model(s) served)",
            ok_server.uri()
        )))
        .stdout(predicate::str::contains(format!(
            "vllm-like ({}, openai) — OK (1 model(s) served)",
            openai_server.uri()
        )))
        .stdout(predicate::str::contains(format!(
            "bad-status ({}, auto) — unreachable: unsupported inference endpoint {}",
            err_server.uri(),
            err_server.uri()
        )))
        .stdout(predicate::str::contains(
            "down (http://127.0.0.1:1, auto) — unreachable: unreachable inference endpoint",
        ))
        .stdout(predicate::str::contains(format!(
            "present (command: {present_command}) — found on PATH"
        )))
        .stdout(predicate::str::contains(format!(
            "broken (command: {broken_command}) — found but exited with error"
        )))
        .stdout(predicate::str::contains(
            "absent (command: newt-test-no-such-binary) — not found on PATH",
        ))
        .stdout(predicate::str::contains("DGX nodes:"))
        .stdout(predicate::str::contains("(none configured)"))
        .stdout(predicate::str::contains("(none discovered)"));
}

#[tokio::test(flavor = "multi_thread")]
async fn doctor_probes_dgx_nodes_and_marks_active() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/tags"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"models": []})))
        .mount(&server)
        .await;
    // The vLLM flavor must be probed via the OpenAI-compatible route.
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"data": []})))
        .expect(1)
        .mount(&server)
        .await;

    let config = write_config(&format!(
        r#"
[[backends]]
name = "x"
endpoint = "http://127.0.0.1:1"
model = "m"
tiers = ["FAST"]

default_tier_order = ["FAST"]

[dgx]
active_node = "spark"
active_model = "qwen3:32b"

[[dgx.nodes]]
name = "spark"
ollama = "{uri}"
vllm = "{uri}"

[[dgx.nodes]]
name = "bare"
"#,
        uri = server.uri(),
    ));
    let home = common::isolated_root();

    doctor(&config, &home)
        .assert()
        .success()
        .stdout(predicate::str::contains("spark [active node]"))
        // The active endpoint flavor carries the `*` marker and probes OK.
        .stdout(predicate::str::contains(format!(
            "ollama ({}) * — OK",
            server.uri()
        )))
        // vLLM is probed via /v1/models (no active marker).
        .stdout(predicate::str::contains(format!(
            "vllm ({}) — OK",
            server.uri()
        )))
        // The endpoint-less node is listed but not active.
        .stdout(predicate::str::contains("bare"))
        .stdout(predicate::str::contains("bare [active node]").not())
        // Active resolution line: model @ flavor → URL.
        .stdout(predicate::str::contains(format!(
            "Active: qwen3:32b @ ollama → {}",
            server.uri()
        )));
}

#[test]
fn doctor_dgx_env_override_without_nodes() {
    let config = write_config(
        r#"
[[backends]]
name = "x"
endpoint = "http://127.0.0.1:1"
model = "m"
tiers = ["FAST"]

default_tier_order = ["FAST"]

[dgx]
"#,
    );
    let home = common::isolated_root();

    let mut cmd = doctor(&config, &home);
    cmd.env("NEWT_DGX_OLLAMA_URL", "http://127.0.0.1:9999");
    cmd.assert()
        .success()
        .stdout(predicate::str::contains(
            "(no nodes — using env overrides only)",
        ))
        .stdout(predicate::str::contains(
            "Active: (none) @ ollama → http://127.0.0.1:9999",
        ));
}

#[test]
fn doctor_dgx_unresolved_when_unconfigured() {
    let config = write_config(
        r#"
[[backends]]
name = "x"
endpoint = "http://127.0.0.1:1"
model = "m"
tiers = ["FAST"]

default_tier_order = ["FAST"]

[dgx]
"#,
    );
    let home = common::isolated_root();

    doctor(&config, &home)
        .assert()
        .success()
        .stdout(predicate::str::contains("Active endpoint: unresolved"))
        .stdout(predicate::str::contains("no DGX nodes configured"));
}

#[test]
fn doctor_connects_lists_and_skips_mcp_servers() {
    // `newt mcp` itself is the stdio server under test — doctor must connect,
    // initialize, and list its tools end-to-end. A broken stdio entry must
    // surface as ERROR; an http entry must be reported as skipped.
    // This controlled transport fixture explicitly grants authority; it does
    // not assert confinement. The default-authority test below does.
    let newt_bin = assert_cmd::cargo::cargo_bin("newt");
    let config = write_config(&format!(
        r#"
[[backends]]
name = "x"
endpoint = "http://127.0.0.1:1"
model = "m"
tiers = ["FAST"]

default_tier_order = ["FAST"]

[tui.permissions]
preset = "full_access"

[[mcp_servers]]
name = "self"
# TOML literal string: the path is a Windows path on Windows CI and
# backslashes must not be treated as escapes.
command = '{newt}'
args = ["mcp"]

[[mcp_servers]]
name = "dead"
command = "true"

[[mcp_servers]]
name = "remote"
type = "http"
url = "http://127.0.0.1:1/mcp"
"#,
        newt = newt_bin.display(),
    ));
    let home = common::isolated_root();

    doctor(&config, &home)
        .assert()
        .success()
        .stdout(predicate::str::contains("self [stdio] — OK"))
        .stdout(predicate::str::contains("read_file"))
        .stdout(predicate::str::contains("dead [stdio] — ERROR:"))
        .stdout(predicate::str::contains(
            "remote [http] — http://127.0.0.1:1/mcp (configured (no credential) — \
             grant net for `http://127.0.0.1:1/mcp`, then `newt auth remote`)",
        ));
}

/// Under DEFAULT authority (no preset, so the stdio child gets `net: none`)
/// doctor still spawns and lists a configured stdio server. macOS refused this
/// spawn until #3042 declared the child's stdio by name; this test asserted
/// that refusal and went stale, because no CI job ran it on macOS.
#[test]
fn doctor_lists_a_stdio_mcp_server_under_default_authority() {
    let newt_bin = assert_cmd::cargo::cargo_bin("newt");
    let config = write_config(&format!(
        r#"
[[backends]]
name = "x"
endpoint = "http://127.0.0.1:1"
model = "m"
tiers = ["FAST"]

[[mcp_servers]]
name = "restricted"
command = '{newt}'
args = ["mcp"]
"#,
        newt = newt_bin.display(),
    ));
    let home = common::isolated_root();

    doctor(&config, &home)
        .assert()
        .success()
        .stdout(predicate::str::contains("restricted [stdio] — OK"))
        .stdout(predicate::str::contains("read_file"));
}

/// #1761. The operator should hear about a small configured window before
/// sending any prompt. Both diagnostic surfaces must leave the config alone.
#[tokio::test(flavor = "multi_thread")]
async fn small_window_warning_at_startup_and_in_doctor() {
    let server = chat_gateway(200).await;
    let home = common::isolated_root();
    let text = format!(
        r#"default_backend = "fixture"
[tui]
num_ctx = 4096
[[backends]]
name = "fixture"
kind = "openai"
api = "chat_completions"
model = "test-model"
endpoint = "{}"
"#,
        server.uri()
    );
    let config = write_config(&text);
    // #3716: a 4096 window is under the request floor. Doctor names the
    // window that is needed and fails. A roomy window passes.
    doctor(&config, &home)
        .assert()
        .failure()
        .stdout(predicate::str::contains("num_ctx = 4096"))
        .stdout(predicate::str::contains("is under the request floor"))
        .stdout(predicate::str::contains("Set num_ctx to at least"))
        .stderr(predicate::str::contains("under the request floor"));
    let roomy = write_config(&text.replace("num_ctx = 4096", "num_ctx = 131072"));
    doctor(&roomy, &home)
        .assert()
        .success()
        .stdout(predicate::str::contains("Request floor:"));
    common::newt_at(home.path())
        .env("NEWT_NO_MODEL_PULL", "1")
        .args([
            "--ephemeral",
            "--no-splash",
            "--no-prompt-for-permissions",
            "--config",
        ])
        .arg(config.path())
        .write_stdin("/exit\n")
        .assert()
        .success()
        .stderr(predicate::str::contains("num_ctx = 4096"))
        // #3716: startup names the window that is needed, in one warning.
        .stderr(predicate::str::contains("is under the request floor"))
        .stderr(predicate::str::contains("Set num_ctx to at least"))
        .stderr(predicate::str::contains("FINDING").not())
        .stderr(predicate::str::contains("Tool schemas need about").not());
    assert_eq!(std::fs::read_to_string(config.path()).unwrap(), text);
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 11:18 EST | Date: 2026-12-25
