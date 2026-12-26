//! dock — surface OTHER newt-agents' sessions in this cockpit (requirement 2).
//!
//! Two transports behind one seam:
//!   * **HTTP** (the MVP): a peer newt-web exposes `GET /api/sessions[…]`; a hub
//!     pulls it. Loopback/LAN, no identity.
//!   * **agent-mesh** (Phase 2): a peer runs a [`newt_mesh::NewtDockService`]
//!     responder; a hub dials it with a [`newt_mesh::DockClient`] over the bus
//!     (same-operator trust = the bus handshake). This is the real cross-machine
//!     transport.
//!
//! Peers are configured with `NEWT_WEB_DOCK_PEERS`, comma-separated:
//!   * `label=http://host:port`  (or a bare URL) — an HTTP peer
//!   * `label=mesh:<agent_pubkey_hex>@<ip>:<port>` — a mesh peer (direct-dial)
//!
//! Mirror-only for the transcript (D2 — the hub never writes a remote
//! transcript); Inject ENQUEUES to the remote, which runs it and stays the sole
//! writer. `docs/decisions/newt_web_docking` K7.

use std::net::SocketAddr;
use std::sync::{Arc, OnceLock};

use newt_core::dock_registry::DockScope;
use serde::{Deserialize, Serialize};

/// One remote session (the wire twin of `newt_mesh::DockSessionInfo` and of a
/// peer's HTTP `/api/sessions` row).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct DockedSession {
    pub id: String,
    pub title: String,
    pub workspace: String,
    pub turns: usize,
    #[serde(default)]
    pub live: bool,
}

/// A mirrored transcript.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct DockedTranscript {
    pub title: String,
    pub turns: Vec<DockedTurn>,
}

/// One `(user, assistant)` turn.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct DockedTurn {
    pub user: String,
    pub assistant: String,
}

/// How to reach a peer.
#[derive(Debug, Clone)]
pub(crate) enum DockKind {
    /// The MVP HTTP transport: the peer's cockpit base URL.
    Http { base_url: String },
    /// The agent-mesh transport: the peer agent's pubkey + a direct-dial addr.
    Mesh { pubkey: [u8; 32], addr: SocketAddr },
    /// A promoted host holding an uplink to this hub (K8): reached over the
    /// connection it dialed, never dialed by the hub.
    Uplink { pubkey: [u8; 32] },
}

/// A dock peer: a display label + how to reach it.
#[derive(Debug, Clone)]
pub(crate) struct DockPeer {
    pub label: String,
    pub kind: DockKind,
}

/// The route prefix naming an uplinked host by its dock key.
const UPLINK_ROUTE: &str = "uplink:";

impl DockPeer {
    /// What a link or form names this peer by, and [`peer_by_route`] resolves.
    /// A configured peer is named by its operator-chosen label. An uplinked
    /// host is named by its dock key, never by the instance name it reports:
    /// that name is display only, so a host reusing another's name cannot take
    /// over an open panel or inject form.
    pub(crate) fn route(&self) -> String {
        match &self.kind {
            DockKind::Uplink { pubkey } => {
                let hex: String = pubkey.iter().map(|b| format!("{b:02x}")).collect();
                format!("{UPLINK_ROUTE}{hex}")
            }
            _ => self.label.clone(),
        }
    }
}

// ── the shared mesh dial client (bound once at startup) ─────────────────────
static DOCK_CLIENT: OnceLock<(Arc<newt_mesh::DockClient>, [u8; 32])> = OnceLock::new();

/// Install the process-wide mesh dial client (called once at startup when the
/// operator identity is available). A second call is ignored.
pub(crate) fn set_dock_client(client: Arc<newt_mesh::DockClient>, hub: [u8; 32]) {
    let _ = DOCK_CLIENT.set((client, hub));
}
fn dock_client() -> Option<Arc<newt_mesh::DockClient>> {
    DOCK_CLIENT.get().map(|(client, _)| Arc::clone(client))
}

/// A local follow represents this running hub. Only a live, signed
/// registry entry for its exact key can permit injection. The raw mesh
/// transport's development setting has no bearing on a browser grant.
pub(crate) fn local_scope() -> DockScope {
    DOCK_CLIENT.get().map_or(DockScope::Mirror, |(_, key)| {
        local_scope_for(DOCK_IDENTITY.get(), key)
    })
}

