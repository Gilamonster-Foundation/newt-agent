//! Local error type for the extracted MCP-config crate.
//!
//! The moved code needs two kinds of error:
//!
//! - [`Error`] — the crate's own fallible operations (config + io), a
//!   deliberate copy of the variants newt's `NewtError` carries for this path.
//!   NOT a dependency on newt-core (which would be a cycle: newt-core depends
//!   on this crate). When newt-core wraps these, it maps them into its own
//!   `NewtError::Config` / `NewtError::Io`.
//! - [`McpConfigError`] — moved verbatim from newt-core's `mcp.rs`: the
//!   value-independent parse-error report for a Newt-owned MCP TOML file.
//!
//! Model: GPT-5.6 Sol | Harness: newt-agent | Operator: Shawn Hartsock

use thiserror::Error;

#[derive(Debug, Error)]
pub enum Error {
    #[error("config error: {0}")]
    Config(String),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, Error>;
