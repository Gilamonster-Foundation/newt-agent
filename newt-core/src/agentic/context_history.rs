//! Read-only, opt-in history of final model inputs (#2939).
//!
//! A ledger sees the bytes after all provider transformations, including a
//! smart-harness projection. Previews and unsent candidates never get here.
//! Keep only redacted inputs in memory. The original request has an existing
//! raw CID in the attempt ledger. The display projection has its *own* CID.
//! Repeated messages share one entry across turns and across retries.
use super::responses_wire_validation::{extract_markers, MarkerKind};
use super::{MemAddr, SpillCid, SUMMARY_PREFIX};
use crate::{
    attempts::{AttemptKey, AttemptRecord, AttemptState},
    redact::redact_secrets,
};
use content_addressable::{ContentAddressable, ContentId, MemoryStore, MerkleNode, NodeStoreExt};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;
use std::sync::{Arc, Mutex};

/// Limit unique encoded content per opt-in interval. Preserve the chain
/// intact when full and say which requests could not be recorded.
const MAX_BYTES: usize = 64 * 1024 * 1024;

mod members;
pub use members::{MemberInput, MemberResult, MAX_MEMBER_PACKET};

/// No global recorder, disk copy or access via the model's memory tools.
#[derive(Default, Clone)]
pub struct ContextHistory {
    archive: Arc<Mutex<Archive>>,
}

#[derive(Default)]
struct Archive {
    store: MemoryStore,
    index: Vec<Position>,
    bytes: usize,
    missed: usize,
    members: members::Results,
}

struct Position {
    turn: usize,
    id: ContentId,
    attempt: ContentId,
    state: Option<AttemptState>,
}

/// A ledger owns exactly one turn. It does not reserve a turn number
/// until a request actually leaves the harness.
pub(crate) struct Capture {
    archive: Arc<Mutex<Archive>>,
    turn: Option<usize>,
}

// The ledger is Debug, but the private archive must not enter diagnostics.
impl std::fmt::Debug for Capture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Capture")
            .field("turn", &self.turn)
            .finish_non_exhaustive()
    }
}

#[derive(Serialize, Deserialize)]
struct Dispatch {
    turn: usize,
    attempt: AttemptKey,
    entries: Vec<ContentId>,
}

/// One verified projection in dispatch order.
#[derive(Serialize, Deserialize)]
pub struct Request {
    pub id: ContentId,
    pub previous: Option<ContentId>,
    pub attempt: AttemptKey,
    pub state: Option<AttemptState>,
    pub entry_ids: Vec<ContentId>,
    pub entries: Vec<Entry>,
}

/// Provider fields remain in their original order. Block content, tool
/// calls and tool results retain their structured values.
#[derive(Serialize, Deserialize)]
pub struct Entry {
    pub label: String,
    pub text: String,
    pub redacted: bool,
}

impl ContextHistory {
    pub(crate) fn capture(&self) -> Capture {
        Capture {
            archive: Arc::clone(&self.archive),
            turn: None,
        }
    }

    /// The one-based local turn for each send, including retries.
    #[must_use]
    pub fn turns(&self) -> Vec<usize> {
        self.archive
            .lock()
            .map(|archive| archive.index.iter().map(|p| p.turn).collect())
            .unwrap_or_default()
    }

    /// Unrecordable sends, including requests beyond the memory budget.
    #[must_use]
    pub fn missed(&self) -> usize {
        self.archive.lock().map_or(1, |archive| archive.missed)
    }

    /// Validate the request link and re-derive each entry's address on read.
    /// A missing or inconsistent record must never look like actual input.
    pub fn read(&self, index: usize) -> anyhow::Result<Request> {
        let archive = self
            .archive
            .lock()
            .map_err(|_| anyhow::anyhow!("context unavailable"))?;
        let position = archive
            .index
            .get(index)
            .ok_or_else(|| anyhow::anyhow!("no such request"))?;
        let node: MerkleNode<Dispatch> = archive.store.get_node(&position.id)?;
        let previous = index.checked_sub(1).map(|i| archive.index[i].id);
        anyhow::ensure!(
            node.payload.turn == position.turn
                && node.parents.iter().copied().eq(previous)
                && node.payload.attempt.content_id()? == position.attempt,
            "context chain mismatch"
        );
        let entries = node
            .payload
            .entries
            .iter()
            .map(|id| {
                let entry: MerkleNode<Entry> = archive.store.get_node(id)?;
                Ok(entry.payload)
            })
            .collect::<anyhow::Result<Vec<_>>>()?;
        Ok(Request {
            id: position.id,
            previous,
            attempt: node.payload.attempt,
            state: position.state,
            entry_ids: node.payload.entries,
            entries,
        })
    }
}

impl Capture {
    pub(crate) fn record(&mut self, attempt: &AttemptKey, bytes: &[u8]) {
        let Ok(mut archive) = self.archive.lock() else {
            return;
        };
        let turn = *self
            .turn
            .get_or_insert_with(|| archive.index.last().map_or(1, |p| p.turn + 1));
        // Recording is optional and can never change the inference result.
        if archive.append(turn, attempt, bytes).is_err() {
            archive.missed += 1;
        }
    }

    /// A retry is a different dispatch. Re-observing one request only
    /// updates its outcome, leaving its original context ID unchanged.
    pub(crate) fn observe(&self, record: &AttemptRecord) {
        let (Ok(mut archive), Some(turn)) = (self.archive.lock(), self.turn) else {
            return;
        };
        if let Some(position) = archive
            .index
            .iter_mut()
            .rev()
            .find(|p| p.turn == turn && p.attempt == record.id)
        {
            position.state = Some(record.state);
        }
    }
}