pub(crate) fn local_scope_for(
    identity: Option<&(std::path::PathBuf, std::path::PathBuf)>,
    hub: &[u8; 32],
) -> DockScope {
    if check_dock_approval(true, identity, hub, DockOp::Inject).is_ok() {
        DockScope::MirrorInject
    } else {
        DockScope::Mirror
    }
}

// ── the approved-dock gate (requirement 5) ──────────────────────────────────
// The hub refuses to dial a mesh peer the operator never approved. The check
// is HUB-SIDE by necessity: the bus responder cannot see which same-operator
// agent is calling, but the hub already knows each peer's agent pubkey from its
// dock config, so it resolves `BLAKE3(pubkey)` against the signed dock registry
// before every dial. All three mesh operations funnel through
// `approved_peer`, so an ungated request cannot be written.

/// The operator identity paths the dock registry resolves against — set once at
/// startup: `(config_path, identity_pem)`. The registry lives at
/// `config_path`'s sibling `ocap/docks.d/`.
static DOCK_IDENTITY: OnceLock<(std::path::PathBuf, std::path::PathBuf)> = OnceLock::new();

/// Record where the operator config + identity live, so the gate can load the
/// signed dock registry. Called once at startup; a second call is ignored.
pub(crate) fn set_dock_identity(config_path: std::path::PathBuf, identity_pem: std::path::PathBuf) {
    let _ = DOCK_IDENTITY.set((config_path, identity_pem));
}

/// Whether the hub enforces the approved-dock registry before a mesh dial.
/// **Fail-closed by default** (requirement 5): a security ceremony that defaults
/// OFF is theater, so a mesh peer is refused unless the operator has approved it
/// — the ceremony is the boundary, not an opt-in. The ONLY way off is an
/// explicit, greppable, unsafe opt-out.
fn require_dock_approval() -> bool {
    !dock_approval_disabled()
}

/// The one unsafe escape hatch: `NEWT_INSECURE_DOCK_NO_APPROVAL=1` turns the
/// approved-dock gate off (loopback dev / raw-transport testing only). Named so
/// it surfaces in any `grep INSECURE` audit; disabling the ceremony is a
/// deliberate act, never the absence of a flag.
fn dock_approval_disabled() -> bool {
    std::env::var("NEWT_INSECURE_DOCK_NO_APPROVAL")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
}

/// The capability a mesh dial requires. The hub declares it up front so the
/// approved-dock gate can refuse an under-scoped dock **before dialing** — a
/// Mirror dock may be mirrored (list/transcript) but never injected into. The
/// responder enforces the same rule per request (`newt_mesh`'s `handle_dock`);
/// this is the hub-side belt-and-suspenders so an inject over a read-only grant
/// never even opens the session (D2, `docs/decisions/newt_web_docking` K7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DockOp {
    /// list_sessions / transcript — needs `DockScope::allows_read`.
    Read,
    /// inject — needs `DockScope::allows_inject`.
    Inject,
}

/// The approval decision, pure over its inputs so it is testable without the
/// process-global identity/env. `enforce` off ⇒ always Ok (dev). On ⇒ the
/// registry at `identity` must hold a live approval for `BLAKE3(pubkey)` whose
/// signed scope covers `op`; missing identity, unapproved, revoked, or
/// under-scoped all refuse.
fn check_dock_approval(
    enforce: bool,
    identity: Option<&(std::path::PathBuf, std::path::PathBuf)>,
    pubkey: &[u8; 32],
    op: DockOp,
) -> Result<(), String> {
    if !enforce {
        return Ok(());
    }
    let (config, identity) =
        identity.ok_or("dock approval required but no operator identity is configured")?;
    let fp = newt_core::dock_registry::agent_fingerprint_of_pubkey(pubkey);
    let (registry, _warnings) =
        newt_core::dock_registry::load_docks_with_identity(config, identity);
    let Some(record) = registry.approved(&fp) else {
        return Err(format!(
            "peer {}… is not approved — run `newt dock approve`",
            &fp[..fp.len().min(12)]
        ));
    };
    // Refuse an under-scoped dock at the hub, before any dial (D2): the
    // responder also enforces this per request, but a Mirror grant should never
    // even be dialed for an inject.
    let permitted = match op {
        DockOp::Read => record.scope.allows_read(),
        DockOp::Inject => record.scope.allows_inject(),
    };
    if !permitted {
        return Err(format!(
            "peer {}… is approved for scope `{}`, which does not permit this operation",
            &fp[..fp.len().min(12)],
            record.scope.as_wire()
        ));
    }
    Ok(())
}

