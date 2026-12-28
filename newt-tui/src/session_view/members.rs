//! Only the operator actions already offered by the member list cross
//! the surface boundary. Launch, model selection, routing and the lease
//! for a durable member stay with the session.

use newt_core::agentic::roster::{MemberRow, Roster};
use std::sync::Arc;
use std::time::Duration;

/// The existing member id fixes the destination even if a name is reused.
#[cfg(feature = "rich-tui")]
pub(crate) struct MemberLine<'a> {
    pub(crate) member: u64,
    pub(crate) text: &'a str,
}

#[cfg(feature = "rich-tui")]
pub(crate) trait MemberInbox: std::fmt::Debug + Send + Sync {
    fn deliver(&self, line: MemberLine<'_>) -> bool;
}

#[cfg(feature = "rich-tui")]
impl MemberInbox for newt_core::agentic::flock::Flock {
    fn deliver(&self, line: MemberLine<'_>) -> bool {
        self.send(line.member, line.text).is_ok()
    }
}

/// Read and stop the current members. A view cannot register a member,
/// append to anyone's log, drain another subscriber's events or reset a run.
#[derive(Clone, Debug)]
pub(crate) struct SessionMembers(Arc<Roster>);

impl SessionMembers {
    pub(crate) fn new(roster: Arc<Roster>) -> Self {
        Self(roster)
    }

    pub(crate) fn row(&self, id: u64) -> Option<MemberRow> {
        self.0.rows().into_iter().find(|r| r.id == id)
    }

    pub(crate) fn now(&self) -> Duration {
        self.0.now()
    }

    pub(crate) fn log(&self, id: u64) -> Vec<String> {
        self.0.log(id)
    }

    pub(crate) fn crawl(&self, id: u64) -> Option<(String, Vec<String>)> {
        self.0.crawl(id)
    }
}

#[cfg(feature = "rich-tui")]
impl SessionMembers {
    pub(crate) fn active(&self) -> crate::agent_list::AgentList {
        crate::agent_list::AgentList {
            members: self
                .0
                .rows()
                .into_iter()
                .filter(|row| row.state.is_live())
                .collect(),
            now: self.now(),
            headline: self.0.headline(),
        }
    }

    pub(crate) fn log_since(&self, id: u64, seen: u64) -> (Vec<String>, u64) {
        self.0.log_since(id, seen)
    }

    pub(crate) fn stop(&self, id: u64) {
        self.0.stop(id);
    }

    pub(crate) fn stop_all(&self) -> usize {
        self.0.stop_all()
    }

    pub(crate) fn ask_if_live(&self) {
        if self.0.rows().iter().any(|row| row.state.is_live()) {
            self.0.ask();
        }
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 11:26 EST | Date: 2026-12-25