impl Archive {
    fn save(&mut self, node: &impl ContentAddressable) -> anyhow::Result<ContentId> {
        let bytes = node.canonical_form()?;
        anyhow::ensure!(
            bytes.len() <= MAX_BYTES.saturating_sub(self.bytes),
            "context archive full"
        );
        let before = self.store.len();
        let id = self.store.put_checked(&bytes)?;
        if self.store.len() > before {
            self.bytes += bytes.len();
        }
        Ok(id)
    }

    fn append(&mut self, turn: usize, attempt: &AttemptKey, bytes: &[u8]) -> anyhow::Result<()> {
        anyhow::ensure!(bytes.len() <= MAX_BYTES, "oversized context");
        let body: Value = serde_json::from_slice(bytes)?;
        let mut entries = Vec::new();
        // Anthropic and Responses split out the leading system text.
        // Chat Completions and Ollama leave it in the messages array.
        for field in ["system", "instructions", "messages", "input"] {
            let Some(value) = body.get(field) else {
                continue;
            };
            let values = value
                .as_array()
                .map_or(std::slice::from_ref(value), Vec::as_slice);
            for message in values {
                let entry = Entry::project(field, message)?;
                entries.push(self.save(&MerkleNode::genesis(entry))?);
            }
        }
        anyhow::ensure!(!entries.is_empty(), "no recognized model input");
        // Show the actual provider schemas. Reconstructing a tool catalog
        // here could show a different set after exposure and budget changes.
        if let Some(tools) = body["tools"].as_array() {
            for tool in tools {
                let entry = Entry::project("tools", tool)?;
                entries.push(self.save(&MerkleNode::genesis(entry))?);
            }
        }
        self.link(turn, attempt, entries, None)
    }

    fn link(
        &mut self,
        turn: usize,
        attempt: &AttemptKey,
        entries: Vec<ContentId>,
        state: Option<AttemptState>,
    ) -> anyhow::Result<()> {
        let previous = self.index.last().map(|p| p.id);
        let dispatch = Dispatch {
            turn,
            attempt: attempt.clone(),
            entries,
        };
        let id = self.save(&MerkleNode::new(dispatch, previous))?;
        self.index.push(Position {
            turn,
            id,
            attempt: attempt.content_id()?,
            state,
        });
        Ok(())
    }
}

impl Entry {
    fn project(field: &str, message: &Value) -> anyhow::Result<Self> {
        let content = message["content"]
            .as_str()
            .or_else(|| message["content"][0]["text"].as_str())
            .or_else(|| message["text"].as_str())
            .unwrap_or_default();
        let tool_label;
        let label = if field == "tools" {
            let tool = message["function"]["name"]
                .as_str()
                .or_else(|| message["name"].as_str())
                .unwrap_or("unnamed");
            tool_label = format!("tool schema · {tool}");
            tool_label.as_str()
        } else if content.starts_with(SUMMARY_PREFIX) {
            "compaction summary"
        } else if content.starts_with("[NEWT FOLDED TOOL ROUNDS]") {
            "folded tool rounds"
        } else {
            message["role"]
                .as_str()
                .or_else(|| message["type"].as_str())
                .unwrap_or(field)
        };
        let plain = message.as_object().is_some_and(|map| {
            map.len() == 2 && map.contains_key("role") && message["content"].is_string()
        });
        let original = if plain {
            message["content"].as_str().unwrap_or_default().to_owned()
        } else if let Some(s) = message.as_str() {
            s.to_owned()
        } else {
            serde_json::to_string_pretty(message)?
        };
        let text = redact_secrets(&original);
        let masked_label = redact_secrets(label);
        Ok(Self {
            redacted: text != original || masked_label != label,
            label: masked_label,
            text,
        })
    }
}

/// Recognize only canonical store references. A reference is a navigation
/// hint. StoreMemorySource still checks membership, provenance and bytes.
#[must_use]
pub fn references(text: &str) -> Vec<MemAddr> {
    let mut markers = Vec::new();
    extract_markers(text, &mut markers);
    let mut seen = HashSet::new();
    markers
        .into_iter()
        .filter_map(|(kind, id)| {
            let cid = SpillCid::parse(&id).ok()?;
            if !seen.insert((matches!(kind, MarkerKind::Spill), cid)) {
                return None;
            }
            Some(match kind {
                MarkerKind::Spill => MemAddr::Spill { id },
                MarkerKind::Compaction => MemAddr::Compaction { id },
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::attempts::AttemptLedger;

    /// #2939. Failed capture and a broken link must never silently change
    /// what an operator reads or make the ledger refuse a dispatch.
    #[test]
    fn context_history_rejects_broken_links_and_respects_the_memory_budget() {
        let history = ContextHistory::default();
        let mut ledger = AttemptLedger::recording(&history);
        for _ in 0..2 {
            ledger.dispatch("turn", "primary", br#"{"input":"Hello"}"#);
        }
        assert!(history.read(1).is_ok());
        {
            let mut archive = history.archive.lock().unwrap();
            archive.index[0].id = archive.index[1].id;
            archive.bytes = MAX_BYTES;
        }
        assert!(history.read(1).is_err());
        let key = ledger.dispatch("turn", "primary", br#"{"input":"Hello"}"#);
        assert_eq!(key.ordinal, 2);
        assert_eq!(history.missed(), 1);
        assert_eq!(history.turns(), [1, 1]);
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 16:16 EST | Date: 2026-12-25