/// Gate a mesh request on the approved-dock registry, then build the route.
/// The ONLY place a mesh route (a direct `PeerEndpoint` or an uplink) is
/// constructed, so no request skips the gate.
fn approved_peer(kind: &DockKind, op: DockOp) -> Result<newt_mesh::DockPeer, String> {
    let (pubkey, route) = match kind {
        DockKind::Mesh { pubkey, addr } => {
            (pubkey, newt_mesh::PeerEndpoint::new(*pubkey, *addr).into())
        }
        DockKind::Uplink { pubkey } => (
            pubkey,
            newt_mesh::DockPeer::Uplink(agent_mesh_core::Fingerprint::of_bytes(pubkey)),
        ),
        DockKind::Http { .. } => return Err("not a mesh peer".into()),
    };
    check_dock_approval(require_dock_approval(), DOCK_IDENTITY.get(), pubkey, op)?;
    Ok(route)
}

/// Percent-encode a value for a query string (peer label / conversation id).
pub(crate) fn pct(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Find a peer by its [`DockPeer::route`] (fail-closed on an unknown one).
pub(crate) fn peer_by_route(route: &str) -> Option<DockPeer> {
    resolve_peer(configured_peers(), uplinked_peers(), route)
}

/// Resolve `route`: an `uplink:<key>` route names only the uplinked host
/// holding exactly that key, and fails if it is not connected — it never falls
/// back to another host. Any other route names a configured peer by label, and
/// fails if the label is ambiguous. An uplinked host is never found by name.
fn resolve_peer(
    configured: Vec<DockPeer>,
    uplinked: Vec<DockPeer>,
    route: &str,
) -> Option<DockPeer> {
    if let Some(hex) = route.strip_prefix(UPLINK_ROUTE) {
        let want = newt_core::dock_registry::decode_agent_pubkey(hex)?;
        return uplinked
            .into_iter()
            .find(|p| matches!(p.kind, DockKind::Uplink { pubkey } if pubkey == want));
    }
    let mut matching = configured.into_iter().filter(|p| p.label == route);
    let peer = matching.next()?;
    matching.next().is_none().then_some(peer)
}

/// The peers configured in `NEWT_WEB_DOCK_PEERS`.
fn configured_peers() -> Vec<DockPeer> {
    std::env::var("NEWT_WEB_DOCK_PEERS")
        .map(|raw| parse_peers(&raw))
        .unwrap_or_default()
}

/// Each promoted host holding an uplink to this hub.
fn uplinked_peers() -> Vec<DockPeer> {
    dock_client().map_or_else(Vec::new, |client| uplink_peers(client.uplinked_hosts()))
}

/// Uplinked hosts as cockpit peers, each displayed under its instance name
/// (K8.7: `session@<instance>`) and routed by its key ([`DockPeer::route`]).
fn uplink_peers(hosts: Vec<newt_mesh::uplink::Hello>) -> Vec<DockPeer> {
    hosts
        .into_iter()
        .map(|host| DockPeer {
            label: host.instance,
            kind: DockKind::Uplink {
                pubkey: host.pubkey,
            },
        })
        .collect()
}

/// Parse a `NEWT_WEB_DOCK_PEERS` value into peers — pure (tests need no env). An
/// unparseable mesh entry is dropped (fail-closed), never docked as HTTP.
fn parse_peers(raw: &str) -> Vec<DockPeer> {
    raw.split(',')
        .filter_map(|entry| {
            let entry = entry.trim();
            if entry.is_empty() {
                return None;
            }
            let (label, target) = match entry.split_once('=') {
                Some((l, u)) => (l.trim().to_string(), u.trim().to_string()),
                None => {
                    let host = entry
                        .trim_start_matches("http://")
                        .trim_start_matches("https://")
                        .to_string();
                    (host, entry.to_string())
                }
            };
            // `uplink:` routes name uplinked hosts by key; a configured label
            // there would alias one, so it is refused.
            if label.starts_with(UPLINK_ROUTE) {
                return None;
            }
            let kind = if let Some(rest) = target.strip_prefix("mesh:") {
                parse_mesh(rest)?
            } else if target.is_empty() {
                return None;
            } else {
                DockKind::Http {
                    base_url: target.trim_end_matches('/').to_string(),
                }
            };
            Some(DockPeer { label, kind })
        })
        .collect()
}

/// Parse `<agent_pubkey_hex>@<ip>:<port>` into a mesh dial route.
fn parse_mesh(spec: &str) -> Option<DockKind> {
    let (pubkey_hex, addr_str) = spec.split_once('@')?;
    if pubkey_hex.len() != 64 {
        return None;
    }
    let mut pubkey = [0u8; 32];
    for (i, byte) in pubkey.iter_mut().enumerate() {
        *byte = u8::from_str_radix(pubkey_hex.get(i * 2..i * 2 + 2)?, 16).ok()?;
    }
    let addr: SocketAddr = addr_str.parse().ok()?;
    Some(DockKind::Mesh { pubkey, addr })
}

// ── transport-agnostic peer operations (dispatch on kind) ───────────────────

fn mesh_to_docked(s: newt_mesh::DockSessionInfo) -> DockedSession {
    DockedSession {
        id: s.id,
        title: s.title,
        workspace: s.workspace,
        turns: s.turns,
        live: s.live,
    }
}

/// A peer's sessions, over whichever transport the peer uses.
pub(crate) async fn peer_sessions(peer: &DockPeer) -> Result<Vec<DockedSession>, String> {
    match &peer.kind {
        DockKind::Http { base_url } => {
            let url = format!("{base_url}/api/sessions");
            tokio::task::spawn_blocking(move || {
                ureq::get(&url)
                    .timeout(std::time::Duration::from_secs(3))
                    .call()
                    .map_err(|e| format!("unreachable: {e}"))?
                    .into_json::<Vec<DockedSession>>()
                    .map_err(|e| format!("bad /api/sessions payload: {e}"))
            })
            .await
            .unwrap_or_else(|e| Err(e.to_string()))
        }
        kind => {
            let client = dock_client().ok_or("mesh dock unavailable (no operator identity)")?;
            let route = approved_peer(kind, DockOp::Read)?;
            client
                .list_sessions(route)
                .await
                .map(|v| v.into_iter().map(mesh_to_docked).collect())
                .map_err(|e| format!("mesh: {e}"))
        }
    }
}

/// Evidence is only available on authenticated mesh routes. Check each
/// read independently so an open Lookout page never holds its old grant.
fn evidence_route(
    peer: &DockPeer,
) -> Result<(Arc<newt_mesh::DockClient>, newt_mesh::DockPeer), newt_mesh::DockError> {
    use newt_mesh::DockError;
    if matches!(&peer.kind, DockKind::Http { .. }) {
        return Err(DockError::Error("HTTP peers lack evidence records".into()));
    }
    let route = approved_peer(&peer.kind, DockOp::Read).map_err(DockError::Refused)?;
    let client = dock_client().ok_or_else(|| DockError::unreachable("mesh dock unavailable"))?;
    Ok((client, route))
}

pub(crate) async fn peer_attention(
    peer: &DockPeer,
) -> Result<newt_mesh::DockAttention, newt_mesh::DockError> {
    let (client, route) = evidence_route(peer)?;
    client.attention(route).await
}

pub(crate) async fn peer_evidence(
    peer: &DockPeer,
    conv: &str,
) -> Result<newt_mesh::DockEvidence, newt_mesh::DockError> {
    let (client, route) = evidence_route(peer)?;
    client.evidence(route, conv).await
}

/// A peer session's transcript, over whichever transport.
async fn peer_transcript(peer: &DockPeer, conv: &str) -> Result<DockedTranscript, String> {
    match &peer.kind {
        DockKind::Http { base_url } => {
            let url = format!("{base_url}/api/sessions/{}/transcript", pct(conv));
            tokio::task::spawn_blocking(move || {
                ureq::get(&url)
                    .timeout(std::time::Duration::from_secs(3))
                    .call()
                    .map_err(|e| format!("unreachable: {e}"))?
                    .into_json::<DockedTranscript>()
                    .map_err(|e| format!("bad transcript payload: {e}"))
            })
            .await
            .unwrap_or_else(|e| Err(e.to_string()))
        }
        kind => {
            let client = dock_client().ok_or("mesh dock unavailable")?;
            let route = approved_peer(kind, DockOp::Read)?;
            client
                .transcript(route, conv)
                .await
                .map(|t| DockedTranscript {
                    title: t.title,
                    turns: t
                        .turns
                        .into_iter()
                        .map(|x| DockedTurn {
                            user: x.user,
                            assistant: x.assistant,
                        })
                        .collect(),
                })
                .map_err(|e| format!("mesh: {e}"))
        }
    }
}

/// Enqueue a prompt into a peer session (D2 — the peer runs it), over whichever
/// transport.
pub(crate) async fn peer_inject(peer: &DockPeer, conv: &str, text: &str) -> Result<(), String> {
    match &peer.kind {
        DockKind::Http { base_url } => {
            let url = format!("{base_url}/api/sessions/{}/inject", pct(conv));
            let text = text.to_string();
            tokio::task::spawn_blocking(move || {
                ureq::post(&url)
                    .timeout(std::time::Duration::from_secs(3))
                    .send_form(&[("text", &text)])
                    .map(|_| ())
                    .map_err(|e| format!("unreachable: {e}"))
            })
            .await
            .unwrap_or_else(|e| Err(e.to_string()))
        }
        kind => {
            let client = dock_client().ok_or("mesh dock unavailable")?;
            let route = approved_peer(kind, DockOp::Inject)?;
            client
                .inject(route, conv, text)
                .await
                .map_err(|e| format!("mesh: {e}"))
        }
    }
}

/// Mirror a docked session's transcript (the "select" path) — used by the hub's
/// `/dock/panel` route.
pub(crate) async fn fetch_transcript(
    peer: &DockPeer,
    conv: &str,
) -> Result<DockedTranscript, String> {
    peer_transcript(peer, conv).await
}

/// Render a docked remote session as a panel: the transcript **mirrored**
/// read-only, plus an **inject** form (D2 — enqueue to the remote; the remote
/// runs it and stays sole writer).
pub(crate) fn dock_panel(
    peer: &DockPeer,
    conv_id: &str,
    transcript: &DockedTranscript,
    csrf: &str,
) -> String {
    let snap = crate::agents::Snapshot {
        messages: transcript
            .turns
            .iter()
            .flat_map(|t| {
                [
                    ("user".to_string(), t.user.clone()),
                    ("assistant".to_string(), t.assistant.clone()),
                ]
            })
            .collect(),
        busy: false,
        closed: false,
    };
    format!(
        r##"<section class="agent dock-remote">
<h2><span>{title} <small>· {address} · remote (mirror + inject, D2)</small></span></h2>
<div class="transcript">{fragment}</div>
<form class="prompt" method="post" action="/dock/inject?peer={plabel}&amp;conv={pconv}" hx-post="/dock/inject?peer={plabel}&conv={pconv}" hx-target="#panel" hx-swap="innerHTML">
{csrf_field}<label class="sr-only" for="dock-prompt">prompt the remote session</label>
<input id="dock-prompt" name="text" placeholder="prompt the remote session…" autocomplete="off" required>
<button>send</button></form>
<p class="hint">Injected over the dock — the remote host runs it and stays the sole writer (D2).</p>
</section>"##,
        title = crate::shell::escape(&transcript.title),
        address = crate::shell::escape(&format!("{conv_id}@{}", peer.label)),
        fragment = crate::shell::transcript_fragment(&snap),
        csrf_field = newt_web::csrf::hidden_field(csrf),
        plabel = pct(&peer.route()),
        pconv = pct(conv_id),
    )
}

pub(crate) fn peers() -> Vec<DockPeer> {
    let mut peers = configured_peers();
    peers.extend(uplinked_peers());
    peers
}

/// Render the "docked peers" cockpit section: each configured peer with its
/// remote sessions (read-only + selectable). An unreachable peer renders a
/// notice, not a gap. Fetched over each peer's own transport.
pub(crate) async fn docked_section(_csrf: &str) -> String {
    let peers = peers();
    if peers.is_empty() {
        return String::new();
    }
    let mut out = String::from(
        r#"<section class="docked"><h2>docked peers</h2><p class="hint">Remote newt-agents' sessions (D2 mirror + inject). Transport: HTTP or agent-mesh.</p>"#,
    );
    for peer in &peers {
        let transport = match peer.kind {
            DockKind::Http { .. } => "http",
            DockKind::Mesh { .. } => "mesh",
            DockKind::Uplink { .. } => "uplink",
        };
        match peer_sessions(peer).await {
            Ok(sessions) if sessions.is_empty() => {
                out.push_str(&format!(
                    r#"<div class="peer"><h3>● {label} <small>· {transport}</small></h3><p class="empty">no sessions</p></div>"#,
                    label = crate::shell::escape(&peer.label),
                ));
            }
            Ok(sessions) => {
                out.push_str(&format!(
                    r#"<div class="peer"><h3>● {label} <small>· {transport} · remote</small></h3><ul>"#,
                    label = crate::shell::escape(&peer.label),
                ));
                for s in sessions.iter().take(30) {
                    let dot = if s.live { "▶" } else { "○" };
                    out.push_str(&format!(
                        r##"<li><button class="dock-open" hx-get="/dock/panel?peer={plabel}&conv={pconv}" hx-target="#panel" hx-swap="innerHTML">{dot} {title}</button> <small>({n} turns · {label})</small></li>"##,
                        plabel = pct(&peer.route()),
                        pconv = pct(&s.id),
                        dot = dot,
                        title = crate::shell::escape(&s.title),
                        n = s.turns,
                        label = crate::shell::escape(&peer.label),
                    ));
                }
                out.push_str("</ul></div>");
            }
            Err(err) => {
                out.push_str(&format!(
                    r#"<div class="peer"><h3>○ {label} <small>· {transport} · {err}</small></h3></div>"#,
                    label = crate::shell::escape(&peer.label),
                    err = crate::shell::escape(&err),
                ));
            }
        }
    }
    out.push_str("</section>");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_http_and_mesh_and_bare() {
        let peers = parse_peers(&format!(
            " lab-b=http://127.0.0.1:8898/ , nuc=mesh:{}@10.0.0.4:9000 , http://10.0.0.9:8880 ,, ",
            "aa".repeat(32)
        ));
        assert_eq!(peers.len(), 3);
        assert_eq!(peers[0].label, "lab-b");
        assert!(
            matches!(&peers[0].kind, DockKind::Http { base_url } if base_url == "http://127.0.0.1:8898")
        );
        assert_eq!(peers[1].label, "nuc");
        assert!(matches!(&peers[1].kind, DockKind::Mesh { pubkey, addr }
            if pubkey == &[0xaau8; 32] && addr.to_string() == "10.0.0.4:9000"));
        assert!(matches!(&peers[2].kind, DockKind::Http { .. }));
    }

    #[test]
    fn a_malformed_mesh_entry_is_dropped_not_docked_as_http() {
        assert!(parse_peers("bad=mesh:short@1.2.3.4:5").is_empty());
        assert!(parse_peers("bad=mesh:nohost").is_empty());
    }

    #[test]
    fn empty_peers_value_is_no_docks() {
        assert!(parse_peers("").is_empty());
        assert!(parse_peers("   ").is_empty());
    }

    #[serial_test::serial(newt_web_env)]
    #[test]
    fn an_uplinked_host_is_a_peer_labelled_by_its_instance() {
        let hosts = vec![newt_mesh::uplink::Hello {
            pubkey: [4; 32],
            instance: "nuc1".into(),
        }];
        let peers = uplink_peers(hosts);
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].label, "nuc1");
        assert!(matches!(
            peers[0].kind,
            DockKind::Uplink { pubkey: [4, ..] }
        ));
    }

    fn uplink(label: &str, byte: u8) -> DockPeer {
        DockPeer {
            label: label.into(),
            kind: DockKind::Uplink { pubkey: [byte; 32] },
        }
    }

    fn http(label: &str) -> DockPeer {
        DockPeer {
            label: label.into(),
            kind: DockKind::Http {
                base_url: "http://127.0.0.1:1".into(),
            },
        }
    }

    fn key_of(peer: Option<DockPeer>) -> Option<[u8; 32]> {
        match peer?.kind {
            DockKind::Uplink { pubkey } => Some(pubkey),
            _ => None,
        }
    }

    /// The route an inject form rendered for `peer` posts to, as the hub
    /// handler receives it.
    fn posted_route(peer: &DockPeer) -> String {
        let t = DockedTranscript {
            title: "t".into(),
            turns: vec![],
        };
        let html = dock_panel(peer, "conv-1", &t, "tok");
        let start = html.find("hx-post=\"/dock/inject?peer=").unwrap() + 27;
        let end = start + html[start..].find("&conv=").unwrap();
        html[start..end].replace("%3A", ":")
    }

    /// An open panel for host A stays bound to A's key: once A is gone and B
    /// polls under A's name, A's form resolves to nothing, never to B.
    #[test]
    fn an_open_inject_form_stays_bound_to_its_hosts_key() {
        let route = posted_route(&uplink("alpha", 1));
        assert_eq!(route, format!("uplink:{}", "01".repeat(32)));

        let b_took_the_name = vec![uplink("alpha", 2)];
        assert_eq!(
            key_of(resolve_peer(vec![], b_took_the_name.clone(), &route)),
            None
        );
        assert!(
            resolve_peer(vec![], b_took_the_name, "alpha").is_none(),
            "an uplinked host is never found by the name it reports"
        );

        let a_renamed = vec![uplink("beta", 1)];
        assert_eq!(
            key_of(resolve_peer(vec![], a_renamed, &route)),
            Some([1; 32])
        );

        let both_named_alpha = || vec![uplink("alpha", 1), uplink("alpha", 2)];
        assert_eq!(
            key_of(resolve_peer(vec![], both_named_alpha(), &route)),
            Some([1; 32])
        );
        let b_route = posted_route(&uplink("alpha", 2));
        assert_eq!(
            key_of(resolve_peer(vec![], both_named_alpha(), &b_route)),
            Some([2; 32])
        );
    }

    #[test]
    fn a_configured_label_cannot_take_an_uplink_route() {
        let b_key = "02".repeat(32);
        let configured = parse_peers(&format!(
            "uplink:{b_key}=http://127.0.0.1:1,ok=http://127.0.0.1:2"
        ));
        assert_eq!(configured.len(), 1, "the reserved-prefix label is refused");
        assert_eq!(configured[0].label, "ok");
        let found = resolve_peer(configured, vec![uplink("b", 2)], &format!("uplink:{b_key}"));
        assert_eq!(
            key_of(found),
            Some([2; 32]),
            "the route still names only B itself"
        );
    }

    #[test]
    fn a_label_names_only_a_configured_peer_and_only_when_unique() {
        let configured = || vec![http("nuc1"), http("nuc2"), http("nuc2")];
        let uplinked = || vec![uplink("nuc1", 1), uplink("nuc3", 3)];
        let found = resolve_peer(configured(), uplinked(), "nuc1").unwrap();
        assert!(
            matches!(found.kind, DockKind::Http { .. }),
            "not the uplink named nuc1"
        );
        assert!(
            resolve_peer(configured(), uplinked(), "nuc2").is_none(),
            "ambiguous"
        );
        assert!(
            resolve_peer(configured(), uplinked(), "nuc3").is_none(),
            "uplink by name"
        );
        assert!(
            resolve_peer(configured(), uplinked(), "uplink:zz").is_none(),
            "bad key"
        );
    }

    #[test]
    fn dock_approval_is_fail_closed_by_default() {
        std::env::remove_var("NEWT_INSECURE_DOCK_NO_APPROVAL");
        assert!(
            require_dock_approval(),
            "the approved-dock gate must be ON by default (fail-closed)"
        );
        std::env::set_var("NEWT_INSECURE_DOCK_NO_APPROVAL", "1");
        assert!(
            !require_dock_approval(),
            "only the explicit unsafe opt-out disables enforcement"
        );
        std::env::remove_var("NEWT_INSECURE_DOCK_NO_APPROVAL");
    }

    #[test]
    fn the_dock_gate_admits_only_an_approved_peer() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.toml");
        let identity = dir.path().join("identity.pem");
        // Write a real operator key via the path-side type — the PEM is a
        // standard PKCS#8 ed25519 key the registry side re-loads verbatim.
        agent_mesh_core::UserKey::generate()
            .save(&identity)
            .unwrap();
        let ident = (config.clone(), identity.clone());
        let pubkey = [9u8; 32];

        // Enforcement off ⇒ dev/loopback dials freely.
        assert!(check_dock_approval(false, None, &pubkey, DockOp::Read).is_ok());
        // On but no identity configured ⇒ fail closed.
        assert!(check_dock_approval(true, None, &pubkey, DockOp::Read).is_err());
        // On, identity present, peer not yet approved ⇒ refused.
        assert!(check_dock_approval(true, Some(&ident), &pubkey, DockOp::Read).is_err());

        // The operator approves this exact pubkey.
        let fp = newt_core::dock_registry::agent_fingerprint_of_pubkey(&pubkey);
        let pubkey_hex: String = pubkey.iter().map(|b| format!("{b:02x}")).collect();
        newt_core::dock_registry::approve_dock_with_identity(
            &config,
            &identity,
            &fp,
            "laptop-b",
            &pubkey_hex,
            newt_core::dock_registry::DockScope::MirrorInject,
            "tx-1",
        )
        .unwrap();

        // Now the approved peer is admitted (MirrorInject covers both ops); a
        // different pubkey still is not.
        assert!(check_dock_approval(true, Some(&ident), &pubkey, DockOp::Read).is_ok());
        assert!(check_dock_approval(true, Some(&ident), &pubkey, DockOp::Inject).is_ok());
        assert!(check_dock_approval(true, Some(&ident), &[8u8; 32], DockOp::Read).is_err());
    }

    /// Belt-and-suspenders (D2): a Mirror-scope grant may be mirrored but the
    /// hub refuses to even DIAL it for an inject — the under-scoped operation is
    /// rejected before `approved_peer` constructs a mesh route, so no
    /// session is opened. The responder enforces the same rule per request; this
    /// is the hub-side half. Regression for PR #1643's deferred inject-scope
    /// hardening.
    #[test]
    fn a_mirror_scope_dock_is_refused_for_inject_before_dialing() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.toml");
        let identity = dir.path().join("identity.pem");
        agent_mesh_core::UserKey::generate()
            .save(&identity)
            .unwrap();
        let ident = (config.clone(), identity.clone());
        let pubkey = [7u8; 32];

        // The operator approves this peer for READ-ONLY mirror (no inject).
        let fp = newt_core::dock_registry::agent_fingerprint_of_pubkey(&pubkey);
        let pubkey_hex: String = pubkey.iter().map(|b| format!("{b:02x}")).collect();
        newt_core::dock_registry::approve_dock_with_identity(
            &config,
            &identity,
            &fp,
            "mirror-only-peer",
            &pubkey_hex,
            newt_core::dock_registry::DockScope::Mirror,
            "tx-mirror",
        )
        .unwrap();

        // Read (list/transcript) is permitted…
        assert!(
            check_dock_approval(true, Some(&ident), &pubkey, DockOp::Read).is_ok(),
            "a Mirror grant must still permit reads"
        );
        // …but inject is refused at the hub, before any dial.
        let denied = check_dock_approval(true, Some(&ident), &pubkey, DockOp::Inject);
        assert!(
            denied.is_err(),
            "a Mirror grant must refuse inject at the hub"
        );
        assert!(
            denied.unwrap_err().contains("mirror"),
            "the refusal must name the offending scope"
        );
    }

    #[test]
    fn dock_panel_mirrors_turns_with_an_inject_form() {
        let t = DockedTranscript {
            title: "remote work".into(),
            turns: vec![DockedTurn {
                user: "hi".into(),
                assistant: "STUB_REPLY ok".into(),
            }],
        };
        let html = dock_panel(&http("laptop-b"), "conv-123", &t, "tok");
        assert!(html.contains("mirror + inject"));
        assert!(html.contains("STUB_REPLY ok"));
        assert!(html.contains("hx-post=\"/dock/inject?peer=laptop-b&conv=conv-123\""));
        assert!(
            html.contains("conv-123@laptop-b"),
            "addressed as session@host"
        );
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 11:25 EST | Date: 2026-12-26
