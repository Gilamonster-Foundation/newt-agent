//! Agent Mesh transport for Newt session sharing and newt-web docking.
//!
//! A hub asks a peer newt-agent to LIST its sessions, MIRROR one session's
//! transcript, or ENQUEUE a prompt, carried over the bus's request/reply on the
//! `newt/dock/v1` topic. This is the [`crate::NewtDockService`] responder + the
//! [`DockClient`] dialer; newt-web's `dock::DockSource` MVP HTTP backend swaps to
//! this for the real cross-machine transport (`docs/decisions/newt_web_docking`
//! K7). The richer duplex `session_streams` primitive (live push) is a later
//! refinement — request/reply covers list/mirror/inject.
//!
//! Authorization: same operator is *authentication*, not authorization. The bus
//! handshake proves the caller shares the operator `UserKey`, but the responder
//! still resolves the VERIFIED caller agent fingerprint (from
//! [`RequestContext`], the envelope signer) against its OWN signed dock registry
//! and enforces the approved [`DockScope`](newt_core::dock_registry::DockScope) per operation — so a sibling agent the
//! operator never approved is refused here, at the resource owner, not merely on
//! the bypassable dialer. Fail-closed by default; `NEWT_INSECURE_DOCK_NO_APPROVAL`
//! applies only to the legacy store-wide responder. **D2 across the mesh:** `Inject` enqueues into the
//! peer's own store inbox via `ConversationStore::inject_prompt`; the peer's own
//! REPL consumes it and stays the sole writer — the hub never writes a remote
//! transcript.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use std::time::Duration;

use agent_mesh_bus::{Bus, BusOptions, PeerEndpoint, RequestContext, SequenceReservations, Topic};
use agent_mesh_core::{
    AgentKey, AgentMetadata, Caveats, Fingerprint, RevocationGuard, RevocationLog, UserKey,
};
use anyhow::Context;
use newt_core::dock_registry::PairingStep;
use serde::{Deserialize, Serialize};

mod errors;
mod evidence;
use errors::refused;
pub use errors::DockError;
pub use evidence::{DockAttention, DockEvidence, DockObservedTurn};

/// Topic (under the operator's user namespace) for dock requests.
pub const DOCK_TOPIC: &str = "newt/dock/v1";
/// Capability tag a dockable agent advertises in mDNS so a hub can pre-filter.
pub const DOCK_CAPABILITY_TAG: &str = "newt-session";

/// Which end of a dock this process is. Each end has its own identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DockRole {
    /// The cockpit that lists, mirrors and injects: newt-web's [`DockClient`].
    Hub,
    /// The machine whose sessions are docked: the [`NewtDockService`] responder.
    Host,
}

impl DockRole {
    /// `hub` or `host`.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Hub => "hub",
            Self::Host => "host",
        }
    }

    fn capabilities(self) -> Vec<String> {
        match self {
            Self::Hub => Vec::new(),
            Self::Host => vec![DOCK_CAPABILITY_TAG.to_string()],
        }
    }
}

/// This installation's dock agent key for `role`: **derived, never stored**
/// (`docs/decisions/newt_web_docking.md` K8.4).
///
/// A dock approval pins an agent's fingerprint, so that fingerprint must
/// survive a restart. The key is recomputed from the operator's root key with
/// `AgentKey::issue_derived`, which leaves agent-mesh's "agent private bytes are
/// never persisted" contract intact. The label carries `instance` because every
/// machine of one operator shares that root: without it, two hosts would derive
/// the same key — and the same mesh endpoint id.
#[must_use]
pub fn dock_agent(user: &UserKey, role: DockRole, instance: &str) -> AgentKey {
    let label = format!("newt/dock/v1/{}/{instance}", role.name());
    derive_agent(user, role, instance, &label)
}

fn derive_agent(user: &UserKey, role: DockRole, instance: &str, label: &str) -> AgentKey {
    AgentKey::issue_derived(
        user,
        label,
        AgentMetadata {
            role: format!("newt-dock-{}", role.name()),
            host: instance.to_string(),
            capabilities: role.capabilities(),
            issued_at: "2026-01-01T00:00:00Z".into(), // a claim; expiry is generation-based
            expires_at: None,
            caveats: Caveats::top(),
        },
    )
}

/// Load the existing operator identity and installation name.
///
/// # Errors
/// Refuses a missing or unreadable operator key or an invalid instance file.
pub fn dock_identity(state_dir: &Path) -> anyhow::Result<(UserKey, String)> {
    let user =
        UserKey::load(&state_dir.join("identity.pem")).context("load the operator identity")?;
    Ok((
        user,
        dock_instance(state_dir).context("read the dock instance name")?,
    ))
}

/// Use a separate endpoint for each live session, stable on resume. The
/// private derivation label includes the conversation id, the certificate
/// advertises only the usual installation name.
///
/// # Errors
/// Propagates errors from [`dock_identity`].
pub fn session_identity(
    state_dir: &Path,
    role: DockRole,
    id: &str,
) -> anyhow::Result<(UserKey, AgentKey)> {
    let (user, instance) = dock_identity(state_dir)?;
    let label = format!("newt/dock/v1/session/{}/{instance}/{id}", role.name());
    let agent = derive_agent(&user, role, &instance, &label);
    Ok((user, agent))
}

/// Parse the direct dial endpoint used by both Newt terminals and uplinks.
///
/// # Errors
/// A dial needs a full public key and numeric socket address.
pub fn parse_endpoint(spec: &str) -> anyhow::Result<PeerEndpoint> {
    let (key, addr) = spec
        .split_once('@')
        .context("expected <public-key>@<ip>:<port>")?;
    let key = newt_core::dock_registry::decode_agent_pubkey(key)
        .context("the public key must be 64 hex characters")?;
    let addr: std::net::SocketAddr = addr.parse().context("expected <ip>:<port>")?;
    anyhow::ensure!(
        addr.port() != 0 && !addr.ip().is_unspecified(),
        "use a reachable address and a nonzero port"
    );
    Ok(PeerEndpoint::new(key, addr))
}

/// The file, in a state dir, naming this installation for [`dock_agent`].
pub const DOCK_INSTANCE_FILE: &str = "dock-instance";

/// This installation's dock instance name, from [`DOCK_INSTANCE_FILE`] in
/// `state_dir`, created with a random name on first use.
///
/// The name is not a secret — it only keeps two installations' derived keys
/// apart — so it may be stored. It does select which key the operator root
/// derives, so it is the operator's alone to choose: write `nuc1` into the
/// file to name the machine. Changing it changes this installation's dock
/// identity, so existing approvals must be re-granted.
///
/// Concurrent first starts agree on one name: each candidate is written in
/// full to its own file and published by hard link, which fails rather than
/// replace a name already published, and a loser reads the winner's.
///
/// # Errors
/// An unreadable file, a state dir the name cannot be published in, or an
/// empty file — it is refused rather than regenerated, because two starts
/// both "recovering" it could each pick a different identity.
pub fn dock_instance(state_dir: &Path) -> std::io::Result<String> {
    let path = state_dir.join(DOCK_INSTANCE_FILE);
    let read = || -> std::io::Result<String> {
        let name = std::fs::read_to_string(&path)?.trim().to_string();
        if name.is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!(
                    "{} is empty: write a name into it or delete it",
                    path.display()
                ),
            ));
        }
        Ok(name)
    };
    match read() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        found => return found,
    }
    let name = newt_core::new_conversation_id();
    std::fs::create_dir_all(state_dir)?;
    let candidate = state_dir.join(format!(".{DOCK_INSTANCE_FILE}.{name}"));
    std::fs::write(&candidate, format!("{name}\n"))?;
    let published = std::fs::hard_link(&candidate, &path);
    let _ = std::fs::remove_file(&candidate);
    match published {
        Ok(()) => Ok(name),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => read(),
        Err(e) => Err(e),
    }
}

const DOCK_TIMEOUT: Duration = Duration::from_secs(5);
const SESSION_LIMIT: usize = 30;
/// The longest prompt a peer may queue.
const PROMPT_LIMIT_BYTES: usize = 64 * 1024;

/// A dock request from a hub to a peer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum DockRequest {
    /// List the peer's sessions.
    ListSessions,
    /// Mirror one session's transcript (read-only).
    Transcript { conv: String },
    /// Read offer references for the peer's current sessions.
    Attention,
    /// Read tool evidence and turn references for one session.
    Evidence { conv: String },
    /// Enqueue a prompt into the peer's session (D2 — the peer runs it).
    Inject { conv: String, text: String },
}

/// A dock reply from a peer to a hub.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum DockReply {
    Sessions(Vec<DockSessionInfo>),
    Transcript(DockTranscript),
    Attention(DockAttention),
    Evidence(DockEvidence),
    Injected,
    NotFound,
    Error(String),
}

/// One remote session (the wire twin of newt-web's `dock::DockedSession`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DockSessionInfo {
    pub id: String,
    pub title: String,
    pub workspace: String,
    pub turns: usize,
    pub live: bool,
}

/// A mirrored transcript.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DockTranscript {
    pub title: String,
    pub turns: Vec<DockTurn>,
}

/// One `(user, assistant)` turn.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DockTurn {
    pub user: String,
    pub assistant: String,
}

/// The caller's authorization on THIS responder. `None` means enforcement is
/// off (the explicit unsafe opt-out — serve any same-operator caller); `Some` is
/// the scope the caller's approved dock is limited to, enforced per operation.
type Authz = Option<newt_core::dock_registry::DockScope>;

/// Whether the responder-side approved-dock gate is disabled. Fail-closed by
/// default: a caller must be in this peer's signed dock registry unless the
/// named unsafe opt-out is set (loopback dev / raw-transport testing).
fn dock_approval_disabled() -> bool {
    std::env::var("NEWT_INSECURE_DOCK_NO_APPROVAL")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
}

/// Authorize the caller (verified agent fingerprint) against THIS peer's signed
/// dock registry. This is the resource-owning responder's own decision — same
/// operator is authentication, not authorization, so a sibling agent the
/// operator never approved is refused here even though the handshake admitted
/// it. Re-reads the registry per request, so a revocation committed before the
/// request denies (revocation linearization).
fn authorize_caller(state_dir: &Path, caller_agent_fp: &str) -> Result<Authz, DockReply> {
    if dock_approval_disabled() {
        return Ok(None);
    }
    require_approval(state_dir, caller_agent_fp)
}

fn require_approval(state_dir: &Path, caller_agent_fp: &str) -> Result<Authz, DockReply> {
    match approved_record(state_dir, caller_agent_fp) {
        Some(record) => Ok(Some(record.scope)),
        None => Err(refused(&format!(
            "caller {}… is not an approved dock on this peer (run `newt dock approve` here)",
            &caller_agent_fp[..12.min(caller_agent_fp.len())]
        ))),
    }
}

/// `agent_fp`'s approval in `state_dir`'s signed dock registry, re-read and
/// re-verified from disk. `None` when it is not approved.
fn approved_record(
    state_dir: &Path,
    agent_fp: &str,
) -> Option<newt_core::dock_registry::DockRecord> {
    let config = state_dir.join("config.toml");
    let identity = state_dir.join("identity.pem");
    let (registry, _warnings) =
        newt_core::dock_registry::load_docks_with_identity(&config, &identity);
    registry.approved(agent_fp)
}

/// Recheck the local approval before each direct terminal request. The
/// responder independently checks its approval of the caller.
///
/// # Errors
/// Refuses disabled docking and unapproved or revoked peers.
pub fn server_scope(
    state_dir: &Path,
    peer: &PeerEndpoint,
) -> anyhow::Result<newt_core::dock_registry::DockScope> {
    anyhow::ensure!(
        !disabled(state_dir),
        "docking disabled, use `/dock enable` first"
    );
    let fp = newt_core::dock_registry::agent_fingerprint_of_pubkey(&peer.agent_pubkey);
    let record = approved_record(state_dir, &fp)
        .context("unapproved server, compare the six words and run `newt dock approve` locally")?;
    anyhow::ensure!(
        record.scope.allows_read(),
        "server scope does not permit reading"
    );
    Ok(record.scope)
}

