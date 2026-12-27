//! Durable sub-agents (#3569): members that outlive the step that started
//! them, until the operator stops them or the session ends.
//!
//! A [`Flock`] is the operator's handle on them. Each is a row in the
//! session's [`Roster`], so the list under the prompt shows it like any
//! member; what is new is that it takes messages. How a member process is
//! started and kept is the composition root's ([`FlockLauncher`]): this crate
//! holds only the names, the rows and the inboxes, so it depends on no
//! process, terminal or backend.
//!
//! Everything a durable member is started with is confined; the operator's
//! `--unconfined` option is not built here.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::sync::mpsc::UnboundedSender;

use super::roster::{Member, MemberRow, Roster};

mod herding;
pub mod triage;
pub use herding::{Delivery, Herd, Owner, Review, WorkerStatus};

/// Installed only in an operator-led session. Members receive no handle.
pub type HerdTool<'a> = dyn Fn(&serde_json::Value) -> Result<String, String> + Send + Sync + 'a;

pub(crate) fn herding_definition() -> serde_json::Value {
    serde_json::json!({"type":"function","function":{
        "name":"herding",
        "description":"List named workers, dispatch a model-authored brief for operator review, or check progress and the worker's reply. Use status to follow a pending brief. Never substitute another worker. Only the operator can approve a dispatch.",
        "parameters":{"type":"object","properties":{
            "action":{"type":"string","enum":["list","status","dispatch"]},
            "worker":{"type":"string","description":"For status and dispatch, use the exact worker name from list."},
            "brief":{"type":"string","description":"For dispatch only. Describe one task, its limits and the evidence to return."}
        },"required":["action"],"additionalProperties":false}
    }})
}

/// The row role every durable member carries, followed by its name.
pub const ROLE_PREFIX: &str = "flock:";

/// How long [`Flock::close`] waits for every member to finish before it
/// gives up. It is a hang guard, not the real stop signal: the host asks
/// each member to stop and gives it a 10s grace to exit before killing its
/// process group, so this guard is longer than that grace.
pub const CLOSE_GUARD: Duration = Duration::from_secs(15);

/// The name a durable member's row role carries, or `None` for a step member.
#[must_use]
pub fn durable_name(role: &str) -> Option<&str> {
    role.strip_prefix(ROLE_PREFIX)
}

/// Longest name accepted.
const NAME_MAX: usize = 32;

/// How many durable members may run at once. A flock past this refuses to
/// start a new member.
pub const MAX_MEMBERS: usize = 8;

/// The session authority captured when the operator starts a durable member.
pub struct MemberAuthority {
    pub caveats: crate::Caveats,
    pub tools: Vec<String>,
    /// The session backend and model as the child can resolve them.
    pub route: crate::config::BackendOverride,
    /// The expected destination of that route after child-side resolution.
    pub destination: String,
}

impl MemberAuthority {
    /// The backend and model to show beside the member.
    #[must_use]
    pub fn route_label(&self) -> String {
        let name = self
            .route
            .name
            .as_deref()
            .unwrap_or(crate::config::BackendOverride::DEFAULT_NAME);
        match &self.route.model {
            Some(model) => format!("{name}/{model}"),
            None => name.to_owned(),
        }
    }
}

/// Starts the process behind a durable member. Implemented where processes
/// are started.
pub trait FlockLauncher: Send + Sync {
    /// Start a confined durable member that reports through `member` and
    /// ends when `member` is asked to stop. Returns where its messages go.
    ///
    /// # Errors
    /// Why the member could not be started.
    fn launch(
        &self,
        name: &str,
        member: Member,
        authority: &MemberAuthority,
    ) -> Result<UnboundedSender<Delivery>, String>;
}

struct Seat {
    name: String,
    id: u64,
    inbox: UnboundedSender<Delivery>,
    // One strong reference per outstanding message, including operator sends.
    pending: Arc<()>,
    owner: Option<Owner>,
    access: String,
    route: String,
    profile: Option<triage::Profile>,
}

/// The session's durable members.
pub struct Flock {
    roster: Arc<Roster>,
    launcher: Arc<dyn FlockLauncher>,
    seats: Mutex<Vec<Seat>>,
    dispatches: Mutex<Vec<herding::Record>>,
}

/// A name the operator can type and the list can show on one row.
fn valid(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= NAME_MAX
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// None survive the session: when the last handle goes, every member is asked
/// to stop.
impl Drop for Flock {
    fn drop(&mut self) {
        let seats = self.seats.get_mut().unwrap_or_else(PoisonError::into_inner);
        for seat in seats.iter() {
            self.roster.stop(seat.id);
        }
    }
}

impl std::fmt::Debug for Flock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Flock")
            .field("members", &self.list())
            .finish_non_exhaustive()
    }
}

impl Flock {
    #[must_use]
    pub fn new(roster: Arc<Roster>, launcher: Arc<dyn FlockLauncher>) -> Self {
        Self {
            roster,
            launcher,
            seats: Mutex::default(),
            dispatches: Mutex::default(),
        }
    }

