//! #3746. Only the interactive lead has a controller. A named dispatch
//! reserves the worker *before* asking, releases every lock during review
//! and rechecks the same seat before sending. Replays read the original
//! receipt, including while a decision is pending.
use super::{Flock, Seat};
use crate::agentic::{roster::MemberState, shepherd::MemberEnd, untrusted::wrap_untrusted};
use crate::PromptId;
use content_addressable::{ContentAddressable, ContentId, MerkleNode};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::{Arc, Mutex, PoisonError};

/// Cap retained answers. Evicting a receipt would permit a duplicate send.
const MAX_RECEIPTS: usize = 512;
const MAX_BRIEF_BYTES: usize = 4096;
const ANSWER_CHARS: usize = 4096;

/// The membership boundary is fixed by the host, never by tool arguments.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct Owner(ContentId);

impl Owner {
    pub fn new(workspace: &str, conversation: &str) -> anyhow::Result<Self> {
        anyhow::ensure!(
            !workspace.is_empty() && !conversation.is_empty(),
            "missing worker context"
        );
        Ok(Self(
            MerkleNode::genesis(("herding-owner", workspace, conversation)).content_id()?,
        ))
    }
}

/// What a human reviews for one send. Access and route are for the
/// operator and never enter the worker's prompt.
pub struct Review<'a> {
    pub name: &'a str,
    pub route: &'a str,
    pub access: &'a str,
    pub brief: &'a str,
    pub profile: Option<super::triage::Profile>,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    List,
    Status { worker: String },
    Dispatch { worker: String, brief: String },
}

pub(super) struct Record {
    id: ContentId,
    worker: u64,
    reply: Arc<Mutex<State>>,
    // Park only a dismissed review. The active reviewer owns it in flight.
    parked: Option<String>,
}

enum State {
    Pending,
    Queued,
    Working,
    Denied,
    Unavailable,
    Answered { failed: bool, text: String },
}

impl State {
    fn phase(&self) -> &'static str {
        match self {
            Self::Pending => "approval pending",
            Self::Queued => "queued",
            Self::Working => "working",
            Self::Denied => "denied",
            Self::Unavailable => "unavailable",
            Self::Answered { failed: true, .. } => "failed",
            Self::Answered { .. } => "answered",
        }
    }
}

impl Record {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.reply.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn result(&self, worker: &str) -> Result<String, String> {
        let state = self.state();
        let mut result = format!("{worker} · {} · {}", state.phase(), self.id);
        match &*state {
            State::Answered { text, .. } => {
                result.push('\n');
                result.push_str(&wrap_untrusted("worker reply", text));
            }
            State::Denied | State::Unavailable => return Err(result),
            _ => {}
        }
        Ok(result)
    }
}

/// One delivery, held by the host until the worker answers. This
/// keeps ordinary operator messages in the same busy count without ever
/// exposing those messages or their replies to a lead model.
pub struct Delivery {
    text: String,
    _queued: Arc<()>,
    reply: Option<Arc<Mutex<State>>>,
}

impl Delivery {
    pub(super) fn operator(seat: &Seat, text: &str) -> Self {
        Self {
            text: text.to_owned(),
            _queued: Arc::clone(&seat.pending),
            reply: None,
        }
    }

    #[cfg(feature = "test-util")]
    pub fn test_message(text: &str) -> Self {
        Self {
            text: text.into(),
            _queued: Arc::new(()),
            reply: None,
        }
    }

    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn started(&self) {
        if let Some(reply) = &self.reply {
            *reply.lock().unwrap_or_else(PoisonError::into_inner) = State::Working;
        }
    }

    pub fn answer(mut self, end: &MemberEnd) {
        if let Some(reply) = self.reply.take() {
            let clean = crate::redact::redact_secrets(&end.reply);
            let mut text: String = clean.chars().take(ANSWER_CHARS).collect();
            if text.len() < clean.len() {
                text.push_str("\n… reply clipped");
            }
            *reply.lock().unwrap_or_else(PoisonError::into_inner) = State::Answered {
                failed: end.error.is_some(),
                text,
            };
        }
    }
}

