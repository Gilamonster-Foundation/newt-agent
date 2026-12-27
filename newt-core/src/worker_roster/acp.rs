//! Reuse the event journal for ACP lifecycle observations. Never store
//! prompts, responses, filesystem paths or caller-provided request ids.
use crate::event_journal::{self, EventKind, JournalEvent, JournalLine};
use crate::SessionId;
use std::collections::HashSet;
use std::path::Path;

const VIA: &str = "acp/session";

/// What the harness observed for one ACP turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AcpTurn {
    Started,
    CancelRequested,
    StillRunning,
    Terminated,
    Completed,
    Unknown,
}

impl AcpTurn {
    fn token(self) -> &'static str {
        match self {
            Self::Started => "started",
            Self::CancelRequested => "cancel-requested",
            Self::StillRunning => "still-running",
            Self::Terminated => "terminated",
            Self::Completed => "completed",
            Self::Unknown => "unknown",
        }
    }

    fn read(value: &str) -> Self {
        [
            Self::Started,
            Self::CancelRequested,
            Self::StillRunning,
            Self::Terminated,
            Self::Completed,
        ]
        .into_iter()
        .find(|state| state.token() == value)
        .unwrap_or(Self::Unknown)
    }

    /// Record only the session and state at the existing journal path.
    ///
    /// # Errors
    /// Fails if another writer holds the lock or the journal cannot be extended.
    pub fn record(self, path: &Path, session: SessionId) -> anyhow::Result<()> {
        let event = JournalEvent::new(
            EventKind::ConversationOp,
            &session.to_string(),
            self.token(),
            VIA,
        );
        event_journal::extend(path, [event])
    }

    /// Latest observation for each session in reverse chain order. Refuse
    /// an incomplete or inconsistent snapshot, including a concurrent append.
    ///
    /// # Errors
    /// Fails if the journal or its head cannot be read and verified.
    pub fn latest(path: &Path, limit: usize) -> anyhow::Result<Vec<(SessionId, Self, String)>> {
        if !path.try_exists()? {
            return Ok(Vec::new());
        }
        let head = event_journal::read_head(path)
            .ok_or_else(|| anyhow::anyhow!("journal head unavailable"))?;
        let body = std::fs::read_to_string(path)?;
        let records: Vec<JournalLine> = body
            .lines()
            .map(serde_json::from_str)
            .collect::<Result<_, _>>()?;
        anyhow::ensure!(
            event_journal::verify_chain(&records, Some(&head)).is_empty(),
            "journal could not be verified"
        );
        let mut seen = HashSet::new();
        Ok(records
            .into_iter()
            .rev()
            .filter_map(|line| {
                let event = line.node.payload;
                if event.schema != event_journal::JOURNAL_EVENT_SCHEMA_V1
                    || event.kind != EventKind::ConversationOp
                    || event.via != VIA
                {
                    return None;
                }
                let session = event.subject.parse::<SessionId>().ok()?;
                seen.insert(session)
                    .then(|| (session, Self::read(&event.detail), line.id))
            })
            .take(limit)
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #2611. Use the chain, never wall-clock order, and never show a
    /// stale terminal result when the current turn is awaiting cancellation.
    #[test]
    fn acp_observations_require_an_intact_chain_and_its_head() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("events.jsonl");
        let one = SessionId::new();
        let two = SessionId::new();
        assert!(AcpTurn::latest(&path, 10).unwrap().is_empty());
        AcpTurn::Terminated.record(&path, one).unwrap();
        AcpTurn::Started.record(&path, two).unwrap();
        AcpTurn::CancelRequested.record(&path, one).unwrap();
        let rows = AcpTurn::latest(&path, 10).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!((rows[0].0, rows[0].1), (one, AcpTurn::CancelRequested));
        assert_eq!(rows[0].2, event_journal::read_head(&path).unwrap());
        assert_eq!((rows[1].0, rows[1].1), (two, AcpTurn::Started));
        let before = std::fs::read_to_string(&path).unwrap();
        AcpTurn::StillRunning.record(&path, one).unwrap();
        std::fs::write(&path, &before).unwrap();
        assert!(AcpTurn::latest(&path, 1).is_err());
        std::fs::write(&path, before.replace("cancel-requested", "terminated")).unwrap();
        assert!(AcpTurn::latest(&path, 1).is_err());
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 18:18 EST | Date: 2026-12-26