/// Admit the host that sent `host`: promoted if this hub's own signed registry
/// approves it; otherwise staged, for the operator to promote with `newt dock
/// approve --staged` (K8.5). A pairing `step` is applied whether or not the
/// host is promoted, since a host that no longer approves this hub pairs again
/// to re-approve it (K8.8). The reply names the pairing this hub holds for the
/// host, so a host can tell when the pairing it shows is no longer the hub's.
///
/// Only the registry decides. The responder's insecure opt-out
/// (`NEWT_INSECURE_DOCK_NO_APPROVAL`) is not consulted here: it may loosen who
/// a host answers, never which hosts a hub serves.
fn admit_host(
    state_dir: &Path,
    host: &crate::uplink::Hello,
    step: Option<PairingStep>,
    hub_pubkey: &[u8; 32],
) -> crate::uplink::Admit {
    use newt_core::dock_registry::{
        decode_agent_pubkey, pair_staged_host, stage_host, staged_hosts,
    };
    let host_fp = Fingerprint::of_bytes(&host.pubkey).hex();
    let approval = approved_record(state_dir, &host_fp);
    let config = state_dir.join("config.toml");
    let now = std::time::SystemTime::now();
    let mut pairing = None;
    if approval.is_none() || step.is_some() {
        let fresh_nonce = agent_mesh_bus::CorrelationId::new_random().0;
        match stage_host(&config, &host.pubkey, &host.instance, hub_pubkey, now).and_then(|()| {
            step.map(|step| {
                pair_staged_host(&config, &host.pubkey, hub_pubkey, step, fresh_nonce, now)
            })
            .transpose()
        }) {
            Ok(reply) => pairing = reply,
            Err(e) => {
                tracing::warn!(error = %e, host = %host_fp, "dock uplink: could not stage host");
            }
        }
    }
    // A pairing under way outranks the one an approval was signed under.
    let staged = staged_hosts(&config, now).into_iter().find(|s| {
        s.peer_agent_fingerprint == host_fp
            && decode_agent_pubkey(&s.hub_pubkey).as_ref() == Some(hub_pubkey)
    });
    let paired = staged
        .and_then(|s| s.pairing())
        .map(|p| p.transcript_id)
        .or_else(|| approval.as_ref().map(|r| r.transcript_id.clone()));
    crate::uplink::Admit {
        promoted: approval.is_some(),
        pairing,
        paired,
    }
}

pub use newt_core::dock_registry::{exposure_disabled as disabled, DOCK_DISABLED_MARKER};

/// Where a hub stands with this host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HubStanding {
    /// Approved in this host's own registry: the host serves it.
    Approved,
    /// Not approved (never, or revoked): the host may pair with it but serves
    /// it nothing.
    NotApproved,
    /// Dock exposure is disabled on this host (the kill switch).
    Disabled,
}

/// Where the hub with fingerprint `hub_fp` stands with this host. Only this
/// host's registry and kill switch decide; the responder's insecure opt-out
/// does not approve a hub.
#[must_use]
pub fn hub_standing(state_dir: &Path, hub_fp: &str) -> HubStanding {
    if disabled(state_dir) {
        HubStanding::Disabled
    } else if approved_record(state_dir, hub_fp).is_some() {
        HubStanding::Approved
    } else {
        HubStanding::NotApproved
    }
}

/// Synchronous (SQLite); the async handler runs it on a blocking thread.
fn handle_scoped(
    state_dir: &Path,
    caller_agent_fp: &str,
    authz: Authz,
    req: DockRequest,
    session: Option<&str>,
) -> DockReply {
    // The operator's dock-exposure kill-switch (requirement 7): a marker file in
    // the state dir. Fail-closed — while present, every dock request is refused
    // over the MESH too, not only over HTTP, so a forcible undock is complete
    // across transports.
    if disabled(state_dir) {
        return refused("dock exposure disabled by the operator");
    }
    // Per-operation scope enforcement (skipped only under the unsafe opt-out):
    // a Mirror dock may read but not inject.
    if let Some(scope) = authz {
        let permitted = match &req {
            DockRequest::ListSessions
            | DockRequest::Transcript { .. }
            | DockRequest::Attention
            | DockRequest::Evidence { .. } => scope.allows_read(),
            DockRequest::Inject { .. } => scope.allows_inject(),
        };
        if !permitted {
            return refused(&format!(
                "caller's dock scope `{}` does not permit this operation",
                scope.as_wire()
            ));
        }
    }
    use newt_core::ConversationStore;
    // `list_all` is cross-workspace, so the workspace arg here is irrelevant; the
    // transcript/inject paths re-open FENCED at the conversation's own workspace.
    let open = |ws: &Path| ConversationStore::new(state_dir, ws, 1000);
    if let Some(id) = session {
        match &req {
            DockRequest::Transcript { conv }
            | DockRequest::Evidence { conv }
            | DockRequest::Inject { conv, .. }
                if conv != id =>
            {
                return DockReply::NotFound
            }
            _ => {}
        }
        // Releasing or transferring the claim immediately ends access, even
        // before the terminal returns to its prompt to close the bus.
        if !open(state_dir).is_ok_and(|s| {
            s.live_owner(id)
                .ok()
                .flatten()
                .is_some_and(|owner| s.owns_claim(&owner))
        }) {
            return DockReply::NotFound;
        }
    }
    match req {
        DockRequest::Attention => evidence::attention(state_dir, session),
        DockRequest::Evidence { conv } => evidence::evidence(state_dir, &conv),
        DockRequest::ListSessions => match open(state_dir).and_then(|s| {
            let list = s.list_all()?;
            Ok(list
                .into_iter()
                .filter(|(c, _)| session.is_none() || session == Some(c.id.as_str()))
                .take(SESSION_LIMIT)
                .map(|(c, workspace)| {
                    let live = s
                        .live_owner(&c.id)
                        .ok()
                        .flatten()
                        .is_some_and(|owner| s.is_owner_live(&owner));
                    DockSessionInfo {
                        id: c.id,
                        title: c.title,
                        workspace,
                        turns: c.turn_count,
                        live,
                    }
                })
                .collect::<Vec<_>>())
        }) {
            Ok(sessions) => DockReply::Sessions(sessions),
            Err(e) => DockReply::Error(e.to_string()),
        },
        DockRequest::Transcript { conv } => match resolve_ws(state_dir, &conv) {
            None => DockReply::NotFound,
            Some(ws) => match open(Path::new(&ws)).and_then(|s| s.load(&conv)) {
                Ok(rec) => DockReply::Transcript(DockTranscript {
                    title: rec.title,
                    turns: rec
                        .turns
                        .iter()
                        .map(|t| DockTurn {
                            user: t.user.clone(),
                            assistant: t.assistant.clone(),
                        })
                        .collect(),
                }),
                Err(_) => DockReply::NotFound,
            },
        },
        DockRequest::Inject { text, .. } if text.len() > PROMPT_LIMIT_BYTES => refused(&format!(
            "the prompt is longer than {PROMPT_LIMIT_BYTES} bytes"
        )),
        DockRequest::Inject { conv, text } => match resolve_ws(state_dir, &conv) {
            None => DockReply::NotFound,
            Some(ws) => {
                let sender = newt_core::DockSender {
                    share: session.is_some(),
                    agent_fp: authz.map(|_| caller_agent_fp.to_string()),
                };
                match open(Path::new(&ws)).and_then(|s| s.inject_dock_prompt(&conv, &text, &sender))
                {
                    Ok(newt_core::InjectOutcome::Full) => refused(&format!(
                        "{} remote prompts already wait in this session",
                        newt_core::DOCK_PENDING_LIMIT
                    )),
                    Ok(_) => DockReply::Injected,
                    Err(e) => DockReply::Error(e.to_string()),
                }
            }
        },
    }
}

/// Answer one dock request from `caller_agent_fp` (a verified agent
/// fingerprint): authorize the caller FIRST — refuse before any disclosure or
/// side effect — then handle it. Shared by the direct responder
/// ([`NewtDockService`]) and the uplink ([`crate::DockUplink`]), so both carry
/// exactly the same authorization. SQLite is synchronous, so it runs on a
/// blocking thread.
pub(crate) async fn serve_dock(
    state_dir: PathBuf,
    caller_agent_fp: String,
    request: Result<DockRequest, String>,
    session: Option<Weak<SessionShare>>,
) -> DockReply {
    tokio::task::spawn_blocking(move || {
        let authorize = if session.is_some() {
            require_approval
        } else {
            authorize_caller
        };
        let authz = match authorize(&state_dir, &caller_agent_fp) {
            Ok(authz) => authz,
            Err(deny) => return deny,
        };
        let share = match session {
            Some(weak) => match weak.upgrade() {
                Some(active) => Some(active),
                None => return DockReply::NotFound,
            },
            None => None,
        };
        let reply = match request {
            Ok(req) => handle_scoped(
                &state_dir,
                &caller_agent_fp,
                authz,
                req,
                share.as_ref().map(|s| s.id.as_str()),
            ),
            Err(e) => return DockReply::Error(format!("bad dock request: {e}")),
        };
        if let (DockReply::Injected, Some(active)) = (&reply, share) {
            (active.wake)();
        }
        reply
    })
    .await
    .unwrap_or_else(|e| DockReply::Error(format!("dock handler panicked: {e}")))
}

/// The workspace path a conversation belongs to (store `load`/`inject` are
/// workspace-fenced, so the caller need not know it).
fn resolve_ws(state_dir: &Path, conv: &str) -> Option<String> {
    newt_core::ConversationStore::new(state_dir, state_dir, 1000)
        .ok()?
        .list_all()
        .ok()?
        .into_iter()
        .find(|(c, _)| c.id == conv)
        .map(|(_, w)| w)
}

/// The listener holds the only long-lived reference. Its handler must never
/// keep a session shared after the terminal drops it.
pub(crate) struct SessionShare {
    id: String,
    wake: Box<dyn Fn() + Send + Sync>,
}

/// The dock **responder**: binds a bus and answers dock requests over
/// `newt/dock/v1` from the store at `state_dir`. Mirrors `NewtMeshService`.
pub struct NewtDockService {
    bus: Bus,
    agent_pubkey: [u8; 32],
    session: Option<Arc<SessionShare>>,
}

impl NewtDockService {
    /// Bind on `port` (0 = ephemeral) and serve docks from `state_dir`, where
    /// its envelope sequences are also reserved (`dock_sequences`).
    ///
    /// # Errors
    /// Propagates a bus bind failure, or a revocation log in `state_dir` that
    /// does not open.
    pub async fn bind(
        user: &UserKey,
        agent: AgentKey,
        state_dir: PathBuf,
        port: u16,
    ) -> anyhow::Result<Self> {
        Self::bind_scoped(user, agent, state_dir, port, None).await
    }

