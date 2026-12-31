use super::*;
use crate::agentic::{ArtifactReadContext, PromptArtifactSink, SessionArtifactStore};
use crate::artifact::{ArtifactKind, ArtifactRelation, NewPromptArtifact};
use crate::PromptId;

/// #1235: every tool invocation goes through one display boundary. The
/// operator sees the command plus a bounded head+tail, while the
/// model-facing result remains complete.
///
/// #1973 declared amendment: this golden MOVED from tail-only
/// (c.rs/d.rs/e.rs) to head+tail (a.rs .. e.rs) — see the module doc on
/// `display::spill_view_lines`. This test's own property (the operator's
/// bounded excerpt vs. the model's complete result) is unaffected.
#[tokio::test]
async fn find_command_and_full_result_share_the_spill_boundary() {
    let ws = tempfile::TempDir::new().unwrap();
    for f in ["e.rs", "b.rs", "d.rs", "a.rs", "c.rs"] {
        touch(ws.path(), f);
    }
    let args = serde_json::json!({
        "path": ".",
        "name": "*.rs",
        "type": "f",
    });
    let caveats = caveats_rw(ws.path());
    let (out, rendered) = run_tool_captured("find", args, ws.path(), &caveats, &mut NoMcp).await;

    assert_eq!(out, "a.rs\nb.rs\nc.rs\nd.rs\ne.rs");
    assert_eq!(
        rendered,
        "⚙  find: . (name=*.rs, type=f)\n\
             ▒ a.rs\n\
             ▲ 3 lines hidden  [/spill N raises this view]\n\
             ▓ e.rs\n\
             …\n"
    );
}

#[tokio::test]
async fn routed_find_uses_the_governed_tool_in_the_audit_header() {
    let ws = tempfile::TempDir::new().unwrap();
    for f in ["b.rs", "a.rs"] {
        touch(ws.path(), f);
    }
    let caveats = caveats_rw(ws.path());
    let (out, rendered) = run_tool_captured(
        "run_command",
        serde_json::json!({"command": "find . -name '*.rs' -type f"}),
        ws.path(),
        &caveats,
        &mut NoMcp,
    )
    .await;

    assert_eq!(out, "a.rs\nb.rs");
    assert!(
        rendered.starts_with("⚙  find: . (name=*.rs, type=f)\n"),
        "routed action was not audited canonically: {rendered}"
    );
    assert!(!rendered.contains("⚙  run_command:"));
}

#[tokio::test]
async fn correction_alias_header_never_echoes_file_content() {
    let ws = tempfile::TempDir::new().unwrap();
    let caveats = caveats_rw(ws.path());
    let secret = "PRIVATE_BODY_MUST_NOT_APPEAR_IN_HEADER";
    let (out, rendered) = run_tool_captured(
        "create_file",
        serde_json::json!({"path": "secret.txt", "content": secret}),
        ws.path(),
        &caveats,
        &mut NoMcp,
    )
    .await;

    assert!(out.contains("write_file"), "got: {out}");
    assert!(
        rendered.starts_with(&format!(
            "⚙  create_file: secret.txt ({} bytes)\n",
            secret.len()
        )),
        "unsafe or unhelpful alias audit: {rendered}"
    );
    assert!(!rendered.contains(secret));
}

#[test]
fn lifecycle_audit_names_the_resolved_command() {
    let ws = tempfile::TempDir::new().unwrap();
    std::fs::write(
        ws.path().join("Cargo.toml"),
        "[package]\nname='audit-fixture'\n",
    )
    .unwrap();
    let (name, detail) = tool_presentation(
        "lifecycle",
        &serde_json::json!({"phase": "test", "action": "run"}),
        ws.path(),
        &newt_policy::caveats::Scope::All,
    );
    let resolved = crate::tooling::resolved_phase_commands(ws.path(), crate::tooling::Phase::Test);

    assert_eq!(name, "lifecycle");
    assert!(!resolved.is_empty());
    assert_eq!(detail, format!("test (run) → {}", resolved.join(" && ")));
}

/// #3119: the dialog shows the question and the transcript keeps it once the
/// dialog closes. The tool-call line carried it too, twice on one screen.
#[test]
fn a_question_is_not_echoed_on_its_tool_call_line() {
    let (name, detail) = tool_presentation(
        "request_user_input",
        &serde_json::json!({"question": "Which branches should go?"}),
        std::path::Path::new("ws"),
        &newt_policy::caveats::Scope::All,
    );
    assert_eq!((name.as_str(), detail.as_str()), ("request_user_input", ""));
}

