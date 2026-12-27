//! The fixture is a client contract. These tests observe real JSON-RPC
//! lines and real worker teardown with only inference replaced.
use newt_acp_worker::{AcpServer, WorkerIdentity};
use newt_core::test_guard::hang_guarded;
use newt_core::worker_roster::AcpTurn;
use newt_inference::{ChatReply, ChatRequest, InferenceBackend};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::{mpsc, Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines};
use tokio::sync::Notify;

fn fixture() -> Value {
    serde_json::from_str(include_str!("../../spec/acp-v1.json")).unwrap()
}

struct Client {
    tx: DuplexStream,
    replies: Lines<BufReader<DuplexStream>>,
    worker: tokio::task::JoinHandle<anyhow::Result<()>>,
}

impl Client {
    fn connect(root: &Path, backend: Arc<dyn InferenceBackend>) -> Self {
        let identity = WorkerIdentity::resolve(Some(&root.join("identity.pem")), false).unwrap();
        let server = AcpServer::new(backend)
            .with_identity(identity)
            .with_event_journal(Some(root.join("events.jsonl")));
        let (input, tx) = tokio::io::duplex(8192);
        let (output, rx) = tokio::io::duplex(8192);
        let worker = tokio::spawn(server.run(input, output));
        Self {
            tx,
            replies: BufReader::new(rx).lines(),
            worker,
        }
    }

    async fn send(&mut self, line: &Value) {
        self.tx
            .write_all(format!("{line}\n").as_bytes())
            .await
            .unwrap();
    }

    async fn receive(&mut self) -> Value {
        let line = hang_guarded("ACP reply", self.replies.next_line())
            .await
            .unwrap()
            .unwrap();
        serde_json::from_str(&line).unwrap()
    }

    async fn open(&mut self, root: &Path) -> Value {
        let mut contract = fixture();
        self.send(&contract["initialize"]).await;
        assert_eq!(self.receive().await["result"]["protocolVersion"], 1);
        contract["open"]["params"]["cwd"] = json!(root);
        self.send(&contract["open"]).await;
        let reply = self.receive().await;
        let session = reply["result"]["sessionId"].as_str().unwrap();
        for key in ["prompt", "cancel"] {
            contract[key]["params"]["sessionId"] = json!(session);
        }
        contract
    }

    async fn finish(mut self) {
        drop(self.tx);
        hang_guarded("ACP shutdown", self.worker)
            .await
            .unwrap()
            .unwrap();
        assert!(
            self.replies.next_line().await.unwrap().is_none(),
            "no reply to a notification"
        );
    }
}

struct BlockedBackend {
    entered: Arc<Notify>,
    dropped: Arc<Notify>,
    release: Mutex<Option<mpsc::Receiver<()>>>,
    reply_first: bool,
}

impl BlockedBackend {
    fn gated(reply_first: bool) -> (mpsc::Sender<()>, Arc<Self>) {
        let (release, gate) = mpsc::channel();
        let backend = Arc::new(Self {
            entered: Arc::default(),
            dropped: Arc::default(),
            release: Mutex::new(Some(gate)),
            reply_first,
        });
        (release, backend)
    }
}

struct DropSignal(Arc<Notify>);
impl Drop for DropSignal {
    fn drop(&mut self) {
        self.0.notify_one();
    }
}

#[async_trait::async_trait]
impl InferenceBackend for BlockedBackend {
    fn name(&self) -> &str {
        "blocked"
    }
    fn model_id(&self) -> &str {
        "local"
    }
    fn supports_tier(&self, _: newt_router::Tier) -> bool {
        true
    }

    async fn complete(&self, _: ChatRequest) -> anyhow::Result<ChatReply> {
        let _future = DropSignal(self.dropped.clone());
        let release = self.release.lock().unwrap().take().unwrap();
        let entered = self.entered.clone();
        let job = tokio::task::spawn_blocking(move || {
            entered.notify_one();
            let _ = release.recv();
        });
        if self.reply_first {
            drop(job);
            return Ok(ChatReply {
                content: "finished".into(),
                model_id: "local".into(),
                usage: None,
            });
        }
        job.await?;
        std::future::pending().await
    }
}