    /// Share only the terminal's live conversation. A signed approval is
    /// always required. Wake the local editor after enqueuing a prompt.
    ///
    /// # Errors
    /// Returns an error if disabled, unclaimed, or unable to bind.
    pub async fn bind_session(
        user: &UserKey,
        agent: AgentKey,
        state_dir: PathBuf,
        port: u16,
        id: String,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> anyhow::Result<Self> {
        anyhow::ensure!(
            !disabled(&state_dir),
            "docking disabled, use `/dock enable` first"
        );
        let store = newt_core::ConversationStore::new(&state_dir, &state_dir, 1000)?;
        anyhow::ensure!(
            store
                .live_owner(&id)?
                .is_some_and(|owner| store.owns_claim(&owner)),
            "this process does not own the session"
        );
        let share = Arc::new(SessionShare {
            id,
            wake: Box::new(wake),
        });
        Self::bind_scoped(user, agent, state_dir, port, Some(share)).await
    }

    async fn bind_scoped(
        user: &UserKey,
        agent: AgentKey,
        state_dir: PathBuf,
        port: u16,
        session: Option<Arc<SessionShare>>,
    ) -> anyhow::Result<Self> {
        let agent_pubkey = agent.verifying_key().to_bytes();
        let user_fp = user.fingerprint();
        let bus = bind_dock(user, agent, port, &state_dir).await?;
        let topic = Topic::new(user_fp, DOCK_TOPIC);
        // handle_requests_with_context gives us the VERIFIED caller principal
        // (the envelope signer), so the responder authorizes WHICH agent is
        // dialing against its own signed registry — complete mediation at the
        // resource owner, not merely on the (bypassable) dialer.
        let active = session.as_ref().map(Arc::downgrade);
        bus.handle_requests_with_context(topic, move |ctx: RequestContext, body| {
            let active = active.clone();
            let state_dir = state_dir.clone();
            let caller_agent_fp = ctx.caller_agent_fp.hex();
            async move {
                let request = serde_json::from_slice(&body).map_err(|e| e.to_string());
                let reply = serve_dock(state_dir, caller_agent_fp, request, active).await;
                Ok(serde_json::to_vec(&reply).unwrap_or_default())
            }
        });
        Ok(Self {
            bus,
            agent_pubkey,
            session,
        })
    }

    /// The raw agent pubkey a hub needs to build a [`PeerEndpoint`].
    #[must_use]
    pub fn agent_pubkey(&self) -> [u8; 32] {
        self.agent_pubkey
    }
    /// The bound UDP port.
    #[must_use]
    pub fn local_port(&self) -> u16 {
        self.bus.local_port()
    }
    /// This responder's agent fingerprint.
    #[must_use]
    pub fn agent_fingerprint(&self) -> Fingerprint {
        self.bus.agent_fingerprint()
    }
    /// Close the bus.
    ///
    /// # Errors
    /// Propagates a bus close failure.
    pub async fn close(self) -> anyhow::Result<()> {
        drop(self.session);
        Ok(self.bus.close().await?)
    }
}

/// Where a hub reaches a docked peer.
#[derive(Debug, Clone, Copy)]
pub enum DockPeer {
    /// Dial the peer's [`NewtDockService`] directly (K7, LAN).
    Direct(PeerEndpoint),
    /// Hand the request to the host with this agent fingerprint over the
    /// uplink it holds open to this hub (K8). The hub never dials it.
    Uplink(Fingerprint),
}

impl From<PeerEndpoint> for DockPeer {
    fn from(peer: PeerEndpoint) -> Self {
        Self::Direct(peer)
    }
}

/// Where a derived dock key reserves its envelope sequences, in `state_dir`:
/// a dock key is stable across restarts (K8.4), so a peer that outlives this
/// bus must admit its successor (agent-mesh#100). `None` off Unix, where
/// agent-mesh has no durable store; such a bus sequences in memory, and a peer
/// that outlives it drops its successor until it passes the old sequences.
pub(crate) fn dock_sequences(
    state_dir: &Path,
    agent: &AgentKey,
) -> Option<std::sync::Arc<dyn SequenceReservations>> {
    let path = state_dir.join(format!("dock-sequence-{}", agent.fingerprint().hex()));
    cfg!(unix).then(|| {
        std::sync::Arc::new(agent_mesh_bus::FileSequenceReservations::new(path))
            as std::sync::Arc<dyn SequenceReservations>
    })
}

/// The operator's revocation log, `revocation.json` beside `identity.pem` in
/// `state_dir`: a dock bus refuses every peer it revokes, and a log that does
/// not open refuses the bind (agent-mesh `RevocationGuard::open`, fail closed).
///
/// A state dir with neither the log nor the `Seen` record agent-mesh keeps
/// beside it gets a genesis log first, the way newt mints `identity.pem` on
/// first use. A `Seen` record without its log is a log that went missing, so
/// it is not recreated.
///
/// # Errors
/// The log cannot be created, or does not open: missing (but seen), garbled,
/// rolled back, or another user's.
pub(crate) fn dock_revocation(state_dir: &Path, user: &UserKey) -> anyhow::Result<RevocationGuard> {
    let log = state_dir.join("revocation.json");
    let open = || -> anyhow::Result<RevocationGuard> {
        if !log.try_exists()? && !log.with_extension("seen.json").try_exists()? {
            create_genesis(&log, user)?;
        }
        Ok(RevocationGuard::open(&log, user.fingerprint())?)
    };
    // One line with its cause: newt-web prints a failed bind with `{}`.
    open().map_err(|e| anyhow::anyhow!("open the revocation log {}: {e:#}", log.display()))
}

/// Publish a genesis log for `user` at `log` unless a file is already there,
/// so a start that loses the race to create it opens the winner's.
fn create_genesis(log: &Path, user: &UserKey) -> anyhow::Result<()> {
    let genesis = serde_json::to_vec_pretty(&RevocationLog::genesis(user)?)?;
    let dest = newt_core::atomic_fs::ResolvedPath::resolve(log)?;
    let staged = dest.stage_private(&genesis)?;
    let created = dest.durable_create(&staged);
    let _ = std::fs::remove_file(&staged);
    created.or_else(|e| match e.downcast_ref::<std::io::Error>() {
        Some(io) if io.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        _ => Err(e),
    })
}

/// Bind a dock bus on `port` (0 = ephemeral) under a derived dock key, its
/// sequences reserved in `state_dir` (`dock_sequences`) and its peers checked
/// against the revocation log there ([`dock_revocation`]).
async fn bind_dock(
    user: &UserKey,
    agent: AgentKey,
    port: u16,
    state_dir: &Path,
) -> anyhow::Result<Bus> {
    let revocation = dock_revocation(state_dir, user)?;
    Ok(match dock_sequences(state_dir, &agent) {
        Some(reserved) => {
            let opts = BusOptions::default();
            Bus::bind_with_reserving(user, agent, port, opts, reserved, revocation).await?
        }
        None => Bus::bind(user, agent, port, revocation).await?,
    })
}

/// The dock **dialer**: a hub-side bus that requests docks from peers.
pub struct DockClient {
    bus: Bus,
    /// This hub's dock key, recorded with each host it stages.
    hub_pubkey: [u8; 32],
    user_fp: Fingerprint,
    uplinks: std::sync::Arc<crate::uplink::UplinkHub>,
}

impl DockClient {
    /// Bind a hub-side dial bus (0 = ephemeral port), reserving its envelope
    /// sequences in `state_dir`, so hosts that outlive a hub restart still
    /// admit it (`dock_sequences`).
    ///
    /// # Errors
    /// Propagates a bus bind failure, an unreadable sequence reservation, or a
    /// revocation log in `state_dir` that does not open.
    pub async fn bind(
        user: &UserKey,
        agent: AgentKey,
        port: u16,
        state_dir: &Path,
    ) -> anyhow::Result<Self> {
        let user_fp = user.fingerprint();
        let hub_pubkey = agent.public_bytes();
        let bus = bind_dock(user, agent, port, state_dir).await?;
        let uplinks = std::sync::Arc::default();
        Ok(Self {
            bus,
            hub_pubkey,
            user_fp,
            uplinks,
        })
    }

    /// Accept uplinks from docked hosts (K8): hold each host's poll and hand
    /// it the requests addressed to [`DockPeer::Uplink`]. Opt-in, so a hub
    /// only serves uplinks when it means to.
    ///
    /// Only a **promoted** host is served: one approved in this hub's own
    /// signed dock registry in `state_dir` (K8.5). Any other host is staged
    /// there for `newt dock approve --staged` on the hub's terminal and gets
    /// no request; the registry is re-read on every poll, so a revoked host
    /// loses its uplink at its next poll. A served host still authorizes every
    /// request against its own registry (K8.2).
    pub fn serve_uplinks(&self, state_dir: PathBuf) {
        let hub_pubkey = self.hub_pubkey;
        self.serve_uplinks_with(move |host, step| admit_host(&state_dir, host, step, &hub_pubkey));
    }

    fn serve_uplinks_with(
        &self,
        admit: impl Fn(&crate::uplink::Hello, Option<PairingStep>) -> crate::uplink::Admit
            + Send
            + Sync
            + 'static,
    ) {
        crate::uplink::serve(&self.bus, self.user_fp, self.uplinks.clone(), admit);
    }

    /// Serve every uplink without consulting a registry, for tests of the
    /// carrier itself.
    #[cfg(test)]
    pub(crate) fn serve_all_uplinks(&self) {
        self.serve_uplinks_with(|_, _| crate::uplink::Admit {
            promoted: true,
            pairing: None,
            paired: None,
        });
    }

    /// The promoted hosts holding a live uplink to this hub, as each last
    /// introduced itself: its dock key, and its instance name (display only).
    #[must_use]
    pub fn uplinked_hosts(&self) -> Vec<crate::uplink::Hello> {
        self.uplinks.live_hosts()
    }

    /// The hub state behind [`Self::serve_uplinks`].
    #[cfg(test)]
    pub(crate) fn uplinks(&self) -> &crate::uplink::UplinkHub {
        &self.uplinks
    }

    /// The bound UDP port hosts uplink to.
    #[must_use]
    pub fn local_port(&self) -> u16 {
        self.bus.local_port()
    }

    async fn request(
        &self,
        peer: impl Into<DockPeer>,
        req: &DockRequest,
    ) -> Result<DockReply, DockError> {
        match peer.into() {
            DockPeer::Direct(peer) => {
                let topic = Topic::new(self.user_fp, DOCK_TOPIC);
                let body = serde_json::to_vec(req)?;
                // The bus's reply timer starts after sending. Bound the
                // entire dial too, including an offline peer's QUIC handshake.
                let reply = tokio::time::timeout(
                    DOCK_TIMEOUT,
                    self.bus.request_direct(peer, &topic, body, DOCK_TIMEOUT),
                )
                .await
                .map_err(|_| {
                    DockError::Timeout(format!("no reply from the server in {DOCK_TIMEOUT:?}"))
                })??;
                Ok(serde_json::from_slice(&reply)?)
            }
            DockPeer::Uplink(host) => self.uplinks.request(host, req.clone()).await,
        }
    }

    /// List a peer's sessions.
    ///
    /// # Errors
    /// Bus/transport failure, or a non-`Sessions` reply.
    pub async fn list_sessions(
        &self,
        peer: impl Into<DockPeer>,
    ) -> Result<Vec<DockSessionInfo>, DockError> {
        match self.request(peer, &DockRequest::ListSessions).await? {
            DockReply::Sessions(s) => Ok(s),
            other => Err(DockError::unexpected(other)),
        }
    }

    /// Mirror a peer session's transcript.
    ///
    /// # Errors
    /// Bus/transport failure, `NotFound`, or an unexpected reply.
    pub async fn transcript(
        &self,
        peer: impl Into<DockPeer>,
        conv: &str,
    ) -> Result<DockTranscript, DockError> {
        match self
            .request(peer, &DockRequest::Transcript { conv: conv.into() })
            .await?
        {
            DockReply::Transcript(t) => Ok(t),
            other => Err(DockError::unexpected(other)),
        }
    }

    /// Enqueue a prompt into a peer session (D2 — the peer runs it).
    ///
    /// # Errors
    /// Bus/transport failure, `NotFound`, or an unexpected reply.
    pub async fn inject(
        &self,
        peer: impl Into<DockPeer>,
        conv: &str,
        text: &str,
    ) -> Result<(), DockError> {
        match self
            .request(
                peer,
                &DockRequest::Inject {
                    conv: conv.into(),
                    text: text.into(),
                },
            )
            .await?
        {
            DockReply::Injected => Ok(()),
            other => Err(DockError::unexpected(other)),
        }
    }