/// #3440: the tool-call line names the value the model asked for, so the
/// operator sees what is being proposed before the question opens. The call
/// changes a session setting and never the workspace.
#[test]
fn a_shepherd_mode_call_names_the_value_it_asks_for_and_is_no_workspace_change() {
    let args = serde_json::json!({"set": "on"});
    let (name, detail) = tool_presentation(
        "shepherd_mode",
        &args,
        std::path::Path::new("ws"),
        &newt_policy::caveats::Scope::All,
    );
    assert_eq!((name.as_str(), detail.as_str()), ("shepherd_mode", "on"));
    assert!(!crate::agentic::may_change_workspace(
        "shepherd_mode",
        &args
    ));
}

#[test]
fn audit_preserves_whitespace_in_real_paths() {
    let ws = tempfile::TempDir::new().unwrap();
    let (name, detail) = tool_presentation(
        "read_file",
        &serde_json::json!({"path": " leading and trailing "}),
        ws.path(),
        &newt_policy::caveats::Scope::All,
    );

    assert_eq!(name, "read_file");
    assert_eq!(detail, " leading and trailing ");

    let (name, detail) = tool_presentation(
        "run_command",
        &serde_json::json!({"command": "cd nested && printf exact-command"}),
        ws.path(),
        &newt_policy::caveats::Scope::All,
    );
    assert_eq!(name, "run_command");
    assert_eq!(detail, "cd nested && printf exact-command");
}

#[tokio::test]
async fn find_error_uses_the_same_spill_boundary() {
    let ws = tempfile::TempDir::new().unwrap();
    let caveats = caveats_rw(ws.path());
    let (out, rendered) = run_tool_captured(
        "find",
        serde_json::json!({"path": "missing", "name": "*.rs", "type": "f"}),
        ws.path(),
        &caveats,
        &mut NoMcp,
    )
    .await;

    // #2771: the root reaches both the model result and the existing display
    // block; long platform-specific temp paths may wrap in the latter.
    assert_eq!(
        out,
        format!(
            "error: no such path 'missing'\nresolved to `{}`",
            dunce::simplified(&ws.path().join("missing")).display()
        )
    );
    assert!(
        rendered
            .starts_with("⚙  find: missing (name=*.rs, type=f)\n▒ error: no such path 'missing'\n"),
        "{rendered}"
    );
    assert!(rendered.contains("resolved to"), "{rendered}");
    assert!(rendered.ends_with("…\n"), "{rendered}");
    assert_eq!(rendered.matches("⚙  find:").count(), 1);
}

struct EmptyRemote;

#[async_trait::async_trait]
impl McpTools for EmptyRemote {
    fn handles(&self, name: &str) -> bool {
        name == "test__get_empty"
    }

    fn tool_defs(&self) -> Vec<serde_json::Value> {
        Vec::new()
    }

    async fn call(&mut self, _leased: &LeasedMcpCall<'_>) -> String {
        String::new()
    }
}

#[tokio::test]
async fn empty_tool_result_still_commits_a_complete_spill_block() {
    let ws = tempfile::TempDir::new().unwrap();
    let caveats = caveats_rw(ws.path());
    let (out, rendered) = run_tool_captured(
        "test__get_empty",
        serde_json::json!({}),
        ws.path(),
        &caveats,
        &mut EmptyRemote,
    )
    .await;

    assert!(out.is_empty());
    assert_eq!(
        rendered,
        "⚙  test__get_empty: {}\n\
             ▒ (no output)\n\
             …\n"
    );
}

#[tokio::test]
async fn unknown_tool_has_exactly_one_complete_audit_block() {
    let ws = tempfile::TempDir::new().unwrap();
    let caveats = caveats_rw(ws.path());
    let (out, rendered) = run_tool_captured(
        "definitely_unknown",
        serde_json::json!({}),
        ws.path(),
        &caveats,
        &mut NoMcp,
    )
    .await;

    assert!(out.contains("unknown tool"), "got: {out}");
    assert_eq!(rendered.matches("⚙  definitely_unknown:").count(), 1);
    assert_eq!(rendered.matches("…\n").count(), 1);
    assert_eq!(rendered.matches("▒ unknown tool:").count(), 1);
}

