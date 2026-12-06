use thiserror::Error;

#[derive(Debug, Error)]
pub enum NewtError {
    #[error("no backend supports tier {0:?}")]
    NoBackendForTier(newt_router::Tier),

    #[error("backend error: {0}")]
    Backend(String),

    #[error("config error: {0}")]
    Config(String),

    #[error(transparent)]
    Dgx(#[from] crate::dgx::DgxNotConfigured),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
}

pub type Result<T> = std::result::Result<T, NewtError>;

/// Bridge the extracted MCP-config crate's error into `NewtError`.
///
/// Deliberately a manual `impl` rather than `#[from]` on the variants: the
/// MCP-config crate carries its OWN `Error::Io` (it must not depend on
/// newt-core, which depends on it), and a `#[from] std::io::Error` on the
/// `Io` arm above already occupies that conversion slot. Mapping here keeps the
/// rendered message identical to what the call site produced before the
/// extraction, so an operator sees the same diagnostic text either way.
impl From<newt_mcp_config::error::Error> for NewtError {
    fn from(err: newt_mcp_config::error::Error) -> Self {
        use newt_mcp_config::error::Error;
        match err {
            Error::Config(msg) => Self::Config(msg),
            Error::Io(io) => Self::Io(io),
        }
    }
}
