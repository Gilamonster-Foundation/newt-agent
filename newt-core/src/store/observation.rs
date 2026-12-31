//! Observe the existing store without allocating a writer, importing
//! records, claiming sessions or migrating schemas on a browser GET.
use super::{
    current_host_boot, now_claim_nanos, system_liveness, ConversationStore, BUSY_TIMEOUT, DB_FILE,
};
use crate::worker_roster::{Activity, Attention, Source, Worker};
use crate::{ConversationRecord, PendingOffer};
use rusqlite::{Connection, OpenFlags};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

/// Verified transcript, turn IDs in display order and any open offer.
type ObservedSession = (ConversationRecord, Vec<String>, Option<PendingOffer>);

impl ConversationStore {
    // Deliberately private. The unfenced handle may only enumerate and
    // inspect liveness. Re-scope it to the stored path before reading data.
    fn observer(root: &Path) -> anyhow::Result<Option<Self>> {
        let file = root.join(DB_FILE);
        if !file.try_exists()? {
            return Ok(None);
        }
        let conn = Connection::open_with_flags(file, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        let (host, boot_id) = current_host_boot();
        Ok(Some(Self {
            conn: Arc::new(Mutex::new(conn)),
            workspace: Default::default(),
            workspace_id: String::new(),
            workspace_branch: None,
            writer_fingerprint: String::new(),
            max_per_workspace: 0,
            wal_fallback: None,
            claim_clock: now_claim_nanos,
            host,
            boot_id,
            pid: i64::from(std::process::id()),
            liveness: system_liveness,
        }))
    }

    fn observing_workspace(&self, workspace: &str) -> anyhow::Result<Self> {
        let path = std::fs::canonicalize(workspace)?;
        let (workspace_id, workspace_branch) =
            crate::workspace_key::workspace_key_and_branch(&path)?;
        Ok(Self {
            workspace_id,
            workspace_branch,
            workspace: path,
            ..self.clone()
        })
    }

    fn observed_offer(&self, id: &str) -> anyhow::Result<Option<PendingOffer>> {
        anyhow::ensure!(self.resolve_id(id)? == id, "session unavailable");
        let Some(offer) = self.pending_interaction_offer(id)? else {
            return Ok(None);
        };
        let instance = offer
            .instance()
            .ok_or_else(|| anyhow::anyhow!("invalid offer"))?;
        anyhow::ensure!(
            instance.scope.workspace_key == self.workspace_fence()
                && instance.scope.conversation_id == id
                && instance.definition == offer.definition()?.definition_id()?,
            "offer does not match the session"
        );
        Ok(Some(offer))
    }

    /// Resolve each session's writer and earliest open offer on the same
    /// read-only connection. A missing workspace cannot hide other workers.
    ///
    /// # Errors
    /// Returns an error if the store exists but cannot be enumerated.
    pub fn observe_workers(root: &Path) -> anyhow::Result<Vec<Worker>> {
        let Some(store) = Self::observer(root)? else {
            return Ok(Vec::new());
        };
        let mut readers = HashMap::new();
        let mut workers = Vec::new();
        for (session, workspace) in store.list_all()? {
            let activity = store
                .live_owner(&session.id)
                .map_or(Activity::Unknown, |owner| {
                    Activity::local(owner.map(|o| store.is_owner_live(&o)))
                });
            let reader = readers
                .entry(workspace.clone())
                .or_insert_with(|| store.observing_workspace(&workspace).ok());
            let attention = match reader
                .as_ref()
                .and_then(|r| r.observed_offer(&session.id).ok())
            {
                Some(Some(offer)) => Attention::Open(offer.instance_id),
                Some(None) => Attention::Clear,
                None => Attention::Unknown,
            };
            workers.push(Worker {
                source: Source::Local(session.id),
                title: session.title,
                location: Path::new(&workspace)
                    .file_name()
                    .map_or_else(|| "Local".to_owned(), |s| s.to_string_lossy().into_owned()),
                activity,
                attention,
            });
        }
        Ok(workers)
    }

    /// Inspect one exact local id in its recorded workspace. A browser
    /// supplies neither a filesystem path nor a partial id. The returned
    /// ids correspond to the transcript turns in causal display order.
    ///
    /// # Errors
    /// Returns an error when the record or its offer cannot be validated.
    pub fn observe_session(root: &Path, id: &str) -> anyhow::Result<Option<ObservedSession>> {
        let Some(store) = Self::observer(root)? else {
            return Ok(None);
        };
        let Some((_, workspace)) = store.list_all()?.into_iter().find(|(s, _)| s.id == id) else {
            return Ok(None);
        };
        let reader = store.observing_workspace(&workspace)?;
        let mut turn_ids = Vec::new();
        Ok(Some((
            reader.read_verified(id, Some(&mut turn_ids))?,
            turn_ids,
            reader.observed_offer(id)?,
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #2611 I1. Visiting Lookout on a fresh installation leaves no
    /// database or identity and existing sessions remain read-only.
    #[test]
    fn reading_workers_never_creates_or_writes_the_store() {
        let root = tempfile::tempdir().unwrap();
        assert!(ConversationStore::observe_workers(root.path())
            .unwrap()
            .is_empty());
        assert_eq!(root.path().read_dir().unwrap().count(), 0);
        let writer = ConversationStore::new(root.path(), root.path(), 20).unwrap();
        let id = writer.create("observed", None).unwrap();
        let reader = ConversationStore::observer(root.path())
            .unwrap()
            .unwrap()
            .observing_workspace(root.path().to_str().unwrap())
            .unwrap();
        assert!(reader.claim(&id).is_err());
        assert!(writer.live_owner(&id).unwrap().is_none());
        assert_eq!(
            ConversationStore::observe_workers(root.path()).unwrap()[0].activity,
            Activity::NoOwner
        );
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 07:26 EST | Date: 2026-12-26
