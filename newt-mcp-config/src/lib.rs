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
//! Depends only on `serde` + `thiserror`: no newt-core, so `newt-mcp-client`
//! can depend on it without a cycle. newt-core re-exports this crate's
//! surface under `newt_core::mcp` / `newt_core::mcp_catalog` /
//! `newt_core::mcp_probe` for existing consumers.
//!
//! Model: GPT-5.6 Sol | Harness: newt-agent | Operator: Shawn Hartsock

pub mod error;
pub mod mcp;
pub mod mcp_catalog;
pub mod mcp_probe;
pub mod secrets;

pub use mcp::*;
pub use secrets::{Secret, SecretRef};
