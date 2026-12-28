# newt-acp-worker

Run `newt worker` to exchange one JSON-RPC message per line over stdio.

## ACP v1 text sessions

The [protocol fixture](../spec/acp-v1.json) shows example requests and
expected stop reasons.
Send `initialize` with protocol version 1. Open a session with
`session/new`, an absolute working directory and an empty `mcpServers`
list. Use the returned `sessionId` in `session/prompt`. A normal turn
produces a text update and ends with `end_turn`.

The worker accepts one active prompt at a time. To stop it, send
[`session/cancel`](https://agentclientprotocol.com/protocol/prompt-turn)
as a notification. Wait for the original prompt to finish. The worker
returns `cancelled` once it observes the abort. If the reply already
finished, the client still receives its text and `end_turn`.
A busy response means the previous turn still owns the worker.
[Lookout](../docs/decisions/helm.md#observe-an-acp-cancellation) can
display this progress using the existing event journal.

Text sessions retain their own messages for this connection. They
cannot run tools, write files, load prior sessions or start MCP servers.

## Coding dispatch

The existing `new_session`, `set_session_model` and `prompt` methods
use separate coding sessions. The worker edits files and returns a
`TaskReply` with the model id, diff and empty-diff flag. It never stages,
commits or pushes the edits. These methods retain the existing operator
identity, authorization checks, metrics and model scoring contract.

Part of [Newt-Agent](https://github.com/Gilamonster-Foundation/newt-agent), a
free, friendly, local agentic coder.

## License

Apache-2.0

Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 13:37 EST | Date: 2026-12-27
