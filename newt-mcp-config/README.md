# Newt-Agent MCP Configuration

Server discovery, admission, and the secret-by-reference config types for MCP
servers — extracted from `newt-core` so the config surface lives in one crate.

Owns:

- `mcp` — `McpServerEntry`, `TransportKind`, discovery/merge across newt,
  `~/.newt/mcp.toml`, Claude Code, and Codex sources, and the `admit` gate.
- `mcp_catalog` / `mcp_probe` — bundled `default.toml` data and their loaders.
- `secrets` — the `Secret` / `SecretRef` secret-by-reference primitives.

Depends only on `serde` + `thiserror`: no newt-core, so `newt-mcp-client` can
depend on it without a cycle.

License: Apache-2.0.