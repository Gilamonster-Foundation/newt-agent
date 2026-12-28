//! One role ceiling for a member, one revocable tool set per submitted job.
//! The driver owns revocation. An observer gets only the immutable IDs.
use super::{entry_name, ExposureSettings};
use crate::agentic::shepherd::MemberBuildGrant;
use crate::agentic::user_tools::{self, UserTools};
use crate::{Caveats, Scope};
use content_addressable::{canonical, ContentId, MemoryStore, NodeStoreExt};
use newt_policy::caveats::{CountBound, CountBoundExt};
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

/// Only sealed user tools have a source identity. Keep the tool's
/// declared authority separate from the union allowed for the job.
fn reviewed<'a>(
    catalog: Option<&'a UserTools>,
    name: &str,
) -> Option<(&'a ContentId, &'a Caveats)> {
    catalog?
        .entries()
        .find_map(|(tool, source, _, grant)| (tool == name).then_some((source, grant)))
}

/// The operator and role have already agreed to this ceiling. It is never
/// deserialized from tool input. A fresh job gets a fresh forwarder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemberGrant {
    ceiling: Caveats,
    check: Option<MemberBuildGrant>,
    active: Option<Brief>,
    pub(super) discovery: bool,
}

impl MemberGrant {
    pub(super) fn new(ceiling: Caveats) -> Self {
        Self {
            ceiling,
            check: None,
            active: None,
            discovery: false,
        }
    }

    pub(super) fn narrow(&mut self, ceiling: &Caveats) {
        self.ceiling = self.ceiling.meet(ceiling);
    }

    pub(super) fn effective(&self, grant: &Caveats) -> Caveats {
        self.ceiling.meet(grant)
    }

    pub(super) fn allows(&self, name: &str, catalog: Option<&UserTools>) -> bool {
        let c = &self.ceiling;
        let read = c.fs_read != Scope::none();
        let write = c.fs_write != Scope::none();
        let exec = c.exec != Scope::none();
        let network = c.net != Scope::none();
        if !c.max_calls.permits_one_more(0) || c.valid_for_generation == Scope::none() {
            return false;
        }
        if self.active.as_ref().is_some_and(|job| !job.permits(name)) {
            return false;
        }
        if user_tools::handles(name) {
            // A name alone cannot introduce a new tool. A reviewed specialist
            // has no delegation primitive, even under a permissive ceiling.
            return reviewed(catalog, name).is_some_and(|(_, grant)| grant.leq(c));
        }
        match name {
            "tool_search"
            | "get_context_remaining"
            | "submit_verdict"
            | "render_report"
            | "prompt_read"
            | "artifact_read"
            | "resume_context"
            | "request_user_input"
            | "memory_fetch"
            | "plan_get" => true,
            "read_file"
            | "list_dir"
            | "find"
            | "grep"
            | "code_search"
            | "where_is"
            | "goto_definition"
            | "text_search"
            | "find_references"
            | "find_tests"
            | "find_callers"
            | "find_callees"
            | "find_implementations"
            | "find_hierarchy"
            | "inspect_type"
            | "impact"
            | "git" => read,
            "write_file" | "edit_file" | "delete_file" => write,
            "run_command" => exec || self.check.is_some() && read && write,
            "lifecycle" => read && write && exec,
            "web_fetch" => network,
            // A confined member cannot borrow a session-only capability,
            // including an MCP or pane handle, just by listing its name.
            _ => matches!(
                c,
                Caveats {
                    fs_read: Scope::All,
                    fs_write: Scope::All,
                    exec: Scope::All,
                    net: Scope::All,
                    max_calls: CountBound::Unlimited,
                    valid_for_generation: Scope::All,
                }
            ),
        }
    }

    pub(super) fn shape(&self, def: &mut Value) {
        if entry_name(def) == Some("run_command") && self.ceiling.exec == Scope::none() {
            if let Some(check) = &self.check {
                def["function"]["description"] = "Run the approved project check.".into();
                def["function"]["parameters"] = serde_json::json!({
                    "type":"object", "additionalProperties":false,
                    "properties":{"command":{"type":"string","enum":[check.command()]}},
                    "required":["command"]
                });
            }
        }
    }

    pub(super) fn record<'a>(
        &self,
        defs: impl Iterator<Item = &'a Value>,
        catalog: Option<&UserTools>,
    ) {
        if let Some(job) = &self.active {
            job.record(defs, &self.ceiling, self.check.as_ref(), catalog);
        }
    }
}

/// The host may remove tools from a running job. There is no operation
/// that adds a tool, increases its authority, or reopens a finished job.
#[derive(Clone, Default)]
pub(crate) struct Brief(Arc<Mutex<State>>);