    /// Release every held uplink poll, then close the dial bus.
    ///
    /// # Errors
    /// Propagates a bus close failure.
    pub async fn close(self) -> anyhow::Result<()> {
        self.uplinks.close();
        Ok(self.bus.close().await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_mesh_core::{AgentMetadata, Caveats, RevocationEntry};
    use std::net::{IpAddr, Ipv4Addr};

    fn agent(user: &UserKey, role: &str, caps: Vec<String>) -> AgentKey {
        AgentKey::issue(
            user,
            AgentMetadata {
                role: role.into(),
                host: "test".into(),
                capabilities: caps,
                issued_at: "2026-08-11T00:00:00Z".into(),
                expires_at: None,
                caveats: Caveats::top(),
            },
        )
    }

    fn loopback(pubkey: [u8; 32], port: u16) -> PeerEndpoint {
        PeerEndpoint::from_parts(pubkey, IpAddr::V4(Ipv4Addr::LOCALHOST), port)
    }

    /// Seed `state_dir`'s registry so the responder approves `caller_pubkey` at
    /// `scope` — the responder-side half of a dock (the peer approving a hub
    /// agent). Signs with the operator `user`, whose identity is written so the
    /// responder's `load_docks_with_identity` can verify.
    fn approve_caller(
        user: &UserKey,
        state_dir: &Path,
        caller_pubkey: &[u8; 32],
        scope: DockScope,
    ) {
        approve_caller_under(user, state_dir, caller_pubkey, scope, "tx");
    }

    /// Approve `caller_pubkey` under the pairing transcript `transcript_id`.
    fn approve_caller_under(
        user: &UserKey,
        state_dir: &Path,
        caller_pubkey: &[u8; 32],
        scope: DockScope,
        transcript_id: &str,
    ) {
        let config = state_dir.join("config.toml");
        let identity = state_dir.join("identity.pem");
        if !identity.exists() {
            user.save(&identity).unwrap();
        }
        let fp = newt_core::dock_registry::agent_fingerprint_of_pubkey(caller_pubkey);
        let hex: String = caller_pubkey.iter().map(|b| format!("{b:02x}")).collect();
        // Path-only signer: loads the key from identity.pem INTERNALLY, so no
        // UserKey type crosses the newt-mesh (path agent-mesh) / newt-core
        // (registry agent-mesh) seam.
        newt_core::dock_registry::approve_dock_with_identity(
            &config,
            &identity,
            &fp,
            "hub",
            &hex,
            scope,
            transcript_id,
        )
        .unwrap();
    }

    /// K8-b: a dock approval survives a restart. The approval pins the hub's
    /// fingerprint; a restarted hub re-derives the same key, so the responder
    /// still authorizes it. Negative control: a per-process random key (what
    /// `mint_agent` issued before K8-b) is refused under the same registry.
    #[test]
    fn a_dock_approval_survives_a_restart_of_the_derived_hub() {
        let user = UserKey::generate();
        let dir = tempfile::tempdir().unwrap();
        let hub = dock_agent(&user, DockRole::Hub, "home-hub");
        approve_caller(&user, dir.path(), &hub.public_bytes(), DockScope::Mirror);
        drop(hub); // the hub process exits

        let restarted = dock_agent(&user, DockRole::Hub, "home-hub");
        let fp = restarted.fingerprint().hex();
        assert_eq!(
            authorize_caller(dir.path(), &fp).ok(),
            Some(Some(DockScope::Mirror)),
            "the re-derived hub is still the approved hub"
        );

        let random = agent(&user, "hub", Vec::new());
        assert!(
            authorize_caller(dir.path(), &random.fingerprint().hex()).is_err(),
            "a per-process key is a stranger to the registry"
        );
    }

    /// Two installations of one operator derive distinct identities, and each
    /// end of one installation is distinct from the other.
    #[test]
    fn dock_identities_are_distinct_per_instance_and_role() {
        let user = UserKey::generate();
        let fp = |role, instance| dock_agent(&user, role, instance).fingerprint();
        assert_eq!(fp(DockRole::Host, "nuc1"), fp(DockRole::Host, "nuc1"));
        assert_ne!(fp(DockRole::Host, "nuc1"), fp(DockRole::Host, "nuc2"));
        assert_ne!(fp(DockRole::Hub, "nuc1"), fp(DockRole::Host, "nuc1"));
        let host = dock_agent(&user, DockRole::Host, "nuc1");
        assert_eq!(host.cert().metadata.capabilities, vec![DOCK_CAPABILITY_TAG]);
        host.cert()
            .verify()
            .expect("a derived dock key is a normal user-rooted cert");
    }

    #[test]
    fn session_keys_follow_the_conversation_without_advertising_its_id() {
        let dir = tempfile::tempdir().unwrap();
        let user = UserKey::generate();
        user.save(&dir.path().join("identity.pem")).unwrap();
        let key = |id: &str, role| session_identity(dir.path(), role, id).unwrap().1;
        let host = key("first", DockRole::Host);
        assert_eq!(
            host.public_bytes(),
            key("first", DockRole::Host).public_bytes()
        );
        assert_ne!(
            host.public_bytes(),
            key("second", DockRole::Host).public_bytes()
        );
        assert_ne!(
            host.public_bytes(),
            key("first", DockRole::Hub).public_bytes()
        );
        assert_eq!(
            host.cert().metadata.host,
            dock_instance(dir.path()).unwrap()
        );
    }

    #[test]
    fn session_client_checks_the_exact_peer_and_current_local_scope() {
        let dir = tempfile::tempdir().unwrap();
        let user = UserKey::generate();
        let host = dock_agent(&user, DockRole::Host, "test").public_bytes();
        let peer = loopback(host, 7000);
        assert!(server_scope(dir.path(), &peer).is_err());
        approve_caller(&user, dir.path(), &host, DockScope::Mirror);
        assert!(!server_scope(dir.path(), &peer).unwrap().allows_inject());
        assert!(server_scope(dir.path(), &loopback([0; 32], 7000)).is_err());
        std::fs::write(dir.path().join(DOCK_DISABLED_MARKER), "").unwrap();
        assert!(server_scope(dir.path(), &peer).is_err());
    }

    /// The instance name is created once, then read back; an operator-written
    /// name wins; an empty file is treated as absent.
    #[test]
    fn dock_instance_is_created_once_and_operator_overridable() {
        let dir = tempfile::tempdir().unwrap();
        let first = dock_instance(dir.path()).unwrap();
        assert!(!first.is_empty());
        assert_eq!(
            dock_instance(dir.path()).unwrap(),
            first,
            "stable once created"
        );

        std::fs::write(dir.path().join(DOCK_INSTANCE_FILE), "nuc1\n").unwrap();
        assert_eq!(dock_instance(dir.path()).unwrap(), "nuc1");

        std::fs::write(dir.path().join(DOCK_INSTANCE_FILE), "  \n").unwrap();
        let empty = dock_instance(dir.path()).unwrap_err();
        assert_eq!(
            empty.kind(),
            std::io::ErrorKind::InvalidData,
            "refused, not regenerated"
        );
    }

    /// Concurrent first starts must agree: every caller returns the one name
    /// that ended up on disk, and no candidate file is left behind.
    #[test]
    fn concurrent_first_starts_agree_on_one_dock_instance() {
        let dir = tempfile::tempdir().unwrap();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(16));
        let names: Vec<String> = (0..16)
            .map(|_| {
                let (dir, barrier) = (dir.path().to_path_buf(), barrier.clone());
                std::thread::spawn(move || {
                    barrier.wait();
                    dock_instance(&dir).unwrap()
                })
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|t| t.join().unwrap())
            .collect();
        let persisted = std::fs::read_to_string(dir.path().join(DOCK_INSTANCE_FILE)).unwrap();
        assert!(
            names.iter().all(|n| n == persisted.trim()),
            "{names:?} vs {persisted:?}"
        );
        assert_eq!(
            std::fs::read_dir(dir.path()).unwrap().count(),
            1,
            "candidates cleaned up"
        );
    }

    /// Pure dock-request handling against a seeded store — the DETERMINISTIC
    /// per-PR gate (no bus, no network), the twin of `service.rs`'s
    /// `handle_inference_*` unit tests. Grounds the protocol logic; the live
    /// transport is grounded by the ignored loopback-QUIC test below.
    use newt_core::dock_registry::DockScope;
    const MI: Authz = Some(DockScope::MirrorInject);

    fn handle_dock(state_dir: &Path, authz: Authz, request: DockRequest) -> DockReply {
        handle_scoped(state_dir, "caller", authz, request, None)
    }

    #[test]
    fn a_hub_promotes_only_a_host_its_registry_approves_and_stages_the_rest() {
        let user = UserKey::generate();
        let dir = tempfile::tempdir().unwrap();
        let host = dock_agent(&user, DockRole::Host, "nuc1");
        let hello = crate::uplink::Hello {
            pubkey: host.public_bytes(),
            instance: "nuc1".into(),
        };
        let config = dir.path().join("config.toml");
        let staged =
            || newt_core::dock_registry::staged_hosts(&config, std::time::SystemTime::now());

        use crate::uplink::Admit;
        use newt_core::dock_registry::{pairing_commitment, PairingReply};
        let admit = |step| admit_host(dir.path(), &hello, step, &[9; 32]);
        let commit = |nonce| {
            Some(PairingStep::Commit(pairing_commitment(
                &[9; 32],
                &hello.pubkey,
                &nonce,
            )))
        };
        assert_eq!(admit(None), Admit::default(), "unapproved");
        assert_eq!(staged().len(), 1, "an unapproved host is staged");
        assert!(matches!(
            admit(commit([5; 16])),
            Admit {
                promoted: false,
                pairing: Some(PairingReply::Nonce(_)),
                paired: None,
            }
        ));
        let paired = admit(Some(PairingStep::Reveal([5; 16])));
        let held = staged()[0].pairing().expect("the hub holds the pairing");
        assert_eq!(
            paired,
            Admit {
                promoted: false,
                pairing: Some(PairingReply::Paired),
                paired: Some(held.transcript_id.clone()),
            }
        );

        newt_core::dock_registry::unstage_host(&config, &staged()[0].peer_agent_fingerprint)
            .unwrap();
        approve_caller_under(
            &user,
            dir.path(),
            &hello.pubkey,
            DockScope::Mirror,
            &held.transcript_id,
        );
        let promoted = Admit {
            promoted: true,
            pairing: None,
            paired: Some(held.transcript_id.clone()),
        };
        assert_eq!(admit(None), promoted, "approved under the pairing");
        assert!(staged().is_empty(), "a promoted host is not restaged");

        // A promoted host that no longer approves this hub pairs again (#2616).
        assert!(matches!(
            admit(commit([6; 16])),
            Admit {
                promoted: true,
                pairing: Some(PairingReply::Nonce(_)),
                ..
            }
        ));
        let repaired = admit(Some(PairingStep::Reveal([6; 16])));
        let fresh = staged()[0].pairing().unwrap();
        assert_ne!(fresh.transcript_id, held.transcript_id);
        assert_eq!(
            repaired,
            Admit {
                promoted: true,
                pairing: Some(PairingReply::Paired),
                paired: Some(fresh.transcript_id),
            },
            "the pairing under way outranks the approval's"
        );
    }

    fn publish_test_offer(store: &newt_core::ConversationStore, conv: &str) -> String {
        use newt_core::{Action, Audience, OfferDanger, Question};
        use newt_policy::PermissionAction;
        let definition = newt_core::interaction_adapter::question_to_definition(&Question {
            markdown: "private-request".into(),
            actions: vec![
                Action::new(PermissionAction::AllowOnce, "a", "allow once"),
                Action::new(PermissionAction::Deny, "d", "deny"),
            ],
            note: None,
        })
        .unwrap();
        store
            .publish_interaction_offer(conv, &definition, OfferDanger::High, &[Audience::Terminal])
            .unwrap()
    }

    /// #2611 C4. Recent history stays bounded, but new conversations
    /// must never push a waiting decision out of the hub's attention view.
    #[test]
    fn older_pending_offers_outlive_the_recent_session_window() {
        let root = tempfile::tempdir().unwrap();
        let store =
            newt_core::ConversationStore::new(root.path(), root.path(), SESSION_LIMIT + 1).unwrap();
        let older = store.create("waiting", None).unwrap();
        let id = publish_test_offer(&store, &older);
        for _ in 0..SESSION_LIMIT {
            store.create("recent", None).unwrap();
        }

        let read = |req| handle_dock(root.path(), Some(DockScope::Mirror), req);
        let DockReply::Sessions(sessions) = read(DockRequest::ListSessions) else {
            panic!("expected the legacy session window");
        };
        assert_eq!(sessions.len(), SESSION_LIMIT);
        assert!(sessions.iter().all(|s| s.id != older));

        let DockReply::Attention(offers) = read(DockRequest::Attention) else {
            panic!("expected offer references");
        };
        assert_eq!(offers.get(&older), Some(&Some(id.clone())));
        assert!(sessions.iter().all(|s| offers.get(&s.id) == Some(&None)));
        let DockReply::Evidence(record) = read(DockRequest::Evidence {
            conv: older.clone(),
        }) else {
            panic!("expected the older session's evidence");
        };
        assert_eq!(record.pending.as_ref(), Some(&id));

        assert!(store.cancel_interaction_offer(&older, &id).unwrap());
        let DockReply::Attention(offers) = read(DockRequest::Attention) else {
            panic!("expected current attention after cancellation");
        };
        assert!(!offers.contains_key(&older));
        assert_eq!(offers.len(), SESSION_LIMIT);
    }

    /// #2611. A mirror sees the pending offer id and tool evidence, never
    /// the private argument value, action definition or a submission handle.
    #[test]
    fn mirror_reads_offer_and_tool_references_without_consuming_them() {
        use newt_core::{ConversationStore, ToolEvent};
        let root = tempfile::tempdir().unwrap();
        let store = ConversationStore::new(root.path(), root.path(), 20).unwrap();
        let conv = store.create("review", None).unwrap();
        let event = ToolEvent::from_call(
            "read_file",
            &serde_json::json!({"path":"private-argument"}),
            true,
            None,
        );
        store
            .append_turn_full(&conv, "review", "done", &[event], &[], &[], None, None)
            .unwrap();
        let id = publish_test_offer(&store, &conv);
        let (_, ids, _) = ConversationStore::observe_session(root.path(), &conv)
            .unwrap()
            .unwrap();
        let read = |req| handle_dock(root.path(), Some(DockScope::Mirror), req);
        let DockReply::Attention(offers) = read(DockRequest::Attention) else {
            panic!("the roster needs offer references");
        };
        assert_eq!(offers.get(&conv), Some(&Some(id.clone())));
        let response = read(DockRequest::Evidence { conv: conv.clone() });
        let wire = serde_json::to_string(&response).unwrap();
        assert!(!wire.contains("private-argument") && !wire.contains("private-request"));
        let DockReply::Evidence(evidence) = serde_json::from_str(&wire).unwrap() else {
            panic!("the why panel needs evidence");
        };
        assert_eq!(evidence.pending.as_ref(), Some(&id));
        assert_eq!(evidence.turns.len(), 1);
        assert_eq!(evidence.turns[0].id, ids[0]);
        assert_eq!(evidence.turns[0].events[0].tool, "read_file");
        assert_eq!(
            store
                .pending_interaction_offer(&conv)
                .unwrap()
                .unwrap()
                .instance_id,
            id
        );
        assert!(store.cancel_interaction_offer(&conv, &id).unwrap());
        let DockReply::Attention(offers) = read(DockRequest::Attention) else {
            panic!()
        };
        assert_eq!(offers.get(&conv), Some(&None));
        assert!(matches!(
            read(DockRequest::Evidence {
                conv: "missing".into()
            }),
            DockReply::NotFound
        ));
    }

    #[test]
    fn session_dock_only_shares_the_selected_conversation() {
        let dir = tempfile::tempdir().unwrap();
        let store = newt_core::ConversationStore::new(dir.path(), dir.path(), 100).unwrap();
        let shared = store.create("Shared", None).unwrap();
        store.claim(&shared).unwrap();
        let other = store.create("Private", None).unwrap();
        store.append_turn(&other, "not shared", "secret").unwrap();
        let handle = |request| handle_scoped(dir.path(), "caller", MI, request, Some(&shared));
        let DockReply::Sessions(list) = handle(DockRequest::ListSessions) else {
            panic!("expected the selected session");
        };
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, shared);
        for request in [
            DockRequest::Transcript {
                conv: shared[..6].into(),
            },
            DockRequest::Transcript {
                conv: other.clone(),
            },
            DockRequest::Evidence {
                conv: other.clone(),
            },
            DockRequest::Inject {
                conv: other.clone(),
                text: "no".into(),
            },
        ] {
            assert!(matches!(handle(request), DockReply::NotFound));
        }
        assert!(store.take_injected_prompt(&other).unwrap().is_none());
        let DockReply::Attention(map) = handle(DockRequest::Attention) else {
            panic!("expected the selected session's attention");
        };
        assert!(!map.contains_key(&other));
        store.release(&shared).unwrap();
        assert!(matches!(
            handle(DockRequest::ListSessions),
            DockReply::NotFound
        ));
    }

    #[test]
    fn handle_dock_lists_mirrors_and_injects() {
        let dir = tempfile::tempdir().unwrap();
        let store = newt_core::ConversationStore::new(dir.path(), dir.path(), 100).unwrap();
        let conv = store.create("a session", None).unwrap();
        store.append_turn(&conv, "q", "answer text").unwrap();

        match handle_dock(dir.path(), MI, DockRequest::ListSessions) {
            DockReply::Sessions(s) => {
                assert!(s.iter().any(|x| x.title == "a session"));
            }
            other => panic!("expected Sessions, got {other:?}"),
        }
        match handle_dock(
            dir.path(),
            MI,
            DockRequest::Transcript { conv: conv.clone() },
        ) {
            DockReply::Transcript(t) => {
                assert!(t.turns.iter().any(|x| x.assistant == "answer text"));
            }
            other => panic!("expected Transcript, got {other:?}"),
        }
        match handle_dock(
            dir.path(),
            MI,
            DockRequest::Inject {
                conv: conv.clone(),
                text: "INJ".into(),
            },
        ) {
            DockReply::Injected => {}
            other => panic!("expected Injected, got {other:?}"),
        }
        // D2: the inject landed in the peer's own inbox.
        assert_eq!(
            store.take_injected_prompt(&conv).unwrap().map(|p| p.body),
            Some("INJ".to_string())
        );
        // Unknown conversation → NotFound, never a panic.
        assert!(matches!(
            handle_dock(
                dir.path(),
                MI,
                DockRequest::Transcript {
                    conv: "nope".into()
                }
            ),
            DockReply::NotFound
        ));
    }

    #[test]
    fn a_mirror_scope_caller_can_read_but_never_inject() {
        let dir = tempfile::tempdir().unwrap();
        let store = newt_core::ConversationStore::new(dir.path(), dir.path(), 100).unwrap();
        let conv = store.create("a session", None).unwrap();
        store.append_turn(&conv, "q", "answer text").unwrap();

        let mirror: Authz = Some(DockScope::Mirror);
        // Reads are permitted.
        assert!(matches!(
            handle_dock(dir.path(), mirror, DockRequest::ListSessions),
            DockReply::Sessions(_)
        ));
        assert!(matches!(
            handle_dock(
                dir.path(),
                mirror,
                DockRequest::Transcript { conv: conv.clone() }
            ),
            DockReply::Transcript(_)
        ));
        // Inject is refused BEFORE the store is touched.
        match handle_dock(
            dir.path(),
            mirror,
            DockRequest::Inject {
                conv: conv.clone(),
                text: "SHOULD_NOT_LAND".into(),
            },
        ) {
            DockReply::Error(msg) => assert!(msg.contains("does not permit")),
            other => panic!("a mirror dock must refuse inject, got {other:?}"),
        }
        assert!(
            store.take_injected_prompt(&conv).unwrap().is_none(),
            "the refused inject must never reach the inbox"
        );
    }

    /// Review of #3928: the shared session's whole authorization path without a
    /// bus, so it runs on every PR. The live test below grounds the transport.
    #[tokio::test]
    async fn a_shared_session_authorizes_every_request_against_its_own_registry() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let user = UserKey::generate();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let store = newt_core::ConversationStore::new(root, root, 100).unwrap();
        let conv = store.create("Shared", None).unwrap();
        store.claim(&conv).unwrap();
        let key = [0x44u8; 32];
        let fp = newt_core::dock_registry::agent_fingerprint_of_pubkey(&key);
        let wakes = Arc::new(AtomicUsize::new(0));
        let count = wakes.clone();
        let share = Arc::new(SessionShare {
            id: conv.clone(),
            wake: Box::new(move || {
                count.fetch_add(1, Ordering::SeqCst);
            }),
        });
        let ask = |request| {
            let weak = Some(Arc::downgrade(&share));
            serve_dock(root.to_path_buf(), fp.clone(), Ok(request), weak)
        };
        let send = |text: String| {
            ask(DockRequest::Inject {
                conv: conv.clone(),
                text,
            })
        };
        let refused = |reply| matches!(DockError::unexpected(reply), DockError::Refused(_));

        assert!(refused(ask(DockRequest::ListSessions).await), "unapproved");
        approve_caller(&user, root, &key, DockScope::Mirror);
        assert!(matches!(
            ask(DockRequest::ListSessions).await,
            DockReply::Sessions(_)
        ));
        assert!(refused(send("no".into()).await), "read only");
        assert_eq!(wakes.load(Ordering::SeqCst), 0);

        approve_caller(&user, root, &key, DockScope::MirrorInject);
        assert!(refused(send("x".repeat(PROMPT_LIMIT_BYTES + 1)).await));
        for _ in 0..newt_core::DOCK_PENDING_LIMIT {
            assert!(matches!(send("go".into()).await, DockReply::Injected));
        }
        assert!(refused(send("one too many".into()).await), "capped");
        assert_eq!(wakes.load(Ordering::SeqCst), newt_core::DOCK_PENDING_LIMIT);
        let queued = store.take_injected_prompt(&conv).unwrap().unwrap();
        assert_eq!(
            queued.dock,
            Some(newt_core::DockSender {
                share: true,
                agent_fp: Some(fp.clone()),
            })
        );

        newt_core::dock_registry::revoke_dock_with_identity(
            &root.join("config.toml"),
            &root.join("identity.pem"),
            &fp,
        )
        .unwrap();
        assert!(refused(ask(DockRequest::ListSessions).await), "revoked");
        approve_caller(&user, root, &key, DockScope::MirrorInject);
        let ended = Some(Arc::downgrade(&share));
        drop(share);
        let reply = serve_dock(root.to_path_buf(), fp, Ok(DockRequest::ListSessions), ended);
        assert!(matches!(reply.await, DockReply::NotFound), "share ended");
    }

