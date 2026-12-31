//! Dock observations describe a request and its reply. A lost connection
//! or reply cannot establish whether a worker failed or a mutation ran.
use super::DockReply;
use agent_mesh_bus::BusError;

/// Preserve the v1 Error envelope so older peers can still surface a
/// denial. Only our explicit discriminator marks an operator refusal.
const REFUSAL: &str = "dock-refused: ";

pub(super) fn refused(message: &str) -> DockReply {
    DockReply::Error(format!("{REFUSAL}{message}"))
}

/// How the most recent request ended. No variant grants a retry.
#[derive(Debug, thiserror::Error)]
pub enum DockError {
    #[error("unreachable: {0}")]
    Unreachable(#[source] Box<BusError>),
    #[error("timeout: {0}")]
    Timeout(String),
    #[error("refused: {0}")]
    Refused(String),
    #[error("no such session on the peer")]
    NotFound,
    #[error("{0}")]
    Error(String),
}

impl DockError {
    /// No live carrier is available for this route.
    pub fn unreachable(message: impl Into<String>) -> Self {
        Self::Unreachable(Box::new(BusError::Unreachable(message.into())))
    }

    pub(super) fn unexpected(reply: DockReply) -> Self {
        match reply {
            DockReply::NotFound => Self::NotFound,
            DockReply::Error(message) => {
                if let Some(reason) = message.strip_prefix(REFUSAL) {
                    Self::Refused(reason.to_owned())
                } else {
                    Self::Error(message)
                }
            }
            // An unexpected success may contain another session's transcript.
            // Do not include it in an error or a log.
            _ => Self::Error("unexpected dock reply".into()),
        }
    }
}

impl From<BusError> for DockError {
    fn from(error: BusError) -> Self {
        let message = error.to_string();
        match error {
            BusError::NotRunning
            | BusError::NoSubscriber(_)
            | BusError::Unreachable(_)
            | BusError::LostReply
            | BusError::PeerDisconnected
            | BusError::Transport(_)
            | BusError::TransportBackend(_) => Self::Unreachable(Box::new(error)),
            BusError::Timeout(_) => Self::Timeout(message),
            BusError::SessionRefused(_) | BusError::ForeignPeer { .. } => Self::Refused(message),
            _ => Self::Error(message),
        }
    }
}

impl From<serde_json::Error> for DockError {
    fn from(error: serde_json::Error) -> Self {
        Self::Error(error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transport_loss_is_distinct_from_a_refusal_or_missing_session() {
        assert!(matches!(
            DockError::from(BusError::LostReply),
            DockError::Unreachable(_)
        ));
        assert!(matches!(
            DockError::from(BusError::Timeout(std::time::Duration::ZERO)),
            DockError::Timeout(_)
        ));
        assert!(matches!(
            DockError::unexpected(refused("operator")),
            DockError::Refused(_)
        ));
        assert!(matches!(
            DockError::unexpected(DockReply::NotFound),
            DockError::NotFound
        ));
        assert!(matches!(
            DockError::unexpected(DockReply::Error("disabled".into())),
            DockError::Error(_)
        ));
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 11:25 EST | Date: 2026-12-26
