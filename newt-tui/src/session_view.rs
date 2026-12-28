//! Session data at the prompt boundary. The session resolves the backend,
//! samples the context budget and reads the title before publishing the turn.
//! The renderer receives that one projection, without a client or a store.

/// #3809. A model switch, budget update and rename belong to the same turn.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct SessionView {
    pub(crate) model: String,
    pub(crate) endpoint: String,
    pub(crate) gauge: Option<(u32, Option<u32>)>,
    pub(crate) session: String,
}

impl SessionView {
    pub(crate) fn new(
        model: &str,
        endpoint: &str,
        gauge: Option<(u32, Option<u32>)>,
        session: impl Into<String>,
    ) -> Self {
        Self {
            model: model.to_owned(),
            endpoint: endpoint.to_owned(),
            gauge,
            session: session.into(),
        }
    }
}

#[cfg(all(unix, any(test, feature = "rich-tui")))]
mod members;
#[cfg(all(unix, any(test, feature = "rich-tui")))]
pub(crate) use members::SessionMembers;
#[cfg(all(unix, feature = "rich-tui"))]
pub(crate) use members::{MemberInbox, MemberLine};

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 11:26 EST | Date: 2026-12-25