/// #2611 I3. Dropping the inference future leaves the worker's blocking
/// job alive. Its runtime must finish before a cancellation is confirmed.
#[tokio::test]
async fn cancel_waits_for_observed_termination() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("events.jsonl");
    let (release, backend) = BlockedBackend::gated(false);
    let mut client = Client::connect(root.path(), backend.clone());
    let mut contract = client.open(root.path()).await;
    client.send(&contract["prompt"]).await;
    hang_guarded("inference began", backend.entered.notified()).await;

    // Cancel cannot affect a different session. A fresh prompt is refused
    // while the current one is still owned by its driver.
    let mut wrong = contract["cancel"].clone();
    wrong["params"]["sessionId"] = json!(newt_core::SessionId::new());
    client.send(&wrong).await;
    contract["prompt"]["id"] = json!(4);
    client.send(&contract["prompt"]).await;
    assert_eq!(client.receive().await["error"]["code"], -32000);
    assert_eq!(AcpTurn::latest(&path, 1).unwrap()[0].1, AcpTurn::Started);

    client.send(&contract["cancel"]).await;
    client.send(&contract["cancel"]).await;
    hang_guarded("inference cancellation", backend.dropped.notified()).await;
    hang_guarded("observed pending cancellation", async {
        loop {
            if let Ok(rows) = AcpTurn::latest(&path, 1) {
                if rows
                    .first()
                    .is_some_and(|(_, state, _)| *state == AcpTurn::StillRunning)
                {
                    break;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await;
    client.send(&contract["prompt"]).await;
    assert_eq!(client.receive().await["id"], 4, "no premature stop reason");
    release.send(()).unwrap();
    assert_eq!(client.receive().await, contract["cancelled"]);
    assert_eq!(AcpTurn::latest(&path, 1).unwrap()[0].1, AcpTurn::Terminated);
    let body = std::fs::read_to_string(&path).unwrap();
    assert_eq!(body.matches("cancel-requested").count(), 1);
    assert!(!body.contains("Describe the change"));
    client.finish().await;
}

/// #2611 I3. A cancel request that arrives while a completed turn is
/// draining its runtime cannot turn that reply into an observed abort.
#[tokio::test]
async fn a_finished_reply_can_win_before_a_cancel_notification() {
    let root = tempfile::tempdir().unwrap();
    let (release, backend) = BlockedBackend::gated(true);
    let mut client = Client::connect(root.path(), backend.clone());
    let mut contract = client.open(root.path()).await;
    client.send(&contract["prompt"]).await;
    hang_guarded("callback began", backend.entered.notified()).await;
    hang_guarded("inference already returned", backend.dropped.notified()).await;
    client.send(&contract["cancel"]).await;
    contract["prompt"]["id"] = json!(4);
    client.send(&contract["prompt"]).await;
    assert_eq!(client.receive().await["error"]["code"], -32000);
    release.send(()).unwrap();
    assert_eq!(client.receive().await["method"], "session/update");
    assert_eq!(client.receive().await, contract["completed"]);
    assert_eq!(
        AcpTurn::latest(&root.path().join("events.jsonl"), 1).unwrap()[0].1,
        AcpTurn::Completed
    );
    client.finish().await;
}

/// #2611 I5. The negotiated session accepts text only and never applies
/// proposed edits or exposes the session to the legacy coding methods.
#[tokio::test]
async fn v1_delivers_one_text_update_and_no_actions() {
    let root = tempfile::tempdir().unwrap();
    let text = "--- a/sample\n+++ b/sample\n@@ -1 +1 @@\n-before\n+after\n";
    std::fs::write(root.path().join("sample"), "before\n").unwrap();
    let backend = Arc::new(tests_common::MockBackend::all_tiers("local", text));
    let mut client = Client::connect(root.path(), backend);
    let contract = client.open(root.path()).await;
    let mut bad = contract["open"].clone();
    bad["params"]["mcpServers"] = json!([{"name":"unavailable"}]);
    client.send(&bad).await;
    assert_eq!(client.receive().await["error"]["code"], -32602);
    let mut unsupported = contract["prompt"].clone();
    unsupported["params"]["prompt"] = json!([{"type":"image"}]);
    client.send(&unsupported).await;
    assert_eq!(client.receive().await["error"]["code"], -32602);
    let session = &contract["prompt"]["params"]["sessionId"];
    client
        .send(&json!({"jsonrpc":"2.0", "id":5, "method":"prompt",
        "params":{"session_id":session, "prompt":"apply"}}))
        .await;
    assert!(client.receive().await.get("error").is_some());
    client.send(&contract["prompt"]).await;
    assert_eq!(
        client.receive().await,
        json!({
            "jsonrpc":"2.0","method":"session/update",
            "params":{"sessionId":session, "update":{
                "sessionUpdate":"agent_message_chunk","content":{"type":"text","text":text}
            }}
        })
    );
    assert_eq!(client.receive().await, contract["completed"]);
    assert_eq!(
        std::fs::read_to_string(root.path().join("sample")).unwrap(),
        "before\n"
    );
    client.send(&contract["cancel"]).await;
    client.finish().await;
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 19:46 EST | Date: 2026-12-26