#[tokio::test]
async fn pre_set_cancellation_closes_the_block_without_polling_a_mutation() {
    let ws = tempfile::TempDir::new().unwrap();
    let caveats = caveats_rw(ws.path());
    let args = serde_json::json!({"path": "must-not-exist.txt", "content": "blocked"});
    let cancel = std::sync::atomic::AtomicBool::new(true);
    let mut display = crate::agentic::display::ToolDisplay::new(Vec::new(), false, 80, 3, false);

    let out = execute_tool_with_display_cancellable(
        &mut display,
        "write_file",
        &args,
        &ws.path().to_string_lossy(),
        false,
        20,
        &caveats,
        &mut NoMcp,
        ToolCollaborators::default(),
        false,
        PromptDisposition::Act,
        Some(&cancel),
    )
    .await
    .expect("legacy fixture has no durable writer");

    assert!(out.is_none());
    assert!(!ws.path().join("must-not-exist.txt").exists());
    assert_eq!(
        String::from_utf8(display.into_inner()).unwrap(),
        "⚙  write_file: must-not-exist.txt (7 bytes)\n\
             ▒ error: write_file interrupted — tool cancelled before completion\n\
             …\n"
    );
}

#[tokio::test]
async fn prompt_read_central_display_never_echoes_recovered_prompt_text() {
    let ws = tempfile::TempDir::new().unwrap();
    let caveats = caveats_rw(ws.path());
    let exact = "operator secret that must reach only the model";
    let context = PromptReadContext::new(None, exact, None);
    let (out, rendered) = run_tool_captured_with_context(
        "prompt_read",
        serde_json::json!({}),
        ws.path(),
        &caveats,
        &mut NoMcp,
        Some(context),
        None,
    )
    .await;

    let model: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(model["model_text"], exact);
    assert_eq!(rendered.matches("⚙  prompt_read:").count(), 1);
    assert!(rendered.contains("ephemeral prompt: returned"));
    assert!(!rendered.contains(exact));
}

#[tokio::test]
async fn artifact_read_central_display_never_echoes_recovered_body() {
    let ws = tempfile::TempDir::new().unwrap();
    let caveats = caveats_rw(ws.path());
    let prompt = PromptId::new();
    let secret = "artifact body that must reach only the model";
    let store = SessionArtifactStore::new("central-display-test").unwrap();
    let record = store
        .append_artifact(
            prompt,
            prompt,
            NewPromptArtifact::new(ArtifactKind::Decision, ArtifactRelation::DerivedFrom)
                .with_body(secret),
        )
        .unwrap();
    let context = ArtifactReadContext::new(Some(prompt), Some(prompt), Some(prompt), Some(&store));
    let (out, rendered) = run_tool_captured_with_context(
        "artifact_read",
        serde_json::json!({"address": record.id.to_string()}),
        ws.path(),
        &caveats,
        &mut NoMcp,
        None,
        Some(context),
    )
    .await;

    let model: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(model["artifact"]["body"], secret);
    assert_eq!(rendered.matches("⚙  artifact_read:").count(), 1);
    let visible = rendered.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(visible.contains(&format!(
        "returned {} of {} body characters",
        secret.chars().count(),
        secret.chars().count()
    )));
    assert!(!rendered.contains(secret));
}

#[tokio::test]
async fn render_report_has_one_header_document_and_ack_block() {
    let ws = tempfile::TempDir::new().unwrap();
    let caveats = caveats_rw(ws.path());
    let (out, rendered) = run_tool_captured(
        "render_report",
        serde_json::json!({
            "title": "Build status",
            "body": "All required checks passed."
        }),
        ws.path(),
        &caveats,
        &mut NoMcp,
    )
    .await;

    assert!(out.starts_with("report rendered:"), "got: {out}");
    assert_eq!(rendered.matches("⚙  render_report:").count(), 1);
    assert_eq!(rendered.matches("All required checks passed.").count(), 1);
    assert_eq!(rendered.matches("▒ report rendered:").count(), 1);
}

async fn run_tool_captured(
    name: &str,
    args: serde_json::Value,
    ws: &std::path::Path,
    caveats: &Caveats,
    mcp: &mut dyn McpTools,
) -> (String, String) {
    run_tool_captured_with_context(name, args, ws, caveats, mcp, None, None).await
}