impl Drop for Delivery {
    fn drop(&mut self) {
        // A closed inbox, interrupted write or lost answer is not success.
        if let Some(reply) = &self.reply {
            *reply.lock().unwrap_or_else(PoisonError::into_inner) = State::Unavailable;
        }
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum WorkerStatus {
    Ready,
    Busy,
    Waiting,
    Pending,
    Unavailable,
}

impl std::fmt::Display for WorkerStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Ready => "ready",
            Self::Busy => "busy",
            Self::Waiting => "waiting for operator",
            Self::Pending => "approval pending",
            Self::Unavailable => "unavailable",
        })
    }
}

impl Flock {
    /// Bind once, when the operator starts a worker. Existing or foreign
    /// workers cannot be silently adopted by another conversation.
    pub fn bind_worker(&self, id: u64, owner: Owner, access: &str) {
        if let Some(seat) = self
            .seats()
            .iter_mut()
            .find(|s| s.id == id && s.owner.is_none())
        {
            seat.owner = Some(owner);
            seat.access = access.into();
        }
    }

    #[must_use]
    pub fn herd(&self, owner: Owner, prompt: PromptId) -> Herd<'_> {
        Herd {
            flock: self,
            owner,
            prompt,
        }
    }

    fn records(&self) -> std::sync::MutexGuard<'_, Vec<Record>> {
        self.dispatches
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn state(&self, seat: &Seat, records: &[Record]) -> WorkerStatus {
        if seat.inbox.is_closed() {
            return WorkerStatus::Unavailable;
        }
        match self.roster.available_state(seat.id) {
            Some(MemberState::Waiting) => WorkerStatus::Waiting,
            Some(MemberState::Running) => {
                if records
                    .iter()
                    .rev()
                    .find(|r| r.worker == seat.id)
                    .is_some_and(|r| matches!(*r.state(), State::Pending))
                {
                    WorkerStatus::Pending
                } else if Arc::strong_count(&seat.pending) > 1 {
                    WorkerStatus::Busy
                } else {
                    WorkerStatus::Ready
                }
            }
            _ => WorkerStatus::Unavailable,
        }
    }

    #[must_use]
    pub fn worker_status(&self, id: u64) -> WorkerStatus {
        self.seats()
            .iter()
            .find(|s| s.id == id)
            .map_or(WorkerStatus::Unavailable, |seat| {
                self.state(seat, &self.records())
            })
    }
}

struct ReviewData {
    worker: u64,
    name: String,
    route: String,
    access: String,
    brief: String,
    profile: Option<super::triage::Profile>,
}

impl ReviewData {
    fn new(seat: &Seat, brief: String) -> Self {
        Self {
            worker: seat.id,
            name: seat.name.clone(),
            route: seat.route.clone(),
            access: seat.access.clone(),
            profile: seat.profile,
            brief,
        }
    }
}

pub struct Herd<'a> {
    flock: &'a Flock,
    owner: Owner,
    prompt: PromptId,
}