    fn seats(&self) -> std::sync::MutexGuard<'_, Vec<Seat>> {
        self.seats.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The live durable members, oldest first, with their names.
    #[must_use]
    pub fn list(&self) -> Vec<(String, MemberRow)> {
        let rows = self.roster.rows();
        self.seats()
            .iter()
            .filter_map(|seat| {
                let row = rows.iter().find(|row| row.id == seat.id)?;
                row.state
                    .is_live()
                    .then(|| (seat.name.clone(), row.clone()))
            })
            .collect()
    }

    /// Ask every member to stop, then wait for them all to have finished.
    ///
    /// This is the session's end: nothing else waits for durable members, so
    /// a member's tool process groups otherwise outlive the session. The wait
    /// is bounded by [`CLOSE_GUARD`]; a member still live after it is left to
    /// the host's own group-kill backstop, since this crate holds no process.
    pub async fn close(&self) {
        let ids: Vec<u64> = self.seats().iter().map(|seat| seat.id).collect();
        for id in ids {
            self.roster.stop(id);
        }
        let _ = tokio::time::timeout(CLOSE_GUARD, async {
            while !self.list().is_empty() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await;
    }

    /// The name a new member would get for `name`, or why it may not start.
    /// Checks the cap, validity, auto-naming where none was given, and
    /// whether the name is already running — before any authority is
    /// captured or a launch attempted.
    ///
    /// # Errors
    /// A full flock, a name that is not typeable, or one already running.
    pub fn name_for(&self, name: Option<&str>) -> Result<String, String> {
        let live = self.list();
        if live.len() >= MAX_MEMBERS {
            return Err(format!(
                "{MAX_MEMBERS} sub-agents are already running: stop one with `/flock stop <name>` first"
            ));
        }
        let name = match name {
            Some(name) if !valid(name) => {
                return Err(format!(
                    "`{name}` is not a name: use letters, digits, - and _ (up to {NAME_MAX})"
                ))
            }
            Some(name) => name.to_string(),
            None => (1..)
                .map(|n| format!("flock-{n}"))
                .find(|candidate| live.iter().all(|(taken, _)| taken != candidate))
                .unwrap_or_default(),
        };
        if live.iter().any(|(taken, _)| *taken == name) {
            return Err(format!("`{name}` is already running"));
        }
        Ok(name)
    }

    /// Start a durable member called `name`, or `flock-N` when none is given.
    ///
    /// # Errors
    /// A name that is invalid or already in use, a full flock, or a launch
    /// that failed.
    pub fn start(&self, name: Option<&str>, authority: &MemberAuthority) -> Result<String, String> {
        let name = self.name_for(name)?;
        // A stop-all leaves the roster halted; a member started after it
        // is the operator's new word.
        if self.roster.halted() {
            self.roster.reset();
        }
        let member = self.roster.start(
            &format!("{ROLE_PREFIX}{name}"),
            None,
            "waiting for a message",
        );
        let id = member.id();
        let inbox = match self.launcher.launch(&name, member, authority) {
            Ok(inbox) => inbox,
            Err(why) => {
                self.roster.forget(id);
                return Err(why);
            }
        };
        self.seats().push(Seat {
            name: name.clone(),
            id,
            inbox,
            pending: Arc::new(()),
            owner: None,
            access: String::new(),
            route: authority.route_label(),
            profile: triage::Profile::capture(authority).ok(),
        });
        Ok(name)
    }

    /// Ask `name` to stop. `false` when no live member has that name.
    pub fn stop(&self, name: &str) -> bool {
        let id = self.list().into_iter().find(|(n, _)| n == name);
        id.is_some_and(|(_, row)| self.roster.stop(row.id))
    }

    /// The roster id of a durable member, for switching into it.
    #[must_use]
    pub fn id_of(&self, name: &str) -> Option<u64> {
        self.list()
            .into_iter()
            .find(|(n, _)| n == name)
            .map(|(_, row)| row.id)
    }

    /// Whether roster row `id` is a durable member: the rows a surface may
    /// give the keys to. Step members never are.
    #[must_use]
    pub fn is_durable(&self, id: u64) -> bool {
        self.seats().iter().any(|seat| seat.id == id)
    }

    /// Send the member behind row `id` a message. It is shown in the
    /// member's view as the operator's words before it is delivered.
    ///
    /// # Errors
    /// The row is not a live durable member.
    pub fn send(&self, id: u64, text: &str) -> Result<(), String> {
        let live = self
            .roster
            .rows()
            .iter()
            .any(|row| row.id == id && row.state.is_live());
        let seats = self.seats();
        let seat = seats
            .iter()
            .find(|seat| seat.id == id && live)
            .ok_or("that sub-agent is not running")?;
        self.roster.record(id, &format!("you: {text}"));
        seat.inbox
            .send(Delivery::operator(seat, text))
            .map_err(|_| "that sub-agent is not running".to_string())
    }
}

#[cfg(test)]
#[path = "flock_tests.rs"]
mod tests;

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 14:38 EST | Date: 2026-12-25
