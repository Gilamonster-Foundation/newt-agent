//! Stdio JSON-RPC 2.0 server for MCP.
//!
//! **COPIED VERBATIM from `newt-mcp-server/src/server.rs`** (Phase 21,
//! [`docs/design/centaur-data-scientist.md`](../../../docs/design/centaur-data-scientist.md)).
//! This ~130-line JSON-RPC core is identical to the one the code MCP server
//! uses; the duplication is **deliberate and temporary** — it will be deleted
//! once the planned step 21.0 `newt-mcp-rpc` extraction gives both servers a
//! single shared crate. Until that lands, copying keeps `newt-mcp-data` a
//! self-contained, dependency-light "engine + adapter" binary (no cross-crate
//! coupling to `newt-mcp-server`, which drags in inference and agent-bridle).
//!
//! Generic over reader/writer so tests can use in-memory streams
//! instead of stdin/stdout.
//!
//! Handlers are async — each handler returns a boxed future. Sync work
//! still wraps trivially via `Box::pin(async move { ... })`.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;

use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

/// Future returned by a [`Handler`]: produces a JSON-RPC `result` value
/// or an `anyhow::Error` to surface as `-32603`.
pub type HandlerFuture = Pin<Box<dyn Future<Output = anyhow::Result<Value>> + Send + 'static>>;

/// An async JSON-RPC handler: receives `params` and returns a boxed
/// future of the result.
pub type Handler = Box<dyn Fn(Value) -> HandlerFuture + Send + Sync>;

/// Minimal JSON-RPC 2.0 server that dispatches by method name.
pub struct McpServer {
    handlers: HashMap<String, Handler>,
}

impl Default for McpServer {
    fn default() -> Self {
        Self::new()
    }
}

impl McpServer {
    pub fn new() -> Self {
        Self {
            handlers: HashMap::new(),
        }
    }

    /// Register an async handler for a JSON-RPC method.
    ///
    /// Accepts any closure returning a `Send + 'static` future. The
    /// future is boxed once at registration time so dispatch can call
    /// every handler through a uniform [`HandlerFuture`].
    pub fn register<F, Fut>(&mut self, method: &str, handler: F)
    where
        F: Fn(Value) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = anyhow::Result<Value>> + Send + 'static,
    {
        let boxed: Handler = Box::new(move |params| Box::pin(handler(params)));
        self.handlers.insert(method.to_string(), boxed);
    }

    /// Run the server over stdin/stdout.
    pub async fn run_stdio(&self) -> anyhow::Result<()> {
        self.run(tokio::io::stdin(), tokio::io::stdout()).await
    }

    /// Run the server over arbitrary async reader/writer.
    ///
    /// Reads newline-delimited JSON-RPC requests from `reader`,
    /// dispatches to registered handlers, writes JSON-RPC responses
    /// to `writer`.
    pub async fn run<R, W>(&self, reader: R, mut writer: W) -> anyhow::Result<()>
    where
        R: tokio::io::AsyncRead + Unpin,
        W: tokio::io::AsyncWrite + Unpin,
    {
        let buf = BufReader::new(reader);
        let mut lines = buf.lines();

        while let Some(line) = lines.next_line().await? {
            if line.trim().is_empty() {
                continue;
            }

            let request: Value = match serde_json::from_str(&line) {
                Ok(v) => v,
                Err(e) => {
                    let resp = serde_json::json!({
                        "jsonrpc": "2.0",
                        "id": null,
                        "error": { "code": -32700, "message": format!("Parse error: {e}") }
                    });
                    write_response(&mut writer, &resp).await?;
                    continue;
                }
            };

            let id = request.get("id");
            let method = request.get("method").and_then(Value::as_str);
            // These handlers serve requests only. A notification has no ID
            // and must neither invoke a tool nor receive a reply.
            if id.is_none() && method.is_some() {
                continue;
            }
            let method = method.unwrap_or_default();
            let params = request.get("params").cloned().unwrap_or(Value::Null);

            let response = match self.handlers.get(method) {
                Some(handler) => match handler(params).await {
                    Ok(result) => serde_json::json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": result
                    }),
                    Err(e) => serde_json::json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": { "code": -32603, "message": e.to_string() }
                    }),
                },
                None => serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": -32601, "message": format!("Method not found: {method}") }
                }),
            };

            write_response(&mut writer, &response).await?;
        }

        Ok(())
    }
}

