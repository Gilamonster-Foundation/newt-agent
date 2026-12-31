//! Presentation-only action history for the Unix cockpit. The log owns
//! summaries in invocation order. Only the session spill archive owns
//! completed detail, and the presenter holds a snapshot for one paint.
mod call;
mod decisions;
mod landmarks;
pub(crate) use landmarks::{Submission, Voice};
mod summary;
#[cfg(test)]
mod tests;

use crate::completed_spill::CompletedSpillArchive;
use call::{Call, Stream};
use newt_core::agentic::{ActionOutcome, ContentId, LiveOutputStream, SpillCid, ToolActivity};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, MutexGuard, Weak},
    time::Duration,
};

const MAX_ACTIONS: usize = 512;

#[derive(Debug)]
pub(crate) struct History {
    archive: Weak<CompletedSpillArchive>,
    log: Mutex<Log>,
}

#[derive(Default, Debug)]
struct Log {
    next: u64,
    items: VecDeque<Entry>,
}

#[derive(Debug)]
struct Entry {
    id: String,
    summary: String,
    voice: Option<Voice>,
    command: Option<String>,
    detail: Detail,
    document: Option<Document>,
    committed: bool,
}

/// The permitted display source travels exactly once to the presenter.
/// Its lifetime there is bounded by the same reader as the rendered rows.
#[derive(Debug, Clone)]
pub(crate) struct Document {
    pub(crate) source: Arc<str>,
    pub(crate) color: bool,
    pub(crate) reply: bool,
}

impl Document {
    fn new(text: &str, color: bool, reply: bool) -> Self {
        let mut source = newt_core::redact_secrets(text);
        source.retain(|c| !c.is_control() || matches!(c, '\n' | '\t'));
        Self {
            source: source.into(),
            color,
            reply,
        }
    }
}

#[derive(Debug)]
enum Detail {
    Live(Arc<Stream>),
    Retained(SpillCid),
    Decision(SpillCid),
    Plan(SpillCid),
    Missing,
    Empty,
}

#[derive(Debug, Clone)]
pub(crate) struct Row {
    pub(crate) document: Option<Document>,
    pub(crate) id: String,
    pub(crate) summary: String,
    pub(crate) voice: Option<Voice>,
    pub(crate) active: bool,
    pub(crate) decision: bool,
    pub(crate) committed: bool,
    pub(crate) command: Option<String>,
    pub(crate) lines: Arc<[String]>,
    pub(crate) omitted: usize,
}

impl Row {
    pub(crate) fn has_detail(&self) -> bool {
        self.active || !self.lines.is_empty() || self.command.is_some()
    }
}

impl Log {
    /// Only the settled prefix can leave the viewport. In particular, a
    /// finished document cannot overtake the command that preceded it.
    fn settled_prefix(&mut self) -> impl Iterator<Item = &mut Entry> {
        self.items
            .iter_mut()
            .filter(|item| !item.committed)
            .take_while(|item| !matches!(item.detail, Detail::Live(_)))
    }

    fn insert(
        &mut self,
        invocation: Option<&ContentId>,
        summary: String,
        command: Option<String>,
        detail: Detail,
    ) -> Option<String> {
        if self.items.len() >= MAX_ACTIONS {
            // If every slot belongs to an unprinted occurrence, decline
            // ownership. The ordinary display remains a lossless fallback.
            if !self.items.front()?.committed {
                return None;
            }
            self.items.pop_front();
        }
        // Local mount positions only. A replay of the same journal fact
        // still gets its own controls. No slot is stored or sent anywhere.
        let slot = self.next;
        self.next += 1;
        let id = match invocation {
            Some(key) => format!("call-{slot}-{key}"),
            None => format!("activity-{slot}"),
        };
        self.items.push_back(Entry {
            id: id.clone(),
            summary,
            voice: None,
            command,
            detail,
            document: None,
            committed: false,
        });
        Some(id)
    }
}

