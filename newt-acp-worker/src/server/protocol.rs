//! One JSON-RPC stream, one active prompt. Version 1 is a text surface.
//! Legacy edit dispatches use a separate session variant and keep their
//! existing authority. No text call can enter the edit dispatcher.
use super::{error_response, host_from_endpoint, write_response, AcpServer, ManagedSession};
use newt_core::{agentic::DrivenTurn, worker_roster::AcpTurn, SessionId};
use newt_inference::{backend::Message, ChatRequest};
use newt_policy::{CaveatsExt, CountBoundExt};
use serde_json::{json, Value};
use std::{path::PathBuf, time::Duration};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, BufReader};
use tokio::time::Instant;

struct Prompt {
    id: Value,
    session: SessionId,
    text: String,
    worker: DrivenTurn<Option<String>>,
    cancelling: bool,
    observe_at: Option<Instant>,
}

async fn observe_at(deadline: Option<Instant>) {
    match deadline {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

fn session_id(params: &Value) -> anyhow::Result<SessionId> {
    Ok(params["sessionId"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("sessionId required"))?
        .parse()?)
}

fn text_prompt(params: &Value) -> anyhow::Result<String> {
    let content = params["prompt"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("prompt blocks required"))?;
    let mut text = String::new();
    for block in content {
        anyhow::ensure!(block["type"] == "text", "only text blocks are supported");
        text.push_str(
            block["text"]
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("text required"))?,
        );
    }
    anyhow::ensure!(!text.trim().is_empty(), "text required");
    Ok(text)
}

impl AcpServer {
    async fn observe(&self, session: SessionId, state: AcpTurn) {
        let Some(path) = self.journal.clone() else {
            return;
        };
        // A disabled or unavailable observer cannot suppress cancellation.
        if !matches!(
            tokio::task::spawn_blocking(move || state.record(&path, session)).await,
            Ok(Ok(()))
        ) {
            tracing::warn!("ACP status could not be recorded");
        }
    }

    async fn open_text_session(&self, params: &Value) -> anyhow::Result<Value> {
        let cwd = PathBuf::from(
            params["cwd"]
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("cwd required"))?,
        );
        anyhow::ensure!(
            cwd.is_absolute() && cwd.is_dir(),
            "cwd must be an absolute directory"
        );
        anyhow::ensure!(
            params["mcpServers"].as_array().is_some_and(Vec::is_empty),
            "provide an empty mcpServers list"
        );
        let session = SessionId::new();
        self.sessions
            .lock()
            .await
            .insert(session, ManagedSession::Text(cwd, ChatRequest::new()));
        Ok(json!({"sessionId":session}))
    }

    async fn start_text(&self, id: Value, params: &Value) -> anyhow::Result<Prompt> {
        let session = session_id(params)?;
        let text = text_prompt(params)?;
        let request = {
            let sessions = self.sessions.lock().await;
            let Some(ManagedSession::Text(cwd, history)) = sessions.get(&session) else {
                anyhow::bail!("unknown text session");
            };
            let host = self.backend.endpoint().map(host_from_endpoint);
            let caveats = self
                .identity
                .caveats_for_dispatch(host, Some(&cwd.to_string_lossy()))?;
            anyhow::ensure!(
                caveats.max_calls.permits_one_more(0)
                    && host.is_none_or(|h| caveats.permits_net(h)),
                "inference not permitted"
            );
            history.clone().user(text.clone())
        };
        let backend = self.backend.clone();
        let worker = DrivenTurn::spawn(
            move || async move {
                backend
                    .complete(request)
                    .await
                    .map(|reply| Some(reply.content))
                    .map_err(|err| err.to_string())
            },
            Ok(None),
        );
        self.observe(session, AcpTurn::Started).await;
        Ok(Prompt {
            id,
            session,
            text,
            worker,
            cancelling: false,
            observe_at: None,
        })
    }

    async fn cancel_text(&self, prompt: Option<&mut Prompt>, params: &Value) {
        let Some(turn) = prompt else { return };
        if turn.cancelling || session_id(params).ok() != Some(turn.session) {
            return;
        }
        turn.cancelling = true;
        turn.worker.request_cancel();
        // A timer may record the continued wait. It can never establish
        // termination. Only the driver's final result does that.
        turn.observe_at = Some(Instant::now() + Duration::from_secs(1));
        self.observe(turn.session, AcpTurn::CancelRequested).await;
    }

    async fn finish_text<W: AsyncWrite + Unpin>(
        &self,
        writer: &mut W,
        turn: Prompt,
        result: Result<Option<String>, String>,
    ) -> anyhow::Result<()> {
        let response = match result {
            // Only the driver's cancellation arm can confirm an abort.
            // A completed reply may still be draining its runtime when
            // a late notification arrives.
            Ok(None) if turn.cancelling => {
                self.observe(turn.session, AcpTurn::Terminated).await;
                json!({"jsonrpc":"2.0","id":turn.id,"result":{"stopReason":"cancelled"}})
            }
            Ok(Some(text)) => {
                if let Some(ManagedSession::Text(_, history)) =
                    self.sessions.lock().await.get_mut(&turn.session)
                {
                    history.messages.push(Message::user(turn.text));
                    history.messages.push(Message::assistant(text.clone()));
                }
                self.observe(turn.session, AcpTurn::Completed).await;
                write_response(writer, &json!({
                    "jsonrpc":"2.0","method":"session/update",
                    "params":{"sessionId":turn.session,"update":{
                        "sessionUpdate":"agent_message_chunk","content":{"type":"text","text":text}
                    }}
                })).await?;
                json!({"jsonrpc":"2.0","id":turn.id,"result":{"stopReason":"end_turn"}})
            }
            Ok(None) | Err(_) => {
                // Losing a response cannot settle an outstanding cancel.
                if !turn.cancelling {
                    self.observe(turn.session, AcpTurn::Unknown).await;
                }
                error_response(turn.id, -32603, "worker did not return a reply")
            }
        };
        write_response(writer, &response).await
    }

    pub(super) async fn serve<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
        self,
        reader: R,
        mut writer: W,
    ) -> anyhow::Result<()> {
        let mut lines = BufReader::new(reader).lines();
        let mut active: Option<Prompt> = None;
        let mut eof = false;
        let mut initialized = false;
        loop {
            let line = if let Some(turn) = active.as_mut() {
                tokio::select! {
                    biased;
                    result = turn.worker.wait() => {
                        let done = active.take().expect("active prompt");
                        self.finish_text(&mut writer, done, result).await?;
                        continue;
                    }
                    () = observe_at(turn.observe_at) => {
                        turn.observe_at = None;
                        self.observe(turn.session, AcpTurn::StillRunning).await;
                        continue;
                    }
                    line = lines.next_line(), if !eof => line?,
                }
            } else if eof {
                break;
            } else {
                lines.next_line().await?
            };
            let Some(line) = line else {
                eof = true;
                continue;
            };
            if line.trim().is_empty() {
                continue;
            }
            let request: Value = match serde_json::from_str(&line) {
                Ok(value) => value,
                Err(err) => {
                    write_response(
                        &mut writer,
                        &error_response(Value::Null, -32700, &format!("Parse error: {err}")),
                    )
                    .await?;
                    continue;
                }
            };
            let method = request["method"].as_str().unwrap_or_default();
            let params = &request["params"];
            let Some(id) = request.get("id").cloned() else {
                if method == "session/cancel" {
                    self.cancel_text(active.as_mut(), params).await;
                }
                continue;
            };
            let response = match method {
                _ if active.is_some() => {
                    error_response(id, -32000, "worker already has an active prompt")
                }
                "session/prompt" | "session/new" if !initialized => {
                    error_response(id, -32002, "initialize first")
                }
                "session/new" => reply(id, self.open_text_session(params).await, -32602),
                "session/prompt" => match self.start_text(id.clone(), params).await {
                    Ok(turn) => {
                        active = Some(turn);
                        continue;
                    }
                    Err(err) => error_response(id, -32602, &err.to_string()),
                },
                "session/cancel" => {
                    error_response(id, -32600, "session/cancel must be a notification")
                }
                "initialize" | "new_session" | "set_session_model" | "prompt" => {
                    let result = self.handle(method, params.clone()).await;
                    if method == "initialize" && result.is_ok() {
                        initialized = true;
                    }
                    reply(id, result, -32603)
                }
                _ => error_response(id, -32601, &format!("method not found: {method}")),
            };
            write_response(&mut writer, &response).await?;
        }
        Ok(())
    }
}

fn reply(id: Value, result: anyhow::Result<Value>, code: i32) -> Value {
    match result {
        Ok(result) => json!({"jsonrpc":"2.0","id":id,"result":result}),
        Err(error) => error_response(id, code, &error.to_string()),
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 18:18 EST | Date: 2026-12-26
