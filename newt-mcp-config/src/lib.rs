//! Newt-Agent MCP configuration — server discovery, admission, and the
//! secret-by-reference config types, extracted from `newt_core`.
//!
//! Owns the MCP config surface that used to live in newt-core:
//!
//! - [`mcp`] — `McpServerEntry`, `TransportKind`, discovery/merge across
//!   newt, `~/.newt/mcp.toml`, Claude Code, and Codex sources, and the
//!   `admit` gate.
//! - [`mcp_catalog`] / [`mcp_probe`] — bundled `default.toml` data and their
//!   loaders.
//! - [`secrets`] — the `Secret` / `SecretRef` secret-by-reference primitives
//!   (relocated from `newt_core::agent_identity`).
//!
//! Depends only on serde / toml / toml_edit / url / thiserror / tracing — no
//! newt-core, so `newt-mcp-client` can depend on it without a cycle.
//! Consumers name the modules directly (`newt_mcp_config::mcp`,
//! `newt_mcp_config::mcp_catalog`, `newt_mcp_config::mcp_probe`); newt-core
//! no longer re-exports this surface.
//!
//! Model: GPT-5.6 Sol | Harness: newt-agent | Operator: Shawn Hartsock

pub mod error;
pub mod mcp;
pub mod mcp_catalog;
pub mod mcp_probe;
pub mod secrets;

pub use mcp::*;
pub use secrets::{Secret, SecretRef};