async fn run_tool_captured_with_context(
    name: &str,
    args: serde_json::Value,
    ws: &std::path::Path,
    caveats: &Caveats,
    mcp: &mut dyn McpTools,
    prompt_context: Option<PromptReadContext<'_>>,
    artifact_context: Option<ArtifactReadContext<'_>>,
) -> (String, String) {
    run_tool_captured_with_context_and_live(
        name,
        args,
        ws,
        caveats,
        mcp,
        prompt_context,
        artifact_context,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn run_tool_captured_with_context_and_live(
    name: &str,
    args: serde_json::Value,
    ws: &std::path::Path,
    caveats: &Caveats,
    mcp: &mut dyn McpTools,
    prompt_context: Option<PromptReadContext<'_>>,
    artifact_context: Option<ArtifactReadContext<'_>>,
    live_output: Option<std::sync::Arc<dyn crate::agentic::LiveOutput>>,
) -> (String, String) {
    let mut display = crate::agentic::display::ToolDisplay::new(Vec::new(), false, 80, 3, false);
    // Display fixtures approve only their injected remote tool. Persona
    // preferences must not be used as an authorization fixture.
    let remote = mcp.handles(name);
    let mut gate = MockGate::new(true, caveats);
    let out = execute_tool_with_display_cancellable(
        &mut display,
        name,
        &args,
        &ws.to_string_lossy(),
        false,
        20,
        caveats,
        mcp,
        ToolCollaborators {
            prompt_context,
            artifact_context,
            live_output,
            permission_gate: remote.then_some(&mut gate as &mut dyn PermissionGate),
            ..Default::default()
        },
        false,
        PromptDisposition::Act,
        None,
    )
    .await
    .expect("legacy fixture has no durable writer")
    .expect("uncancelled test dispatch should complete");
    let rendered = String::from_utf8(display.into_inner()).unwrap();
    (out, rendered)
}

#[cfg(not(windows))]
#[tokio::test]
#[cfg(feature = "confine")]
async fn live_shell_observation_does_not_change_headless_completion_bytes() {
    let _lock = super::super::disable_ocap_tests::env_lock().await;
    let _ocap = super::super::disable_ocap_tests::EnvVar::set("NEWT_DISABLE_OCAP", "0");
    #[derive(Default)]
    struct CapturedLiveOutput {
        events: std::sync::Mutex<Vec<String>>,
    }
    impl crate::agentic::LiveOutput for CapturedLiveOutput {
        fn start(&self, _generation: u64) {
            self.events.lock().unwrap().push("start".into());
        }
        fn write(&self, _generation: u64, _stream: crate::agentic::LiveOutputStream, chunk: &[u8]) {
            self.events
                .lock()
                .unwrap()
                .push(String::from_utf8_lossy(chunk).into_owned());
        }
        fn finish(&self, _generation: u64) {
            self.events.lock().unwrap().push("finish".into());
        }
        fn abandon(&self, _generation: u64) {
            self.events.lock().unwrap().push("abandon".into());
        }
    }

    let ws = tempfile::TempDir::new().unwrap();
    let caveats = Caveats {
        exec: newt_policy::caveats::Scope::only(["echo".to_string()]),
        // This fixture checks streaming bytes, with explicit authority for a
        // real native child on platforms without restricted-network proof.
        net: newt_policy::caveats::Scope::All,
        ..caveats_rw(ws.path())
    };
    let args = serde_json::json!({"command": "echo byte-stable"});
    let (headless_out, headless_rendered) = run_tool_captured_with_context_and_live(
        "run_command",
        args.clone(),
        ws.path(),
        &caveats,
        &mut NoMcp,
        None,
        None,
        None,
    )
    .await;
    let sink = std::sync::Arc::new(CapturedLiveOutput::default());
    let (live_out, live_rendered) = run_tool_captured_with_context_and_live(
        "run_command",
        args,
        ws.path(),
        &caveats,
        &mut NoMcp,
        None,
        None,
        Some(sink.clone()),
    )
    .await;

    assert_eq!(live_out, headless_out);
    assert_eq!(live_rendered.as_bytes(), headless_rendered.as_bytes());
    assert!(
        !headless_rendered.as_bytes().contains(&0x1b),
        "headless completion emitted cursor-control bytes: {headless_rendered:?}"
    );
    let events = sink.events.lock().unwrap();
    assert_eq!(events.first().map(String::as_str), Some("start"));
    assert_eq!(events.last().map(String::as_str), Some("finish"));
    assert!(
        events.iter().any(|event| event.contains("byte-stable")),
        "live events: {events:?}; model output: {live_out:?}"
    );
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:03 EST | Date: 2026-12-25
