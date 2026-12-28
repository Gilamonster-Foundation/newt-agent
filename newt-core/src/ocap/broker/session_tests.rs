//! #1599. Only the transport is synthetic. Bridle supplies the child,
//! request, session lifetime, and reply channel used in production.

use super::super::tests::{approval, credential, grant, LABEL, TARGET, VALUE};
use super::*;
use crate::event_journal::{read_head, read_jsonl, verify_chain};
use crate::ocap::{scoped_session_disclosure, session_disclosure_filter, verify_b1};
use agent_bridle::{Caveats, Gate, Scope, Tool, ToolContext, ToolResult};
use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::time::Duration;

struct Fixture;

#[async_trait::async_trait]
impl Tool for Fixture {
    fn name(&self) -> &str {
        "isolated-status"
    }

    fn schema(&self) -> serde_json::Value {
        serde_json::json!({})
    }

    async fn invoke(&self, _: serde_json::Value, _: &ToolContext) -> ToolResult<serde_json::Value> {
        unreachable!()
    }
}

fn compile_fixture(dir: &Path) -> PathBuf {
    let source = dir.join("status.rs");
    std::fs::write(
        &source,
        r#"
fn main() {
    println!("fixture-status");
    let mut result = String::new();
    std::io::stdin().read_line(&mut result).unwrap();
    if result != "ok\n" {
        std::process::exit(2);
    }
}
"#,
    )
    .unwrap();
    let binary = dir.join("status");
    let status = std::process::Command::new("rustc")
        .args(["--edition=2021", "-o"])
        .arg(&binary)
        .arg(source)
        .status()
        .unwrap();
    assert!(status.success());
    binary.canonicalize().unwrap()
}

fn launch(binary: &Path, timeout: Duration) -> ToolResult<IsolatedSession> {
    let file = binary.to_str().unwrap().to_owned();
    let grant = Caveats {
        exec: Scope::only([file.clone()]),
        fs_read: Scope::only([file]),
        fs_write: Scope::none(),
        net: Scope::none(),
        ..Caveats::top()
    };
    let context = Gate::new(0).authorize(&Fixture, &grant)?;
    IsolatedSession::spawn(&context, binary, timeout)
}

struct Sink<'a> {
    sent: &'a Cell<u32>,
}

impl Transport for Sink<'_> {
    async fn prepare(&self, approved: &ApprovedGet<'_>) -> Result<RequestBuilder, FailClosed> {
        Ok(reqwest::Client::new().get(approved.destination.clone()))
    }

    async fn send(self, builder: RequestBuilder) -> Result<(), FailClosed> {
        let request = builder.build().unwrap();
        assert_eq!(request.method(), reqwest::Method::GET);
        assert_eq!(request.url().as_str(), TARGET);
        let authorization = &request.headers()[reqwest::header::AUTHORIZATION];
        assert!(authorization.is_sensitive());
        assert_eq!(authorization.to_str().unwrap(), format!("Bearer {VALUE}"));
        self.sent.set(self.sent.get() + 1);
        Ok(())
    }
}

#[tokio::test(flavor = "current_thread")]
#[serial_test::serial]
async fn a_real_session_authorizes_one_filtered_status_and_no_ambient_privilege() {
    let dir = tempfile::tempdir().unwrap();
    let binary = compile_fixture(dir.path());
    let timeout = Duration::from_secs(10);
    let (credential, grant) = (credential(), grant());
    let approve = || approval(&credential, &grant, dir.path());
    let sent = Cell::new(0);
    let transport = || Sink { sent: &sent };
    let resolved = Cell::new(0);
    let resolve = |label: &ScopedCredential| {
        assert_eq!(label.label, LABEL);
        resolved.set(resolved.get() + 1);
        Some(SecretString::from(VALUE.to_owned()))
    };

    let started = launch(&binary, timeout);
    if !cfg!(any(target_arch = "x86_64", target_arch = "aarch64"))
        || !agent_bridle::landlock_net_is_supported()
    {
        assert!(started.is_err());
        assert!(!verify_b1().is_verified());
        return;
    }
    let session = started.expect("Linux isolation required for the broker test");
    assert!(serve(session, approve(), resolve, transport())
        .await
        .is_err());
    assert_eq!(resolved.get(), 0);
    {
        let _other =
            scoped_session_disclosure(session_disclosure_filter(Some("unrelated-test-data")));
        let session = launch(&binary, timeout).unwrap();
        assert!(serve(session, approve(), resolve, transport())
            .await
            .is_err());
        assert_eq!(resolved.get(), 1);
    }
    let _guard = scoped_session_disclosure(session_disclosure_filter(Some(VALUE)));
    let mismatch = ScopedCredential {
        label: "unrelated".into(),
    };
    let session = launch(&binary, timeout).unwrap();
    let bad = approval(&mismatch, &grant, dir.path());
    assert!(serve(session, bad, resolve, transport()).await.is_err());
    assert_eq!(resolved.get(), 1);
    assert_eq!(sent.get(), 0);

    let session = launch(&binary, timeout).unwrap();
    let receipt = serve(session, approve(), resolve, transport())
        .await
        .unwrap();
    assert!(receipt.is_verified());
    assert_eq!(resolved.get(), 2);
    assert_eq!(sent.get(), 1);
    assert!(!verify_b1().is_verified());

    let path = dir.path().join("broker.jsonl");
    let body = std::fs::read_to_string(&path).unwrap();
    for private in [LABEL, TARGET, VALUE] {
        assert!(!body.contains(private));
        assert!(!format!("{receipt:?}").contains(private));
    }
    let lines = read_jsonl::<super::super::audit::Decision>(&body);
    let head = read_head(&path).unwrap();
    assert!(verify_chain(&lines, Some(&head)).is_empty());
    assert!(format!("{receipt:?}").contains(&head));
    assert_eq!(lines.len(), 6);
    assert!(matches!(lines[0].node.payload.outcome, Outcome::Denied));
    assert!(matches!(
        lines[2].node.payload.outcome,
        Outcome::Failed { .. }
    ));
    assert!(matches!(lines[3].node.payload.outcome, Outcome::Denied));
    assert!(
        matches!(lines[5].node.payload.outcome, Outcome::Served { intent } if intent.to_string() == lines[4].id)
    );

    // The host must recheck the same live request after resolution. Expiry
    // must suppress transport even when the label and credential matched.
    let short = Duration::from_millis(250);
    let session = launch(&binary, short).unwrap();
    let slow_resolver = |_: &ScopedCredential| {
        std::thread::sleep(short + Duration::from_millis(25));
        Some(SecretString::from(VALUE.to_owned()))
    };
    assert!(serve(session, approve(), slow_resolver, transport())
        .await
        .is_err());
    assert_eq!(sent.get(), 1);

    // A damaged journal stops the next operation before credential lookup.
    std::fs::write(&path, "incomplete").unwrap();
    let session = launch(&binary, timeout).unwrap();
    assert!(serve(session, approve(), resolve, transport())
        .await
        .is_err());
    assert_eq!(resolved.get(), 2);
    assert_eq!(sent.get(), 1);
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 19:08 EST | Date: 2026-12-25