impl Herd<'_> {
    fn resolve<'a>(&self, name: &str, seats: &'a [Seat]) -> Result<&'a Seat, String> {
        let mut matches = seats.iter().filter(|s| {
            s.owner == Some(self.owner)
                && s.name.eq_ignore_ascii_case(name)
                && self.flock.roster.available_state(s.id).is_some()
                && !s.inbox.is_closed()
        });
        let found = matches.next();
        if matches.next().is_some() {
            return Err("ambiguous worker name".into());
        }
        found
            .filter(|s| s.name == name)
            .ok_or_else(|| "worker unavailable".into())
    }

    pub fn call(
        &self,
        args: &Value,
        approve: impl FnOnce(Review<'_>) -> Option<bool>,
    ) -> Result<String, String> {
        let action = serde_json::from_value(args.clone())
            .map_err(|_| "Use list, status with worker, or dispatch with worker and brief")?;
        match action {
            Action::List => {
                let seats = self.flock.seats();
                let records = self.flock.records();
                let mut rows = Vec::new();
                for seat in seats.iter().filter(|s| s.owner == Some(self.owner)) {
                    if self.flock.roster.available_state(seat.id).is_some() {
                        rows.push(format!(
                            "{} · {}",
                            seat.name,
                            self.flock.state(seat, &records)
                        ));
                    }
                }
                Ok(if rows.is_empty() {
                    "No workers available. The operator can start a named worker with /flock new."
                        .to_owned()
                } else {
                    rows.join("\n")
                })
            }
            Action::Status { worker } => {
                let seats = self.flock.seats();
                let seat = self.resolve(&worker, &seats)?;
                let records = self.flock.records();
                let summary = format!("{worker} · {}", self.flock.state(seat, &records));
                match records.iter().rev().find(|r| r.worker == seat.id) {
                    Some(record) => Ok(format!(
                        "{summary}\nLast brief · {}",
                        record.result(&worker).unwrap_or_else(|s| s)
                    )),
                    None => Ok(summary),
                }
            }
            Action::Dispatch { worker, brief } => self.dispatch(&worker, &brief, approve),
        }
    }

    fn dispatch(
        &self,
        name: &str,
        brief: &str,
        approve: impl FnOnce(Review<'_>) -> Option<bool>,
    ) -> Result<String, String> {
        if !super::valid(name)
            || brief.trim().is_empty()
            || brief.len() > MAX_BRIEF_BYTES
            || brief.chars().any(|c| c.is_control() && c != '\n')
        {
            return Err(format!(
                "A named worker and a brief of 1 to {MAX_BRIEF_BYTES} bytes are required"
            ));
        }
        let id = MerkleNode::genesis(("herding-brief", self.owner, self.prompt, name, brief))
            .content_id()
            .map_err(|_| "cannot identify brief")?;
        let (review, index) = {
            let seats = self.flock.seats();
            let mut records = self.flock.records();
            if let Some(record) = records.iter().find(|r| r.id == id) {
                return record.result(name);
            }
            let seat = self.resolve(name, &seats)?;
            let phase = self.flock.state(seat, &records);
            if phase != WorkerStatus::Ready {
                return Err(format!("{name} busy · {phase}"));
            }
            if records.len() >= MAX_RECEIPTS {
                return Err("dispatch history full for this session".into());
            }
            let index = records.len();
            records.push(Record {
                id,
                worker: seat.id,
                reply: Arc::new(Mutex::new(State::Pending)),
                parked: None,
            });
            (ReviewData::new(seat, brief.to_owned()), index)
        };
        self.decide(review, index, approve)
    }

    /// Reopened only by the operator's slash command. A tool call can
    /// observe the pending review, but cannot answer or reopen it.
    pub fn review(
        &self,
        name: &str,
        approve: impl FnOnce(Review<'_>) -> Option<bool>,
    ) -> Result<String, String> {
        let (review, index) = {
            let seats = self.flock.seats();
            let seat = self.resolve(name, &seats)?;
            let mut records = self.flock.records();
            let (index, record) = records
                .iter_mut()
                .enumerate()
                .rev()
                .find(|(_, r)| r.worker == seat.id)
                .ok_or("No pending brief")?;
            let brief = record.parked.take().ok_or("No pending brief")?;
            (ReviewData::new(seat, brief), index)
        };
        self.decide(review, index, approve)
    }

    fn decide(
        &self,
        review: ReviewData,
        index: usize,
        approve: impl FnOnce(Review<'_>) -> Option<bool>,
    ) -> Result<String, String> {
        let ReviewData {
            worker,
            name,
            route,
            access,
            brief,
            profile,
        } = review;
        let name = name.as_str();
        let allowed = approve(Review {
            name,
            route: &route,
            access: &access,
            brief: &brief,
            profile,
        });
        let seats = self.flock.seats();
        let mut records = self.flock.records();
        let record = &mut records[index];
        let Some(allowed) = allowed else {
            record.parked = Some(brief);
            return record.result(name);
        };
        if !allowed {
            *record.state() = State::Denied;
            return record.result(name);
        }
        let Ok(seat) = self.resolve(name, &seats) else {
            *record.state() = State::Unavailable;
            return record.result(name);
        };
        if seat.id != worker
            || self.flock.roster.available_state(worker) != Some(MemberState::Running)
            || Arc::strong_count(&seat.pending) > 1
        {
            *record.state() = State::Unavailable;
            return record.result(name);
        }
        *record.state() = State::Queued;
        let delivery = Delivery {
            text: format!("[Shepherd · model-authored brief]\n{brief}"),
            _queued: Arc::clone(&seat.pending),
            reply: Some(Arc::clone(&record.reply)),
        };
        if seat.inbox.send(delivery).is_ok() {
            self.flock
                .roster
                .record(worker, &format!("shepherd: {brief}"));
        }
        record.result(name)
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 14:38 EST | Date: 2026-12-25
