//! Read-only projection of existing worker observations (#2611).
//! No store, network access, action handles or new worker identifiers.

mod acp;
mod provenance;
pub use acp::AcpTurn;
pub use agent_harness::EventOrigin;
pub use provenance::Provenance;

impl From<EventOrigin> for Provenance {
    fn from(origin: EventOrigin) -> Self {
        match origin {
            EventOrigin::Model => Self::WorkerReport,
            EventOrigin::Harness
            | EventOrigin::Tool
            | EventOrigin::Operator
            | EventOrigin::Historical => Self::HarnessRecord,
        }
    }
}

impl From<&crate::roadmap_eval::NodeVerdict> for Provenance {
    fn from(check: &crate::roadmap_eval::NodeVerdict) -> Self {
        use crate::roadmap_eval::NodeVerdict;
        match check {
            NodeVerdict::Done => Self::ObjectiveCheck,
            NodeVerdict::NotYet(_) | NodeVerdict::Unsupported(_) => Self::HarnessRecord,
        }
    }
}

/// A direct route to an existing session. Dock ids are local to a peer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Source {
    Local(String),
    Scratch(u64),
    Docked { route: String, id: String },
}

/// What an observer can say about the worker right now.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Activity {
    Live,
    NoOwner,
    Unknown,
    Ready,
    Working,
    Closed,
}

impl Activity {
    /// Pass the store's liveness judgment for a present owner.
    #[must_use]
    pub fn local(owner: Option<bool>) -> Self {
        match owner {
            Some(true) => Self::Live,
            Some(false) => Self::Unknown,
            None => Self::NoOwner,
        }
    }

    /// A peer reports only the positive live bit. A false bit can mean
    /// an old heartbeat, a missing claim or an older protocol.
    #[must_use]
    pub fn docked(live: bool) -> Self {
        Self::local(Some(live))
    }

    /// A scratch pump's final snapshot takes priority over its busy flag.
    #[must_use]
    pub fn scratch(closed: bool, busy: bool) -> Self {
        match (closed, busy) {
            (true, _) => Self::Closed,
            (false, true) => Self::Working,
            (false, false) => Self::Ready,
        }
    }
}

/// Keep the published instance id, so a reader can identify the offer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Attention {
    Open(String),
    Clear,
    Unknown,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Worker {
    pub source: Source,
    pub title: String,
    pub location: String,
    pub activity: Activity,
    pub attention: Attention,
}

#[derive(Default)]
pub struct WorkerRoster(Vec<Worker>);

impl WorkerRoster {
    pub fn push(&mut self, worker: Worker) {
        self.0.push(worker);
    }

    #[must_use]
    pub fn needing_attention(&self) -> usize {
        self.0
            .iter()
            .filter(|row| matches!(row.attention, Attention::Open(_)))
            .count()
    }

    /// Surface every open decision ahead of history, keeping the source
    /// ordering (including most recently active local sessions) otherwise.
    #[must_use]
    pub fn into_rows(mut self) -> Vec<Worker> {
        self.0
            .sort_by_key(|row| !matches!(row.attention, Attention::Open(_)));
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #2611 I2. Tool success, a model answer or a stored message
    /// cannot establish a roadmap objective.
    #[test]
    fn only_an_observed_objective_can_yield_the_verified_badge() {
        use crate::roadmap_eval::NodeVerdict;
        assert_eq!(
            Provenance::from(EventOrigin::Model),
            Provenance::WorkerReport
        );
        for origin in [
            EventOrigin::Operator,
            EventOrigin::Tool,
            EventOrigin::Harness,
            EventOrigin::Historical,
        ] {
            assert_eq!(Provenance::from(origin), Provenance::HarnessRecord);
        }
        for check in [
            NodeVerdict::Unsupported("not measured".into()),
            NodeVerdict::NotYet("pending".into()),
        ] {
            assert_ne!(Provenance::from(&check), Provenance::ObjectiveCheck);
        }
        assert_eq!(
            Provenance::from(&NodeVerdict::Done),
            Provenance::ObjectiveCheck
        );
    }

    /// #2611 I4. A stale heartbeat is insufficient evidence of a failed worker.
    #[test]
    fn stale_ownership_is_unknown() {
        assert_eq!(Activity::local(Some(false)), Activity::Unknown);
        assert_eq!(Activity::local(None), Activity::NoOwner);
        assert_eq!(Activity::local(Some(true)), Activity::Live);
        assert_eq!(Activity::docked(false), Activity::Unknown);
        assert_eq!(Activity::docked(true), Activity::Live);
        assert_eq!(Activity::scratch(true, true), Activity::Closed);
        assert_eq!(Activity::scratch(false, true), Activity::Working);
        assert_eq!(Activity::scratch(false, false), Activity::Ready);
    }

    /// #2611. An open offer requires attention even if its owner went quiet.
    #[test]
    fn open_offers_come_first_across_sources_and_keep_their_ids() {
        let mut roster = WorkerRoster::default();
        roster.push(Worker {
            source: Source::Scratch(1),
            title: "scratch".into(),
            location: "web".into(),
            activity: Activity::Ready,
            attention: Attention::Clear,
        });
        roster.push(Worker {
            source: Source::Docked {
                route: "peer".into(),
                id: "same".into(),
            },
            title: "mirror".into(),
            location: "peer".into(),
            activity: Activity::Live,
            attention: Attention::Unknown,
        });
        roster.push(Worker {
            source: Source::Local("same".into()),
            title: "local".into(),
            location: "workspace".into(),
            activity: Activity::Unknown,
            attention: Attention::Open("offer-id".into()),
        });
        assert_eq!(roster.needing_attention(), 1);
        let rows = roster.into_rows();
        assert_eq!(rows[0].attention, Attention::Open("offer-id".into()));
        assert_eq!(rows[0].source, Source::Local("same".into()));
        assert_eq!(rows[1].source, Source::Scratch(1));
        assert_eq!(rows[2].title, "mirror");
        assert_eq!(rows[2].attention, Attention::Unknown);
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 18:18 EST | Date: 2026-12-26
