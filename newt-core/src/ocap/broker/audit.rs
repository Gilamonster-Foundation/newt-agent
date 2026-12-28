//! One host-owned journal. Only content identities and outcomes leave memory.
//! The existing event journal supplies the Merkle links and durable append.

use super::{refuse, ApprovedGet, FailClosed};
use crate::atomic_fs::{acquire_lock, create_private_dir_all, stable_lock_path_for};
use crate::event_journal::{append_to, head_path, read_head, read_jsonl, verify_chain, Journal};
use content_addressable::{ContentId, RawContentId};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Outcome {
    Denied,
    Intent,
    Failed { intent: ContentId },
    Served { intent: ContentId },
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Decision {
    approval: ContentId,
    fence: ContentId,
    request: RawContentId,
    pub(super) outcome: Outcome,
}

pub(super) struct Audit {
    path: PathBuf,
    approval: ContentId,
    fence: ContentId,
    request: RawContentId,
}

impl Audit {
    pub(super) fn new(
        approved: &ApprovedGet<'_>,
        fence: ContentId,
        request: RawContentId,
    ) -> Result<Self, FailClosed> {
        Ok(Self {
            path: approved.audit_dir.join("broker.jsonl"),
            approval: approved.id()?,
            fence,
            request,
        })
    }

    pub(super) fn record(&self, outcome: Outcome) -> Result<ContentId, FailClosed> {
        let event = Decision {
            approval: self.approval,
            fence: self.fence,
            request: self.request,
            outcome,
        };
        append_checked(&self.path, event)
            .map_err(|_| refuse("broker audit unavailable or inconsistent"))
    }
}

fn append_checked(path: &Path, event: Decision) -> anyhow::Result<ContentId> {
    if let Some(dir) = path.parent() {
        create_private_dir_all(dir)?;
    }
    let _lock = acquire_lock(&stable_lock_path_for(path)?)?;
    let mut journal = if path.try_exists()? || head_path(path).try_exists()? {
        let body = std::fs::read_to_string(path)?;
        let head = read_head(path).ok_or_else(|| anyhow::anyhow!("missing journal head"))?;
        let lines = read_jsonl::<Decision>(&body);
        // read_jsonl tolerates partial or invalid lines for diagnostic callers.
        // Authorization must instead establish an intact, appendable history.
        anyhow::ensure!(
            body.ends_with('\n')
                && lines.len() == body.lines().count()
                && verify_chain(&lines, Some(&head)).is_empty(),
            "invalid journal"
        );
        Journal::resuming_from(head.parse()?)
    } else {
        Journal::new()
    };
    Ok(append_to(&mut journal, path, event)?.id.parse()?)
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 19:08 EST | Date: 2026-12-25