    #[test]
    fn a_revoked_caller_is_denied_on_the_next_request_linearization() {
        // Approve a caller, confirm it authorizes, then revoke and confirm the
        // very next authorize_caller (which re-reads the registry) denies — the
        // revocation linearization the responder relies on.
        let user = UserKey::generate();
        let dir = tempfile::tempdir().unwrap();
        let caller_pubkey = [0x5au8; 32];
        approve_caller(&user, dir.path(), &caller_pubkey, DockScope::MirrorInject);
        let fp = newt_core::dock_registry::agent_fingerprint_of_pubkey(&caller_pubkey);

        assert!(
            matches!(authorize_caller(dir.path(), &fp), Ok(Some(_))),
            "the approved caller must authorize"
        );

        // Revoke (via the path-only identity signer) and re-check.
        let identity = dir.path().join("identity.pem");
        newt_core::dock_registry::revoke_dock_with_identity(
            &dir.path().join("config.toml"),
            &identity,
            &fp,
        )
        .unwrap();
        assert!(
            matches!(authorize_caller(dir.path(), &fp), Err(DockReply::Error(_))),
            "a revoked caller must be denied on the next request"
        );
    }

    #[test]
    fn an_unapproved_caller_is_refused_before_any_disclosure() {
        // authorize_caller with enforcement ON (no opt-out) and an empty
        // registry: the caller is not approved, so it is denied. Uses a distinct
        // env-free path — the registry simply has no matching record.
        let dir = tempfile::tempdir().unwrap();
        // No identity/registry seeded → nothing is approved → deny.
        let denied = authorize_caller(dir.path(), "deadbeefdeadbeef");
        assert!(
            matches!(denied, Err(DockReply::Error(ref m)) if m.contains("not an approved dock")),
            "an unapproved caller must be refused: {denied:?}"
        );
    }

    /// The dock-grant audience theorem's TRANSPORT half (see
    /// `docs/decisions/newt_web_docking.md`, "Dock grant audience"): NO dock
    /// request writes the approved registry. A remote caller cannot cause a grant
    /// to appear in — or change in — a responder's `docks.d`; the only writers are
    /// the local, root-key-gated `newt dock approve/revoke` CLI. This is why
    /// "possession in the protected registry is the audience" holds: there is no
    /// mesh-reachable path that mutates the registry, so a grant can only be placed
    /// by an operator with local filesystem authority (who also holds the
    /// co-located root key). Runs the full authorize + handle path for
    /// list/transcript/inject — including a real inject side effect — and asserts
    /// `docks.d/peers.toml` is byte-identical before and after.
    #[test]
    fn no_dock_request_mutates_the_approved_registry() {
        let user = UserKey::generate();
        let dir = tempfile::tempdir().unwrap();
        let store = newt_core::ConversationStore::new(dir.path(), dir.path(), 100).unwrap();
        let conv = store.create("s", None).unwrap();
        store.append_turn(&conv, "q", "a").unwrap();

        let caller_pubkey = [0x33u8; 32];
        approve_caller(&user, dir.path(), &caller_pubkey, DockScope::MirrorInject);
        let fp = newt_core::dock_registry::agent_fingerprint_of_pubkey(&caller_pubkey);
        let registry_path = dir.path().join("ocap/docks.d/peers.toml");
        let before = std::fs::read(&registry_path).expect("registry seeded");

        for req in [
            DockRequest::ListSessions,
            DockRequest::Attention,
            DockRequest::Evidence { conv: conv.clone() },
            DockRequest::Transcript { conv: conv.clone() },
            DockRequest::Inject {
                conv: conv.clone(),
                text: "AUDIENCE_PROBE".into(),
            },
        ] {
            let authz = authorize_caller(dir.path(), &fp).expect("approved caller authorizes");
            let _ = handle_dock(dir.path(), authz, req);
        }

        // The inject really landed in the peer's own store inbox (D2) — so the
        // side effect ran for real, and STILL the registry is untouched.
        assert_eq!(
            store.take_injected_prompt(&conv).unwrap().map(|p| p.body),
            Some("AUDIENCE_PROBE".to_string()),
            "the inject must have actually executed against the store"
        );
        let after = std::fs::read(&registry_path).unwrap();
        assert_eq!(
            before, after,
            "no dock request may write the approved registry (the audience is the local registry)"
        );
    }