impl History {
    pub(crate) fn new(archive: Weak<CompletedSpillArchive>) -> Arc<Self> {
        Arc::new(Self {
            archive,
            log: Mutex::default(),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Log> {
        self.log.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub(crate) fn begin(
        self: &Arc<Self>,
        invocation: Option<&ContentId>,
        name: &str,
        detail: &str,
    ) -> Option<Arc<dyn ToolActivity>> {
        let label = summary::Label::new(name, detail);
        let stream = Arc::new(Stream::default());
        let id = self.lock().insert(
            invocation,
            label.active(),
            label.command(),
            Detail::Live(stream.clone()),
        )?;
        Some(Arc::new(Call::new(self.clone(), id, label, stream)))
    }

    pub(crate) fn thought(&self, elapsed: Duration) -> bool {
        let seconds = elapsed.as_secs();
        let duration = if seconds == 0 {
            "<1s".into()
        } else {
            format!("{seconds}s")
        };
        self.lock()
            .insert(None, format!("Thought for {duration}"), None, Detail::Empty)
            .is_some()
    }

    /// A checklist is a read-only landmark, outside the tool spill list.
    pub(crate) fn completed_plan(&self, summary: &str, rows: &[String]) -> bool {
        self.archive
            .upgrade()
            .and_then(|a| a.retain_landmark(&rows.join("\n")))
            .and_then(|id| {
                self.lock()
                    .insert(None, summary.into(), None, Detail::Plan(id))
            })
            .is_some()
    }

    fn complete(&self, id: &str, summary: String, body: &str) {
        let detail = if body.is_empty() {
            Detail::Empty
        } else {
            self.archive
                .upgrade()
                .and_then(|a| a.retain(&newt_core::redact_secrets(body)))
                .map_or(Detail::Missing, Detail::Retained)
        };
        if let Some(item) = self.lock().items.iter_mut().find(|e| e.id == id) {
            item.summary = summary;
            item.detail = detail;
        }
    }

    pub(crate) fn entry(&self, id: &str) -> Option<Row> {
        let archive = self.archive.upgrade();
        self.lock()
            .items
            .iter()
            .find(|e| e.id == id)
            .map(|e| e.row(archive.as_deref()))
    }

    pub(crate) fn entries(&self) -> Vec<Row> {
        let archive = self.archive.upgrade();
        self.lock()
            .items
            .iter()
            .map(|e| e.row(archive.as_deref()))
            .collect()
    }

    /// Reports and finished plans have no PTY bytes of their own. Wake the
    /// writer as soon as earlier tools release their place in the timeline.
    pub(crate) fn transcript_ready(&self) -> bool {
        self.lock()
            .settled_prefix()
            .any(|item| item.document.is_some() || matches!(item.detail, Detail::Plan(_)))
    }

    /// Move a rendered source and its summary out exactly once.
    pub(crate) fn take_completed(&self) -> Vec<Row> {
        let archive = self.archive.upgrade();
        let mut rows = Vec::new();
        for item in self.lock().settled_prefix() {
            let mut row = item.row(archive.as_deref());
            row.document = item.document.take();
            rows.push(row);
            item.committed = true;
        }
        rows
    }

    #[cfg(test)]
    pub(crate) fn commit(&self) -> Vec<String> {
        self.take_completed()
            .into_iter()
            .map(|r| r.summary)
            .collect()
    }
}

impl Entry {
    fn row(&self, archive: Option<&CompletedSpillArchive>) -> Row {
        let mut row = Row {
            document: None,
            id: self.id.clone(),
            summary: self.summary.clone(),
            voice: self.voice,
            active: false,
            decision: false,
            committed: self.committed,
            command: self.command.clone(),
            lines: Arc::default(),
            omitted: 0,
        };
        match &self.detail {
            Detail::Live(stream) => {
                row.active = true;
                (row.lines, row.omitted) = stream.snapshot();
            }
            Detail::Retained(id) | Detail::Decision(id) | Detail::Plan(id) => {
                if let Some(body) = archive.and_then(|a| a.retained(id)) {
                    row.decision = matches!(self.detail, Detail::Decision(_));
                    row.lines = body.shared_lines();
                    row.omitted = body.dropped_lines();
                } else {
                    row.command = None;
                    row.summary.push_str(" [expired]");
                }
            }
            Detail::Missing => {
                row.command = None;
                row.summary.push_str(" [not retained]");
            }
            Detail::Empty => {}
        }
        if row.omitted > 0 {
            row.summary.push_str(" [truncated]");
        }
        row
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:42 EST | Date: 2026-12-26