impl std::fmt::Debug for Brief {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Brief").finish_non_exhaustive()
    }
}
impl PartialEq for Brief {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for Brief {}

#[derive(Default)]
struct State {
    closed: bool,
    remaining: Option<BTreeSet<String>>,
    store: MemoryStore,
    snapshot: Option<LoadoutReceipt>,
}

/// Only identities and tool names go into events. The grant and the
/// underlying definitions stay in the driver's private content store.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct LoadoutReceipt {
    pub id: ContentId,
    pub tools: BTreeMap<String, ContentId>,
}

#[derive(Serialize)]
struct Minted<'a> {
    template: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<&'a ContentId>,
    definition: &'a Value,
    grant: &'a Caveats,
    build: Option<&'a MemberBuildGrant>,
}

impl State {
    fn put(&mut self, value: &impl Serialize) -> Option<ContentId> {
        let canonical = canonical::to_canonical_dagcbor(value).ok()?;
        self.store.put_checked(&canonical).ok()
    }

    fn update(&mut self, mut tools: BTreeMap<String, ContentId>) {
        if let Some(keep) = &self.remaining {
            tools.retain(|name, _| keep.contains(name));
        }
        // The sorted map gives each template one meaning regardless of
        // catalog order. A repeated tool points at the same stored bytes.
        self.snapshot = self.put(&tools).map(|id| LoadoutReceipt { id, tools });
        if self.snapshot.is_none() {
            self.closed = true;
        }
    }
}

impl Brief {
    fn permits(&self, name: &str) -> bool {
        self.0.lock().is_ok_and(|s| {
            !s.closed
                && s.remaining.as_ref().is_none_or(|set| set.contains(name))
                && s.snapshot
                    .as_ref()
                    .is_none_or(|m| m.tools.contains_key(name))
        })
    }

    fn record<'a>(
        &self,
        defs: impl Iterator<Item = &'a Value>,
        grant: &Caveats,
        check: Option<&MemberBuildGrant>,
        catalog: Option<&UserTools>,
    ) {
        let Ok(mut state) = self.0.lock() else {
            return;
        };
        if state.closed {
            return;
        }
        let mut tools = BTreeMap::new();
        for def in defs {
            let Some(name) = entry_name(def) else {
                continue;
            };
            let (source, authority) = match reviewed(catalog, name) {
                Some((source, own)) => (Some(source), own),
                None => (None, grant),
            };
            let Some(id) = state.put(&Minted {
                template: name,
                source,
                definition: def,
                grant: authority,
                build: check.filter(|_| name == "run_command"),
            }) else {
                state.closed = true;
                state.snapshot = None;
                return;
            };
            if tools
                .insert(name.to_owned(), id)
                .is_some_and(|other| other != id)
            {
                // A name must identify one exact template in this brief.
                state.closed = true;
                state.snapshot = None;
                return;
            }
        }
        if let Some(previous) = &state.snapshot {
            // A freshly derived catalog may drop tools for this brief,
            // but it cannot issue a new template under an existing name.
            tools.retain(|name, id| previous.tools.get(name) == Some(id));
        }
        state.update(tools);
    }

    pub(crate) fn retain(&self, tools: &[String]) {
        if let Ok(mut state) = self.0.lock() {
            if state.closed {
                return;
            }
            match &mut state.remaining {
                None => state.remaining = Some(tools.iter().cloned().collect()),
                Some(remaining) => remaining.retain(|name| tools.contains(name)),
            }
            if let Some(previous) = state.snapshot.take() {
                state.update(previous.tools);
            }
        }
    }

    pub(crate) fn receipt(&self) -> Option<LoadoutReceipt> {
        self.0.lock().ok()?.snapshot.clone()
    }
}

pub(crate) struct Job(pub(crate) Brief);
impl Drop for Job {
    fn drop(&mut self) {
        if let Ok(mut state) = self.0 .0.lock() {
            state.closed = true;
        }
    }
}

impl ExposureSettings {
    /// Start with discovery only. This never restores a tool denied by an
    /// operator or permits a member to choose outside the current grant.
    #[must_use]
    pub fn with_member_discovery(mut self) -> Self {
        if let Some(policy) = self.member_grant.as_mut() {
            policy.discovery = true;
        }
        self
    }

    pub(crate) fn start_brief(
        &mut self,
        grant: &Caveats,
        check: Option<&MemberBuildGrant>,
    ) -> Option<Job> {
        let current = self.attenuate(grant.clone());
        let policy = self.member_grant.as_mut()?;
        policy.narrow(&current);
        policy.check = check
            .filter(|approved| approved.covers_workspace(&current))
            .cloned();
        let job = Brief::default();
        policy.active = Some(job.clone());
        Some(Job(job))
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 11:56 EST | Date: 2026-12-27