    /// The operator's kill-switch (requirement 7) must fail-closed over the
    /// MESH, not only over HTTP: with the `dock-exposure-disabled` marker in the
    /// state dir, every dock request is refused, so a forcible undock is complete
    /// across transports. Grounds the drive harness's "forcibly undocked" mesh
    /// assertion at the per-PR tier.
    #[test]
    fn a_disabled_marker_refuses_every_dock_request_over_the_mesh() {
        let dir = tempfile::tempdir().unwrap();
        let store = newt_core::ConversationStore::new(dir.path(), dir.path(), 100).unwrap();
        let conv = store.create("a session", None).unwrap();
        store.append_turn(&conv, "q", "answer text").unwrap();

        // Without the marker the peer lists its session (unenforced authz here —
        // the kill-switch is orthogonal to the approved-dock gate).
        assert!(matches!(
            handle_dock(dir.path(), None, DockRequest::ListSessions),
            DockReply::Sessions(_)
        ));

        // The operator flips the kill-switch.
        std::fs::write(dir.path().join("dock-exposure-disabled"), b"").unwrap();

        for req in [
            DockRequest::ListSessions,
            DockRequest::Attention,
            DockRequest::Evidence { conv: conv.clone() },
            DockRequest::Transcript { conv: conv.clone() },
            DockRequest::Inject {
                conv: conv.clone(),
                text: "INJ".into(),
            },
        ] {
            match handle_dock(dir.path(), None, req) {
                DockReply::Error(msg) => assert!(msg.contains("disabled")),
                other => panic!("disabled dock must refuse with Error, got {other:?}"),
            }
        }

        // The refused inject never reached the peer's inbox.
        assert!(store.take_injected_prompt(&conv).unwrap().is_none());
    }