/// Write a JSON-RPC response as a single newline-terminated line.
async fn write_response<W: tokio::io::AsyncWrite + Unpin>(
    writer: &mut W,
    response: &Value,
) -> anyhow::Result<()> {
    let mut out = serde_json::to_string(response)?;
    out.push('\n');
    writer.write_all(out.as_bytes()).await?;
    writer.flush().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Helper: send one JSON-RPC request through the server and return the parsed response.
    async fn roundtrip(server: &McpServer, request: &Value) -> Value {
        let input = format!("{}\n", serde_json::to_string(request).unwrap());
        let mut output: Vec<u8> = Vec::new();

        server.run(input.as_bytes(), &mut output).await.unwrap();

        let response_str = String::from_utf8(output).unwrap();
        serde_json::from_str(response_str.trim()).unwrap()
    }

    /// Helper: send raw bytes through the server and return the parsed response.
    async fn roundtrip_raw(server: &McpServer, raw: &str) -> Value {
        let mut output: Vec<u8> = Vec::new();

        server.run(raw.as_bytes(), &mut output).await.unwrap();

        let response_str = String::from_utf8(output).unwrap();
        serde_json::from_str(response_str.trim()).unwrap()
    }

    #[tokio::test]
    async fn echo_handler() {
        let mut server = McpServer::new();
        server.register("echo", |v| async move { Ok(v) });

        let request = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "echo",
            "params": { "msg": "hello" }
        });

        let resp = roundtrip(&server, &request).await;
        assert_eq!(resp["id"], 1);
        assert_eq!(resp["result"]["msg"], "hello");
        assert_eq!(resp["jsonrpc"], "2.0");
    }

    #[tokio::test]
    async fn unknown_method_returns_error() {
        let server = McpServer::new();

        let request = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 42,
            "method": "nonexistent"
        });

        let resp = roundtrip(&server, &request).await;
        assert_eq!(resp["error"]["code"], -32601);
        assert!(resp["error"]["message"]
            .as_str()
            .unwrap()
            .contains("nonexistent"));
    }

    #[tokio::test]
    async fn malformed_json_returns_parse_error() {
        let server = McpServer::new();
        let resp = roundtrip_raw(&server, "{{{{not json}}}}\n").await;
        assert_eq!(resp["error"]["code"], -32700);
        assert!(resp["error"]["message"]
            .as_str()
            .unwrap()
            .contains("Parse error"));
    }

    #[tokio::test]
    async fn handler_error_returns_internal_error() {
        let mut server = McpServer::new();
        server.register("fail", |_| async move { anyhow::bail!("something broke") });

        let request = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "fail"
        });

        let resp = roundtrip(&server, &request).await;
        assert_eq!(resp["error"]["code"], -32603);
        assert!(resp["error"]["message"]
            .as_str()
            .unwrap()
            .contains("something broke"));
    }

    #[tokio::test]
    async fn blank_lines_skipped() {
        let mut server = McpServer::new();
        server.register("ping", |_| async move { Ok(serde_json::json!("pong")) });

        let input = format!(
            "\n\n{}\n\n",
            serde_json::to_string(&serde_json::json!({
                "jsonrpc": "2.0", "id": 1, "method": "ping"
            }))
            .unwrap()
        );

        let mut output: Vec<u8> = Vec::new();
        server.run(input.as_bytes(), &mut output).await.unwrap();

        let response_str = String::from_utf8(output).unwrap();
        let resp: Value = serde_json::from_str(response_str.trim()).unwrap();
        assert_eq!(resp["result"], "pong");
    }

    #[tokio::test]
    async fn notifications_are_silent_and_do_not_invoke_request_handlers() {
        let mut server = McpServer::new();
        server.register("tools/call", |_| async { panic!("unexpected tool call") });

        let input = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}
{"jsonrpc":"2.0","method":"tools/call"}
"#;
        let mut output = Vec::new();
        server.run(input.as_bytes(), &mut output).await.unwrap();
        assert!(output.is_empty(), "{}", String::from_utf8_lossy(&output));
    }

    #[tokio::test]
    async fn explicit_null_id_is_distinct_from_an_omitted_id() {
        let request = serde_json::json!({"jsonrpc": "2.0", "id": null, "method": "missing"});
        let resp = roundtrip(&McpServer::new(), &request).await;
        assert_eq!(resp.get("id"), Some(&Value::Null));
        assert_eq!(resp["error"]["code"], -32601);
    }

    #[tokio::test]
    async fn async_handler_awaits_real_future() {
        // A handler that actually awaits something — proves the async
        // dispatch path works, not just the wrap-a-ready-value path.
        let mut server = McpServer::new();
        server.register("delayed", |_| async move {
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            Ok(serde_json::json!("awoken"))
        });

        let request = serde_json::json!({
            "jsonrpc": "2.0", "id": 1, "method": "delayed"
        });

        let resp = roundtrip(&server, &request).await;
        assert_eq!(resp["result"], "awoken");
    }
}
