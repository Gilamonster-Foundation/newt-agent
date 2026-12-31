//! Read only the session's existing, workspace-fenced records. No action
//! definitions, responder tokens, or raw tool arguments travel in this view.
use super::{DockClient, DockError, DockPeer, DockReply, DockRequest};
use newt_core::worker_roster::{Attention, Source};
use newt_core::ConversationStore;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

/// Session id to current offer id. Open offers include sessions outside
/// ListSessions. Within that recent window, a present None means clear
/// and a missing id means the session's attention status is unknown.
pub type DockAttention = BTreeMap<String, Option<String>>;

/// A read-only projection of a verified transcript and its open offer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DockEvidence {
    pub title: String,
    pub turns: Vec<DockObservedTurn>,
    pub pending: Option<String>,
}

/// Every tool event belongs to its original turn. The turn id comes from
/// that record, not from a new serialization of this projection.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DockObservedTurn {
    pub id: String,
    pub assistant: String,
    pub events: Vec<newt_core::ToolEvent>,
}

pub(super) fn attention(root: &Path, session: Option<&str>) -> DockReply {
    match ConversationStore::observe_workers(root) {
        Ok(workers) => DockReply::Attention(
            workers
                .into_iter()
                .enumerate()
                .filter_map(|(index, worker)| {
                    let Source::Local(id) = worker.source else {
                        return None;
                    };
                    if session.is_some_and(|selected| selected != id) {
                        return None;
                    }
                    match worker.attention {
                        Attention::Open(offer) => Some((id, Some(offer))),
                        Attention::Clear if index < super::SESSION_LIMIT => Some((id, None)),
                        Attention::Clear | Attention::Unknown => None,
                    }
                })
                .collect(),
        ),
        Err(_) => DockReply::Error("attention unavailable".into()),
    }
}

pub(super) fn evidence(root: &Path, conv: &str) -> DockReply {
    match ConversationStore::observe_session(root, conv) {
        Ok(Some((record, ids, offer))) => DockReply::Evidence(DockEvidence {
            title: record.title,
            turns: ids
                .into_iter()
                .zip(record.turns)
                .map(|(id, turn)| DockObservedTurn {
                    id,
                    assistant: turn.assistant,
                    events: turn.events,
                })
                .collect(),
            pending: offer.map(|o| o.instance_id),
        }),
        Ok(None) => DockReply::NotFound,
        Err(_) => DockReply::Error("session evidence unavailable".into()),
    }
}

impl DockClient {
    /// Read current offer references, without obtaining responder authority.
    ///
    /// # Errors
    /// Fails on refusal, transport failure or an unsupported operation.
    pub async fn attention(&self, peer: impl Into<DockPeer>) -> Result<DockAttention, DockError> {
        match self.request(peer, &DockRequest::Attention).await? {
            DockReply::Attention(offers) => Ok(offers),
            other => Err(DockError::unexpected(other)),
        }
    }

    /// Read an identified session's evidence with citations.
    ///
    /// # Errors
    /// Fails on refusal, missing session, transport failure or an unsupported operation.
    pub async fn evidence(
        &self,
        peer: impl Into<DockPeer>,
        conv: &str,
    ) -> Result<DockEvidence, DockError> {
        match self
            .request(peer, &DockRequest::Evidence { conv: conv.into() })
            .await?
        {
            DockReply::Evidence(value) => Ok(value),
            other => Err(DockError::unexpected(other)),
        }
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 11:25 EST | Date: 2026-12-26