    /// Ground the scoped dispatcher in a real QUIC exchange. A denied
    /// prompt must not wake the editor. A stopped server must release an
    /// interactive client even when the transport is still dialing.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "live transport — nightly/full mesh-integration tier only"]
    async fn session_dock_wakes_only_its_tab_and_bounds_a_disconnected_dial() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let user = UserKey::generate();
        user.save(&root.join("identity.pem")).unwrap();
        let store = newt_core::ConversationStore::new(root, root, 100).unwrap();
        let id = store.create("Shared", None).unwrap();
        store.claim(&id).unwrap();
        let other = store.create("Private", None).unwrap();
        let (_, host) = session_identity(root, DockRole::Host, &id).unwrap();
        let (_, hub) = session_identity(root, DockRole::Hub, "terminal").unwrap();
        let caller = hub.public_bytes();
        let (tx, mut wake) = tokio::sync::mpsc::unbounded_channel();
        let server =
            NewtDockService::bind_session(&user, host, root.to_owned(), 0, id.clone(), move || {
                tx.send(()).unwrap();
            })
            .await
            .unwrap();
        let peer = loopback(server.agent_pubkey(), server.local_port());
        let client = DockClient::bind(&user, hub, 0, root).await.unwrap();
        assert!(matches!(
            client.list_sessions(peer).await,
            Err(DockError::Refused(_))
        ));
        approve_caller(&user, root, &caller, DockScope::Mirror);
        let listed = client.list_sessions(peer).await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, id);
        assert!(matches!(
            client.inject(peer, &id, "no").await,
            Err(DockError::Refused(_))
        ));
        approve_caller(&user, root, &caller, DockScope::MirrorInject);
        assert!(matches!(
            client.inject(peer, &other, "no").await,
            Err(DockError::NotFound)
        ));
        assert!(wake.try_recv().is_err());
        client.inject(peer, &id, "hello").await.unwrap();
        wake.try_recv().unwrap();
        assert!(wake.try_recv().is_err());
        assert_eq!(
            store.take_injected_prompt(&id).unwrap().unwrap().body,
            "hello"
        );
        assert!(store.take_injected_prompt(&other).unwrap().is_none());
        server.close().await.unwrap();
        let result = tokio::time::timeout(
            DOCK_TIMEOUT + Duration::from_secs(2),
            client.list_sessions(peer),
        )
        .await;
        client.close().await.unwrap();
        assert!(result
            .expect("a stopped server blocked the terminal past the deadline")
            .is_err());
    }

    /// The full dock lifecycle over a REAL loopback bus (real envelopes,
    /// handshake, QUIC): list, mirror, and inject — the last one landing in the
    /// peer's own store inbox (D2). Same operator, so the handshake auto-teams.
    /// Ignored per the repo's live-transport convention (see
    /// `conversation_contract.rs`) — runs in the nightly / `--include-ignored`
    /// tier of `mesh-integration.yml`, not the per-PR gate.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "live transport — nightly/full mesh-integration tier only"]
    async fn dock_lifecycle_over_loopback_mesh() {
        let user = UserKey::generate();

        // Seed the peer's store with one conversation + a turn.
        let dir = tempfile::tempdir().unwrap();
        let store = newt_core::ConversationStore::new(dir.path(), dir.path(), 100).unwrap();
        let conv = store.create("mesh session", None).unwrap();
        store
            .append_turn(&conv, "q1", "STUB_REPLY from the peer")
            .unwrap();
        store.claim(&conv).unwrap(); // become the live owner → `live: true` over the dock

        let svc = NewtDockService::bind(
            &user,
            agent(&user, "peer", vec![DOCK_CAPABILITY_TAG.into()]),
            dir.path().to_path_buf(),
            0,
        )
        .await
        .unwrap();

        // The responder is fail-closed: seed its OWN registry to approve the hub
        // agent (mirror+inject) so the authorized caller succeeds. Same operator
        // is not enough — the peer must have approved this specific agent.
        let hub_agent = agent(&user, "hub", vec!["hub".into()]);
        let hub_pubkey = hub_agent.verifying_key().to_bytes();
        approve_caller(&user, dir.path(), &hub_pubkey, DockScope::MirrorInject);
        let client = DockClient::bind(&user, hub_agent, 0, dir.path())
            .await
            .unwrap();
        let pubkey = svc.agent_pubkey();
        let port = svc.local_port();

        // LIST over the mesh.
        let sessions = client.list_sessions(loopback(pubkey, port)).await.unwrap();
        assert!(
            sessions.iter().any(|s| s.title == "mesh session" && s.live),
            "peer session should be listed and live: {sessions:?}"
        );

        // MIRROR the transcript over the mesh.
        let t = client
            .transcript(loopback(pubkey, port), &conv)
            .await
            .unwrap();
        assert!(
            t.turns
                .iter()
                .any(|turn| turn.assistant.contains("STUB_REPLY")),
            "transcript should carry the peer's turn"
        );

        // INJECT over the mesh → the peer's own store inbox (D2).
        client
            .inject(loopback(pubkey, port), &conv, "MESH_INJECT run the lints")
            .await
            .unwrap();
        let injected = store.take_injected_prompt(&conv).unwrap();
        assert_eq!(
            injected.map(|p| p.body),
            Some("MESH_INJECT run the lints".to_string()),
            "the mesh inject must land in the peer's own inbox (the peer stays sole writer)"
        );

        // An unknown conversation is NotFound, not a panic.
        assert!(client
            .transcript(loopback(pubkey, port), "nope")
            .await
            .is_err());

        svc.close().await.unwrap();
        client.close().await.unwrap();
    }

    /// A direct-dial responder restarted under its derived key, on the same
    /// port, is admitted by a hub that kept running: its replies are sequenced
    /// above its predecessor's (agent-mesh#100). Real loopback QUIC.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "live transport — nightly/full mesh-integration tier only"]
    async fn a_hub_admits_a_responder_restarted_under_its_key() {
        let user = UserKey::generate();
        let dir = tempfile::tempdir().unwrap();
        let store = newt_core::ConversationStore::new(dir.path(), dir.path(), 100).unwrap();
        store.create("responder session", None).unwrap();
        let hub_agent = dock_agent(&user, DockRole::Hub, "home-hub");
        approve_caller(
            &user,
            dir.path(),
            &hub_agent.public_bytes(),
            DockScope::Mirror,
        );
        let hub = DockClient::bind(&user, hub_agent, 0, dir.path())
            .await
            .unwrap();
        let bind = |port| {
            NewtDockService::bind(
                &user,
                dock_agent(&user, DockRole::Host, "nuc1"),
                dir.path().to_path_buf(),
                port,
            )
        };

        let svc = bind(0).await.unwrap();
        let (pubkey, port) = (svc.agent_pubkey(), svc.local_port());
        for _ in 0..3 {
            hub.list_sessions(loopback(pubkey, port)).await.unwrap();
        }
        svc.close().await.unwrap();

        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let svc = loop {
            match bind(port).await {
                Ok(svc) => break svc,
                Err(e) if tokio::time::Instant::now() > deadline => panic!("rebind: {e}"),
                Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
            }
        };
        let sessions = hub.list_sessions(loopback(pubkey, port)).await.unwrap();
        assert!(
            sessions.iter().any(|s| s.title == "responder session"),
            "{sessions:?}"
        );

        svc.close().await.unwrap();
        hub.close().await.unwrap();
    }

    /// THE keystone hostile test (PR #1643 security closure): three agents share
    /// ONE operator UserKey — A the resource-owning responder, B an APPROVED hub,
    /// C an UNAPPROVED sibling. Same operator is authentication, not
    /// authorization: C, which the operator never approved, must be denied at A's
    /// responder on EVERY operation — even though the mesh handshake admits it —
    /// before any disclosure or side effect. Real loopback QUIC.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "live transport — nightly/full mesh-integration tier only"]
    async fn a_sibling_agent_the_operator_never_approved_is_denied_over_the_mesh() {
        let user = UserKey::generate();
        let dir = tempfile::tempdir().unwrap();
        let store = newt_core::ConversationStore::new(dir.path(), dir.path(), 100).unwrap();
        let conv = store.create("secret session", None).unwrap();
        store.append_turn(&conv, "q", "TOP SECRET answer").unwrap();
        store.claim(&conv).unwrap();

        // A = the resource-owning responder (fail-closed by default).
        let a = NewtDockService::bind(
            &user,
            agent(&user, "peer", vec![DOCK_CAPABILITY_TAG.into()]),
            dir.path().to_path_buf(),
            0,
        )
        .await
        .unwrap();
        let a_pubkey = a.agent_pubkey();
        let a_port = a.local_port();

        // B = an APPROVED hub; C = an UNAPPROVED sibling (same UserKey, distinct AgentKey).
        let b_agent = agent(&user, "approved-hub", vec!["hub".into()]);
        let b_pubkey = b_agent.verifying_key().to_bytes();
        approve_caller(&user, dir.path(), &b_pubkey, DockScope::MirrorInject);
        let b = DockClient::bind(&user, b_agent, 0, dir.path())
            .await
            .unwrap();
        let c = DockClient::bind(
            &user,
            agent(&user, "sibling-c", vec!["hub".into()]),
            0,
            dir.path(),
        )
        .await
        .unwrap();

        // B (approved) is served.
        assert!(
            b.list_sessions(loopback(a_pubkey, a_port)).await.is_ok(),
            "the approved hub B must be served"
        );

        // C (unapproved sibling) is DENIED on every operation.
        assert!(
            c.list_sessions(loopback(a_pubkey, a_port)).await.is_err(),
            "unapproved sibling C must not be able to LIST sessions"
        );
        assert!(
            c.transcript(loopback(a_pubkey, a_port), &conv)
                .await
                .is_err(),
            "C must not be able to read the transcript"
        );
        assert!(
            c.inject(loopback(a_pubkey, a_port), &conv, "C_INJECT malicious")
                .await
                .is_err(),
            "C must not be able to inject"
        );
        // And C's rejected inject never reached A's inbox (refused before the
        // side effect).
        assert!(
            store.take_injected_prompt(&conv).unwrap().is_none(),
            "the sibling's inject must never land in the peer's inbox"
        );

        a.close().await.unwrap();
        b.close().await.unwrap();
        c.close().await.unwrap();
    }

    /// K8-d acceptance (K8.5, hub side): a host the hub has not approved is
    /// only staged. Its poll gets no request, it reports `Staged`, the hub's
    /// staging dir lists its key and instance name, and the hub cannot reach
    /// it. Once the operator promotes it — a signed approval in the hub's own
    /// registry — its next poll is served. A poll naming another host's key is
    /// refused and stages nothing. Real loopback QUIC.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "live transport — nightly/full mesh-integration tier only"]
    async fn hub_stages_an_unapproved_host_and_serves_it_once_promoted() {
        use crate::uplink::UplinkState;
        let user = UserKey::generate();
        let hub_dir = tempfile::tempdir().unwrap();
        let host_dir = tempfile::tempdir().unwrap();
        let store =
            newt_core::ConversationStore::new(host_dir.path(), host_dir.path(), 100).unwrap();
        store.create("nuc1 session", None).unwrap();
        user.save(&hub_dir.path().join("identity.pem")).unwrap();
        let hub_config = hub_dir.path().join("config.toml");

        let hub_agent = dock_agent(&user, DockRole::Hub, "home-hub");
        let hub_pubkey = hub_agent.public_bytes();
        let hub = DockClient::bind(&user, hub_agent, 0, hub_dir.path())
            .await
            .unwrap();
        hub.serve_uplinks(hub_dir.path().to_path_buf());
        approve_caller(&user, host_dir.path(), &hub_pubkey, DockScope::Mirror);

        let host_agent = dock_agent(&user, DockRole::Host, "nuc1");
        let (host_fp, host_pubkey) = (host_agent.fingerprint(), host_agent.public_bytes());
        let hub_ep = loopback(hub_pubkey, hub.local_port());
        let mut host =
            crate::DockUplink::start(&user, "nuc1", host_dir.path().to_path_buf(), hub_ep)
                .await
                .unwrap();
        tokio::time::timeout(Duration::from_secs(10), host.reached(UplinkState::Staged))
            .await
            .expect("an unapproved host is told it is staged");

        let staged =
            newt_core::dock_registry::staged_hosts(&hub_config, std::time::SystemTime::now());
        assert_eq!(staged.len(), 1, "{staged:?}");
        assert_eq!(staged[0].peer_label, "nuc1");
        assert_eq!(staged[0].peer_agent_fingerprint, host_fp.hex());
        let unreached = hub
            .list_sessions(DockPeer::Uplink(host_fp))
            .await
            .unwrap_err()
            .to_string();
        assert!(unreached.contains("has no open uplink"), "{unreached}");

        // A poll signed by one agent but naming another's key: refused, and
        // the named key is not staged.
        let spoofer = dock_agent(&user, DockRole::Host, "spoofer");
        let spoofer = Bus::bind_outbound_only(&user, spoofer, RevocationGuard::in_memory(&user))
            .await
            .unwrap();
        let spoofed = crate::uplink::Hello {
            pubkey: [9; 32],
            instance: "victim".into(),
        };
        let poll = serde_json::json!({ "host": spoofed, "answer": null });
        let topic = Topic::new(user.fingerprint(), crate::uplink::DOCK_UPLINK_TOPIC);
        let reply = spoofer
            .request_direct(
                hub_ep,
                &topic,
                poll.to_string().into_bytes(),
                Duration::from_secs(10),
            )
            .await
            .unwrap();
        let work: serde_json::Value = serde_json::from_slice(&reply).unwrap();
        assert_eq!(
            work,
            serde_json::json!({ "job": null, "staged": false, "pairing": null, "paired": null }),
            "a poll naming another key gets no work"
        );
        spoofer.close().await.unwrap();
        let labels: Vec<String> =
            newt_core::dock_registry::staged_hosts(&hub_config, std::time::SystemTime::now())
                .into_iter()
                .map(|h| h.peer_label)
                .collect();
        assert_eq!(labels, ["nuc1"], "nothing staged under the spoofed key");

        // Promote: what `newt dock approve --staged` signs.
        approve_caller(&user, hub_dir.path(), &host_pubkey, DockScope::Mirror);
        tokio::time::timeout(
            Duration::from_secs(15),
            hub.uplinks().wait_for_uplink(host_fp),
        )
        .await
        .expect("a promoted host is served at its next poll");
        let sessions = hub.list_sessions(DockPeer::Uplink(host_fp)).await.unwrap();
        assert!(
            sessions.iter().any(|s| s.title == "nuc1 session"),
            "{sessions:?}"
        );
        assert_eq!(
            hub.uplinked_hosts(),
            [crate::uplink::Hello {
                pubkey: host_pubkey,
                instance: "nuc1".into(),
            }],
            "the hub lists the promoted host by the name it reported"
        );

        host.close().await;
        hub.close().await.unwrap();
    }

    /// K8-e acceptance (K8.8): a host and hub pair by Numeric Comparison. Both
    /// derive the same 6-digit code and transcript from the exchange; neither
    /// is served until both sides approve, and the host's approval commits to
    /// the pairing transcript. Real loopback QUIC.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "live transport — nightly/full mesh-integration tier only"]
    async fn a_host_and_hub_pair_by_numeric_comparison_before_either_is_served() {
        use newt_core::dock_registry as registry;
        let user = UserKey::generate();
        let hub_dir = tempfile::tempdir().unwrap();
        let host_dir = tempfile::tempdir().unwrap();
        user.save(&hub_dir.path().join("identity.pem")).unwrap();
        user.save(&host_dir.path().join("identity.pem")).unwrap();
        let store =
            newt_core::ConversationStore::new(host_dir.path(), host_dir.path(), 100).unwrap();
        store.create("paired session", None).unwrap();

        let hub_agent = dock_agent(&user, DockRole::Hub, "home-hub");
        let hub_pubkey = hub_agent.public_bytes();
        let hub = DockClient::bind(&user, hub_agent, 0, hub_dir.path())
            .await
            .unwrap();
        hub.serve_uplinks(hub_dir.path().to_path_buf());
        let host_agent = dock_agent(&user, DockRole::Host, "nuc2");
        let (host_fp, host_pubkey) = (host_agent.fingerprint(), host_agent.public_bytes());
        let mut host = crate::DockUplink::start(
            &user,
            "nuc2",
            host_dir.path().to_path_buf(),
            loopback(hub_pubkey, hub.local_port()),
        )
        .await
        .unwrap();

        let pairing = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                if let Some(p) = host.pairing() {
                    return p;
                }
                host.changed().await;
            }
        })
        .await
        .expect("the host completes pairing");
        assert_eq!(pairing.code.len(), registry::PAIRING_CODE_DIGITS);
        let staged = registry::staged_hosts(
            &hub_dir.path().join("config.toml"),
            std::time::SystemTime::now(),
        );
        assert_eq!(
            staged[0].pairing(),
            Some(pairing.clone()),
            "the hub derives the same code and transcript"
        );
        assert!(
            hub.list_sessions(DockPeer::Uplink(host_fp)).await.is_err(),
            "no host is served before both sides approve"
        );

        // The host operator confirms (what `newt-mesh dock` signs). Approved
        // on one side only, the host is still not served.
        let hub_fp = registry::agent_fingerprint_of_pubkey(&hub_pubkey);
        let hub_hex: String = hub_pubkey.iter().map(|b| format!("{b:02x}")).collect();
        let host_config = host_dir.path().join("config.toml");
        let host_identity = host_dir.path().join("identity.pem");
        let approve_hub = |transcript_id: &str| {
            registry::approve_dock_with_identity(
                &host_config,
                &host_identity,
                &hub_fp,
                "hub",
                &hub_hex,
                DockScope::Mirror,
                transcript_id,
            )
            .unwrap();
        };
        approve_hub(&pairing.transcript_id);
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(
            hub.list_sessions(DockPeer::Uplink(host_fp)).await.is_err(),
            "approved by the host only, the host is not served"
        );

        // The hub operator confirms (what `newt dock approve --staged` signs).
        let hub_config = hub_dir.path().join("config.toml");
        approve_caller_under(
            &user,
            hub_dir.path(),
            &host_pubkey,
            DockScope::Mirror,
            &pairing.transcript_id,
        );
        registry::unstage_host(&hub_config, &staged[0].peer_agent_fingerprint).unwrap();
        let wait_served = || async {
            tokio::time::timeout(
                Duration::from_secs(15),
                hub.uplinks().wait_for_uplink(host_fp),
            )
            .await
            .expect("promoted at its next poll");
        };
        wait_served().await;
        let sessions = hub.list_sessions(DockPeer::Uplink(host_fp)).await.unwrap();
        assert!(
            sessions.iter().any(|s| s.title == "paired session"),
            "{sessions:?}"
        );
        let transcript_of = |dir: &std::path::Path, fp: &str| {
            let (registry, _) = registry::load_docks_with_identity(
                &dir.join("config.toml"),
                &dir.join("identity.pem"),
            );
            registry.approved(fp).unwrap().transcript_id
        };
        assert_eq!(
            transcript_of(host_dir.path(), &hub_fp),
            pairing.transcript_id,
            "the host's approval commits to the pairing"
        );
        assert_eq!(
            transcript_of(hub_dir.path(), &host_fp.hex()),
            pairing.transcript_id,
            "the hub's approval commits to the same pairing"
        );

        // Revoked on the host only, the host undocks. Restarted under the same
        // key against the hub that kept running, it pairs afresh although the
        // hub still approves it — and, approved by the hub only, it refuses the
        // hub (#2616; the restart needs agent-mesh#100's sequence floor).
        registry::revoke_dock_with_identity(&host_config, &host_identity, &hub_fp).unwrap();
        tokio::time::timeout(
            Duration::from_secs(30),
            host.reached(crate::uplink::UplinkState::Undocked),
        )
        .await
        .expect("a host undocks itself once its hub is revoked");
        host.close().await;
        let mut host = crate::DockUplink::start(
            &user,
            "nuc2",
            host_dir.path().to_path_buf(),
            loopback(hub_pubkey, hub.local_port()),
        )
        .await
        .unwrap();
        let repaired = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                if let Some(p) = host.pairing() {
                    return p;
                }
                host.changed().await;
            }
        })
        .await
        .expect("the restarted host pairs again with a hub that still approves it");
        assert_ne!(repaired.transcript_id, pairing.transcript_id);
        let restaged = registry::staged_hosts(&hub_config, std::time::SystemTime::now());
        assert_eq!(
            restaged[0].pairing(),
            Some(repaired.clone()),
            "the hub shows the same new code"
        );
        wait_served().await;
        let refused = hub.list_sessions(DockPeer::Uplink(host_fp)).await;
        assert!(
            format!("{refused:?}").contains("not an approved dock"),
            "approved by the hub only, the host refuses it: {refused:?}"
        );
        approve_hub(&repaired.transcript_id);
        assert!(
            hub.list_sessions(DockPeer::Uplink(host_fp)).await.is_ok(),
            "re-approved under the new pairing, the host serves the hub again"
        );

        // The kill switch closes every uplink: the host undocks itself.
        std::fs::write(host_dir.path().join(DOCK_DISABLED_MARKER), b"").unwrap();
        tokio::time::timeout(
            Duration::from_secs(30),
            host.reached(crate::uplink::UplinkState::Undocked),
        )
        .await
        .expect("dock exposure disabled undocks the host");

        host.close().await;
        hub.close().await.unwrap();
    }

    /// A hub restarted under its derived key, on the same port, is served by a
    /// host whose uplink outlived it: the new hub's replies are sequenced above
    /// the old one's, so the host admits them (agent-mesh#100). Real loopback
    /// QUIC.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "live transport — nightly/full mesh-integration tier only"]
    async fn a_host_that_outlives_its_hub_is_served_by_the_restarted_hub() {
        let user = UserKey::generate();
        let (hub_dir, host_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let store =
            newt_core::ConversationStore::new(host_dir.path(), host_dir.path(), 100).unwrap();
        store.create("long-lived session", None).unwrap();
        // `close` returns only after the old endpoint has released its socket
        // (agent-mesh#152), so the restarted hub binds the same port at once.
        // No retry: a busy port here is the regression (#2946).
        async fn start_hub(user: &UserKey, dir: &Path, port: u16) -> DockClient {
            let key = dock_agent(user, DockRole::Hub, "home-hub");
            let hub = DockClient::bind(user, key, port, dir)
                .await
                .unwrap_or_else(|e| panic!("rebind: {e}"));
            hub.serve_uplinks(dir.to_path_buf());
            hub
        }
        async fn served(hub: &DockClient, host: Fingerprint) -> bool {
            let uplinks = hub.uplinks();
            tokio::time::timeout(Duration::from_secs(45), uplinks.wait_for_uplink(host))
                .await
                .is_ok()
        }
        let hub_pubkey = dock_agent(&user, DockRole::Hub, "home-hub").public_bytes();
        let host_agent = dock_agent(&user, DockRole::Host, "laptop");
        let host_fp = host_agent.fingerprint();
        approve_caller(
            &user,
            hub_dir.path(),
            &host_agent.public_bytes(),
            DockScope::Mirror,
        );
        approve_caller(&user, host_dir.path(), &hub_pubkey, DockScope::Mirror);

        let hub = start_hub(&user, hub_dir.path(), 0).await;
        let port = hub.local_port();
        let host = crate::DockUplink::start(
            &user,
            "laptop",
            host_dir.path().to_path_buf(),
            loopback(hub_pubkey, port),
        )
        .await
        .unwrap();
        assert!(served(&hub, host_fp).await, "the host uplinks");
        for _ in 0..3 {
            hub.list_sessions(DockPeer::Uplink(host_fp)).await.unwrap();
        }
        hub.close().await.unwrap();

        let hub = start_hub(&user, hub_dir.path(), port).await;
        assert!(
            served(&hub, host_fp).await,
            "the host uplinks to the restarted hub"
        );
        let sessions = hub.list_sessions(DockPeer::Uplink(host_fp)).await.unwrap();
        assert!(
            sessions.iter().any(|s| s.title == "long-lived session"),
            "{sessions:?}"
        );

        host.close().await;
        hub.close().await.unwrap();
    }

    /// K8-c acceptance: a docked host serves list, transcript and inject to its
    /// hub over an uplink it dialed, while accepting no inbound connection. The
    /// host authorizes the hub against its own registry on every request
    /// (K8.2), through the uplink exactly as through a direct dial: an
    /// unapproved hub and a Mirror-only inject are each refused by the host
    /// with its own reason, and revoking the hub undocks the host (K8-e).
    /// Real loopback QUIC.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "live transport — nightly/full mesh-integration tier only"]
    async fn docked_host_serves_its_hub_over_an_uplink_and_accepts_no_inbound() {
        let user = UserKey::generate();
        let dir = tempfile::tempdir().unwrap();
        let store = newt_core::ConversationStore::new(dir.path(), dir.path(), 100).unwrap();
        let conv = store.create("laptop session", None).unwrap();
        store
            .append_turn(&conv, "q1", "UPLINK_REPLY from the laptop")
            .unwrap();

        let hub_agent = dock_agent(&user, DockRole::Hub, "home-hub");
        let hub_pubkey = hub_agent.public_bytes();
        let hub = DockClient::bind(&user, hub_agent, 0, dir.path())
            .await
            .unwrap();
        hub.serve_uplinks(dir.path().to_path_buf());
        let host_agent = dock_agent(&user, DockRole::Host, "laptop");
        let (host_fp, host_pubkey) = (host_agent.fingerprint(), host_agent.public_bytes());
        // The hub serves only a host it has promoted (K8-d); this test shares
        // one state dir between hub and host.
        approve_caller(&user, dir.path(), &host_pubkey, DockScope::Mirror);
        let mut host = crate::DockUplink::start(
            &user,
            "laptop",
            dir.path().to_path_buf(),
            loopback(hub_pubkey, hub.local_port()),
        )
        .await
        .unwrap();
        let laptop = DockPeer::Uplink(host_fp);
        tokio::time::timeout(
            Duration::from_secs(5),
            hub.uplinks().wait_for_uplink(host_fp),
        )
        .await
        .expect("the host uplinks within 5s");

        let unapproved = hub.list_sessions(laptop).await.unwrap_err();
        assert!(matches!(unapproved, DockError::Refused(_)));
        let unapproved = unapproved.to_string();
        assert!(
            unapproved.contains("is not an approved dock"),
            "the host itself refuses an unapproved hub: {unapproved}"
        );

        approve_caller(&user, dir.path(), &hub_pubkey, DockScope::Mirror);
        let sessions = hub.list_sessions(laptop).await.unwrap();
        assert!(
            sessions.iter().any(|s| s.title == "laptop session"),
            "{sessions:?}"
        );
        let alerts = hub.attention(laptop).await.unwrap();
        assert_eq!(alerts.get(&conv), Some(&None));
        let evidence = hub.evidence(laptop, &conv).await.unwrap();
        assert!(evidence
            .turns
            .iter()
            .any(|turn| turn.assistant.contains("UPLINK_REPLY")));
        let t = hub.transcript(laptop, &conv).await.unwrap();
        assert!(t
            .turns
            .iter()
            .any(|turn| turn.assistant.contains("UPLINK_REPLY")));
        let mirror_only = hub
            .inject(laptop, &conv, "MIRROR_ONLY_INJECT")
            .await
            .unwrap_err()
            .to_string();
        assert!(
            mirror_only.contains("does not permit this operation"),
            "a Mirror dock may not inject: {mirror_only}"
        );
        assert!(store.take_injected_prompt(&conv).unwrap().is_none());

        approve_caller(&user, dir.path(), &hub_pubkey, DockScope::MirrorInject);
        hub.inject(laptop, &conv, "UPLINK_INJECT run the lints")
            .await
            .unwrap();
        assert_eq!(
            store.take_injected_prompt(&conv).unwrap().map(|p| p.body),
            Some("UPLINK_INJECT run the lints".to_string()),
            "the inject lands in the host's own inbox (the host stays sole writer)"
        );

        // The host accepts nothing: a direct dial to its port is refused by the
        // transport, not merely unanswered.
        let direct = hub
            .list_sessions(loopback(host_pubkey, host.local_port()))
            .await
            .unwrap_err();
        assert!(
            matches!(
                direct,
                DockError::Unreachable(ref bus) if matches!(bus.as_ref(), agent_mesh_bus::BusError::Transport(_))
            ),
            "a dial to the docked host must be refused, got {direct:?}"
        );

        // Undock: revoking the hub on the host closes the uplink itself (K8-e).
        let hub_fp = newt_core::dock_registry::agent_fingerprint_of_pubkey(&hub_pubkey);
        newt_core::dock_registry::revoke_dock_with_identity(
            &dir.path().join("config.toml"),
            &dir.path().join("identity.pem"),
            &hub_fp,
        )
        .unwrap();
        tokio::time::timeout(
            Duration::from_secs(30),
            host.reached(crate::uplink::UplinkState::Undocked),
        )
        .await
        .expect("a host undocks itself once its hub is revoked");
        assert!(
            hub.list_sessions(laptop).await.is_err(),
            "the hub reaches it no more"
        );

        host.close().await;
        hub.close().await.unwrap();
    }

    /// Write `log` to `dir`'s `revocation.json`, as the operator's log.
    fn keep_log(dir: &Path, log: &RevocationLog) -> PathBuf {
        let path = dir.join("revocation.json");
        agent_mesh_core::atomic_write(&path, &serde_json::to_vec(log).unwrap()).unwrap();
        path
    }

    /// Every production dock bind (the hub's client, the direct responder and
    /// a host's uplink) refuses `dir` over its revocation log.
    async fn every_dock_bind_refuses(user: &UserKey, dir: &Path) {
        let hub = dock_agent(user, DockRole::Hub, "hub");
        let host = dock_agent(user, DockRole::Host, "host");
        let refusals = [
            (
                "hub client",
                DockClient::bind(user, hub, 0, dir).await.err(),
            ),
            (
                "responder",
                NewtDockService::bind(user, host, dir.into(), 0).await.err(),
            ),
            (
                "uplink",
                crate::DockUplink::start(user, "host", dir.into(), loopback([7; 32], 9))
                    .await
                    .err(),
            ),
        ];
        for (bind, refusal) in refusals {
            let refusal = refusal.unwrap_or_else(|| panic!("the {bind} bound"));
            assert!(
                format!("{refusal:#}").contains("revocation log"),
                "{bind}: {refusal:#}"
            );
        }
    }

    /// A state dir with no revocation log yet, as every install before
    /// agent-mesh revocation, gets a genesis log of the operator beside
    /// `identity.pem`, and the dock binds. Red while dock binds kept no log.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_fresh_state_dir_gets_a_genesis_log_and_binds() {
        let user = UserKey::generate();
        let dir = tempfile::tempdir().unwrap();
        let hub = dock_agent(&user, DockRole::Hub, "hub");
        let hub = DockClient::bind(&user, hub, 0, dir.path()).await.unwrap();
        let log = dir.path().join("revocation.json");
        let log = RevocationGuard::open(log, user.fingerprint()).expect("the operator's log");
        assert_eq!(log.state().unwrap().len, 1, "a genesis log");
        hub.close().await.unwrap();
    }

    /// A `Seen` record with no log beside it is a log that went missing, not a
    /// fresh install: recreating it would forget every revocation, so no dock
    /// bind does, and each refuses. Red while dock binds kept no log.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_seen_record_without_its_log_refuses_every_dock_bind() {
        let user = UserKey::generate();
        let dir = tempfile::tempdir().unwrap();
        let log = keep_log(dir.path(), &RevocationLog::genesis(&user).unwrap());
        RevocationGuard::open(&log, user.fingerprint()).unwrap();
        assert!(dir.path().join("revocation.seen.json").exists(), "seen");
        std::fs::remove_file(&log).unwrap();
        every_dock_bind_refuses(&user, dir.path()).await;
        assert!(!log.exists(), "a missing log was recreated");
    }

    /// A log that does not parse, or is another user's, refuses every dock
    /// bind. Red while dock binds kept no log.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_garbled_or_foreign_revocation_log_refuses_every_dock_bind() {
        let user = UserKey::generate();
        let garbled = tempfile::tempdir().unwrap();
        std::fs::write(garbled.path().join("revocation.json"), b"{not json").unwrap();
        every_dock_bind_refuses(&user, garbled.path()).await;
        let foreign = tempfile::tempdir().unwrap();
        keep_log(
            foreign.path(),
            &RevocationLog::genesis(&UserKey::generate()).unwrap(),
        );
        every_dock_bind_refuses(&user, foreign.path()).await;
    }

    /// A start that loses the race to create the log keeps the winner's:
    /// creating a genesis log never replaces a file, even one past genesis.
    #[test]
    fn creating_a_genesis_log_never_replaces_one() {
        let user = UserKey::generate();
        let dir = tempfile::tempdir().unwrap();
        let mut kept = RevocationLog::genesis(&user).unwrap();
        let agent = Fingerprint([9; 32]);
        kept.append(&user, RevocationEntry::Revoke { agent })
            .unwrap();
        let log = keep_log(dir.path(), &kept);
        let before = std::fs::read(&log).unwrap();
        create_genesis(&log, &user).expect("losing the race is not an error");
        assert_eq!(std::fs::read(&log).unwrap(), before, "the log was replaced");
    }

    /// The operator revokes a hub in the host's revocation log: the host
    /// refuses its next request though the hub is still approved in the
    /// host's dock registry, and keeps serving a hub not revoked. Red while
    /// dock binds kept no log. Real loopback QUIC.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "live transport — nightly/full mesh-integration tier only"]
    async fn a_hub_revoked_in_the_hosts_log_is_refused() {
        let user = UserKey::generate();
        let (host_dir, hub_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let mut kept = RevocationLog::genesis(&user).unwrap();
        keep_log(host_dir.path(), &kept);
        let host = dock_agent(&user, DockRole::Host, "host");
        let host = NewtDockService::bind(&user, host, host_dir.path().into(), 0)
            .await
            .unwrap();
        let peer = loopback(host.agent_pubkey(), host.local_port());
        let mut hubs = Vec::new();
        for name in ["revoked", "kept"] {
            let hub = dock_agent(&user, DockRole::Hub, name);
            approve_caller(
                &user,
                host_dir.path(),
                &hub.public_bytes(),
                DockScope::Mirror,
            );
            let hub = DockClient::bind(&user, hub, 0, hub_dir.path())
                .await
                .unwrap();
            hub.list_sessions(peer)
                .await
                .expect("an approved hub is served");
            hubs.push(hub);
        }

        let agent = dock_agent(&user, DockRole::Hub, "revoked").fingerprint();
        kept.append(&user, RevocationEntry::Revoke { agent })
            .unwrap();
        keep_log(host_dir.path(), &kept);
        assert!(
            hubs[0].list_sessions(peer).await.is_err(),
            "a revoked hub was served"
        );
        hubs[1]
            .list_sessions(peer)
            .await
            .expect("a hub not revoked is still served");

        host.close().await.unwrap();
        for hub in hubs {
            hub.close().await.unwrap();
        }
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 11:25 EST | Date: 2026-12-26
