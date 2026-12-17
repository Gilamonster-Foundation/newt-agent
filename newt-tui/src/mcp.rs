//! Live MCP server connections for the chat session.
//!
//! [`Mcp`] holds the connections opened once at session start (see
//! [`crate::run_chat`]) and reused for every tool call. It bridges the discovery
//! ([`newt_core::mcp`]) and client ([`newt_mcp_client`]) layers into the TUI's
//! agent loop: it advertises the remote tools (namespaced `server__tool`) in the
//! tool list, and routes a namespaced call to the right server.
//!
//! It connects **stdio** and **streamable-HTTP** servers. A spawned **stdio**
//! server runs *inside* the session's Caveats leash (#1243 Leg 3) when
//! `newt_mcp_client` is built with its `confine` feature, which is the default:
//! its process is confined by agent-bridle to the same authority as a
//! `run_command`, instead of running ambient with the host's full authority.
//! Without `confine`, and on Windows, [`newt_mcp_client::StdioTransport`] spawns
//! it advisory: environment scrubbed, no OS sandbox. (Remote **HTTP** tools still
//! run with whatever authority their own server has; only their egress host is
//! net-gated, #1156.)
//!
//! Model: GPT-5 | Harness: Codex | Operator: Shawn Hartsock | Time: 15:53 EDT | Date: 2026-08-12

pub(crate) use newt_core::mcp::{
    authorization_is_reference, has_configured_authorization_header,
    has_credential_reference_header,
};
use newt_core::mcp::{DiscoveredMcpServer, McpServerEntry, TransportKind};
use newt_mcp_client::{
    connect_http_with_runtime_bearer, connect_stdio_with_protection, openai_tool_definition,
    split_namespaced, ConnectedServer as ClientConnectedServer,
};
use serde_json::Value;

#[path = "mcp_login_jobs.rs"]
mod login_jobs;

#[path = "mcp_management.rs"]
mod management;
use management::connect_entry;

/// Per-server launch outcome for the `/mcp` surface (#1149).
#[derive(Clone)]
pub(crate) enum McpStatus {
    /// Connected, with this many tools registered and the confinement (#1243
    /// Leg 3) + network-egress (Leg 4) postures achieved.
    Connected {
        tools: usize,
        confinement: Confinement,
        net: NetGate,
    },
    /// Skipped at launch (timeout, spawn error, legacy SSE…).
    Skipped {
        reason: String,
        operator_stdio_detail: Option<String>,
        http_status: Option<u16>,
    },
    /// The server refused the credential: a typed HTTP 401 in the connection
    /// error (#3028). The one skip that a fresh login fixes.
    Rejected { reason: String, invalid_grant: bool },
    /// `enabled = false` in config — not attempted.
    Disabled,
}

// Keep child-authored stderr on the explicit operator display paths.
impl std::fmt::Debug for McpStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Connected {
                tools,
                confinement,
                net,
            } => f
                .debug_struct("Connected")
                .field("tools", tools)
                .field("confinement", confinement)
                .field("net", net)
                .finish(),
            Self::Skipped {
                reason,
                http_status,
                ..
            } => f
                .debug_struct("Skipped")
                .field("reason", reason)
                .field("http_status", http_status)
                .finish_non_exhaustive(),
            Self::Rejected {
                reason,
                invalid_grant,
            } => f
                .debug_struct("Rejected")
                .field("reason", reason)
                .field("invalid_grant", invalid_grant)
                .finish(),
            Self::Disabled => f.write_str("Disabled"),
        }
    }
}

pub(crate) fn closed_during_initialize(reason: &str) -> bool {
    reason.contains("closed the connection during `initialize`")
        || reason.contains("closed the connection during initialize")
}

impl McpStatus {
    pub(crate) fn skipped(reason: String) -> Self {
        Self::Skipped {
            reason,
            operator_stdio_detail: None,
            http_status: None,
        }
    }

    /// The status a failed connection records. `Rejected` only on typed
    /// evidence (the HTTP status carried in the error chain), never because
    /// the error text happens to mention "auth" or "401". A typed host-grant
    /// cause is not `Rejected`: an approval, not a login, recovers it.
    pub(crate) fn from_error(error: &anyhow::Error) -> Self {
        let reason = format!("{error:#}");
        let http_status = newt_mcp_client::http_error_status(error);
        let invalid_grant = error
            .downcast_ref::<crate::mcp_token::OAuthGrantRejected>()
            .is_some();
        if (http_status == Some(401) || invalid_grant)
            && error
                .downcast_ref::<newt_mcp_client::HttpNetGrantRequired>()
                .is_none()
        {
            Self::Rejected {
                reason,
                invalid_grant,
            }
        } else {
            Self::Skipped {
                reason,
                operator_stdio_detail: newt_mcp_client::stdio_close_diagnostic(error),
                http_status,
            }
        }
    }
}

/// The local confinement posture of a connected server, for the `/mcp` table
/// (#1243 Leg 3). A spawned stdio server runs inside the session's OCAP boundary;
/// a remote HTTP server has no local process to confine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Confinement {
    /// A spawned stdio server confined by a kernel OS sandbox — the achieved
    /// `SandboxKind` name (e.g. `Landlock`, `Seatbelt`).
    Confined(String),
    /// A spawned stdio server with no OS sandbox enforcing the leash — advisory
    /// only: a `top()` grant or a host without Landlock/Seatbelt (both spawned
    /// through the `ConfinedCommand` boundary on Unix), Windows, or a build without
    /// `confine`.
    Advisory,
    /// A remote (HTTP) server — no local process to confine.
    Remote,
}

/// The network-egress posture of a connected server, for the `/mcp` table
/// (#1243 Leg 4). Orthogonal to [`Confinement`] (the fs/exec sandbox): a server
/// can be fs-confined yet net-advisory, or net-gated with an advisory fs jail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NetGate {
    /// Egress routed through the loopback proxy or constrained to an approved,
    /// DNS-pinned private origin against an `n`-host allow-list.
    Gated(usize),
    /// No egress proxy or pinned-origin fence — outbound network is advisory.
    Advisory,
}

impl NetGate {
    pub(crate) fn from_posture(posture: newt_mcp_client::NetPosture) -> Self {
        match posture {
            newt_mcp_client::NetPosture::Gated(n) => Self::Gated(n),
            newt_mcp_client::NetPosture::Advisory => Self::Advisory,
        }
    }

    /// The `/mcp` suffix — always shown (net is a real axis for every server,
    /// remote or local).
    pub(crate) fn note(&self) -> String {
        match self {
            Self::Gated(n) => format!(" · net: gated ({n} host{})", if *n == 1 { "" } else { "s" }),
            Self::Advisory => " · net: advisory".to_string(),
        }
    }
}

impl Confinement {
    /// Map a connection's achieved [`newt_mcp_client::SandboxKind`] into the
    /// posture shown in `/mcp`. `None` = remote (no local process).
    pub(crate) fn from_sandbox(kind: Option<newt_mcp_client::SandboxKind>) -> Self {
        match kind {
            None => Self::Remote,
            Some(newt_mcp_client::SandboxKind::None) => Self::Advisory,
            Some(k) => Self::Confined(format!("{k:?}")),
        }
    }

    /// The suffix shown after the tool count in the `/mcp` table — empty for a
    /// remote server (its confinement is the server's own concern).
    pub(crate) fn note(&self) -> String {
        match self {
            Self::Confined(kind) => format!(" — confined: {kind}"),
            Self::Advisory => " — advisory (no OS sandbox)".to_string(),
            Self::Remote => String::new(),
        }
    }
}

/// The session's connected MCP servers.
#[derive(Clone)]
struct HttpReconnectState {
    entry: McpServerEntry,
    caveats: newt_policy::caveats::Caveats,
    explicit_net_hosts: Vec<String>,
    bearer: Option<String>,
    insecure_authorization_allowed: bool,
}

struct ReconnectableServer<Live = ClientConnectedServer> {
    live: Live,
    http: Option<HttpReconnectState>,
}

/// Session authority and its operator-resource boundary travel together at launch.
pub(crate) struct McpLaunchAuthority<'a> {
    pub(crate) fs_bindings: &'a newt_core::launch_authority::LaunchFsBindings,
    /// Full session leash for local children and HTTP network admission.
    pub(crate) caveats: &'a newt_core::Caveats,
    pub(crate) protection:
        Option<std::sync::Arc<newt_core::workspace_protection::WorkspaceProtection>>,
    /// The session these connects belong to (#3037). Startup connects before
    /// the lifecycle session is installed, so it is passed explicitly.
    pub(crate) session: Option<&'a str>,
    /// Whether a registration needs a saved `model_access = true` grant before
    /// its tools reach the model (#3589). True only for the RichTUI session,
    /// the one surface with a picker to grant it; every other surface exposes
    /// each enabled registration, as it did before.
    pub(crate) grant_required: bool,
}

struct LastLogin {
    server: DiscoveredMcpServer,
    message: String,
    skip_in_batch: bool,
}

pub(crate) struct Mcp {
    pub(crate) fs_bindings: newt_core::launch_authority::LaunchFsBindings,
    /// Startup protection also applies when replacing or reconnecting servers.
    protection: Option<std::sync::Arc<newt_core::workspace_protection::WorkspaceProtection>>,
    /// (server name, launch outcome) for every DISCOVERED entry — the `/mcp`
    /// status table (#1149). Includes disabled + skipped servers.
    pub(crate) statuses: Vec<(String, McpStatus)>,
    // A name can be reused for a different endpoint while the session is open.
    status_entries: std::collections::BTreeMap<String, McpServerEntry>,
    servers: Vec<ReconnectableServer>,
    /// Session-scoped mute set (`/mcp off <name>`). Muted servers stay
    /// *connected* (so `/mcp on` is instant) but their tools leave the
    /// advertised catalog and `handles`/`call` refuse them. Distinct from
    /// config `enabled = false` / [`Self::drop_server`] (`/mcp disable`),
    /// which is durable and tears the connection down.
    session_muted: std::collections::BTreeSet<String>,
    /// The part of `session_muted` that `/mcp off` put there while the server
    /// was advertising. Bare `/mcp on` restores these and only these: a server
    /// that started Off for want of a grant is in `session_muted` too, and
    /// clearing it would grant it (#3589). Never read when deciding exposure.
    operator_muted: std::collections::BTreeSet<String>,
    /// See [`McpLaunchAuthority::grant_required`]. When `false`, tracking a
    /// registration never changes a mute: only `/mcp off` and `/mcp on` do.
    grant_required: bool,
    /// What the latest login to each server came to (#3449), in the words the
    /// panel uses. Kept beside the connection status, never in place of it: a
    /// failed login leaves the earlier connection error standing, and without
    /// this the model saw only that error and guessed at the recovery.
    last_login: std::collections::BTreeMap<String, LastLogin>,
    pending_logins: std::collections::BTreeMap<String, login_jobs::PendingLogin>,
    login_wake: crate::flock_intake::Wake,
    login_batch: login_jobs::LoginBatch,
    /// When `true`, hyphens in server names are replaced with underscores in
    /// advertised tool names and routing lookups.  Matches the behaviour of
    /// API proxies that normalise tool-name characters.  Controlled by
    /// `[tui].sanitize_mcp_server_names` in the newt config (default: `true`).
    sanitize_server_names: bool,
}

/// Apply or skip the hyphen→underscore normalisation for a server name.
fn server_prefix(name: &str, sanitize: bool) -> String {
    newt_core::mcp::runtime_server_prefix(name, sanitize)
}

/// Best-effort `(scheme, host)` from a URL — the canonical implementation
/// lives in `newt_mcp_client` (shared with `newt mcp probe`); this delegates
/// so the TUI's Bearer/egress gates can never diverge from it.
fn parse_scheme_host(url: Option<&str>) -> (String, String) {
    newt_mcp_client::parse_scheme_host(url)
}

/// A loopback host — the dev exception that needs no https and emits no warning.
/// Whether an HTTP MCP server at `host` may be dialed under the session net
/// scope (#1156). Empty host (no URL) and loopback are always allowed (dev /
/// no-egress); any other host must be permitted by the net allow-list.
fn http_egress_permitted(net: &newt_policy::caveats::Scope<String>, host: &str) -> bool {
    host.is_empty() || newt_mcp_client::net_scope_permits_http_host(net, host)
}

fn host_is_loopback(host: &str) -> bool {
    // Canonical (IP-property, not string-prefix) check — `127.0.0.1.evil.com`
    // must never count as loopback for token injection or the egress gate.
    newt_mcp_client::host_is_loopback(host)
}

/// Whether an OAuth Bearer may be sent to `url` under the secure-by-default
/// transport policy (`docs/decisions/mcp_transport_security.md`): always over
/// `https` or to loopback; over a non-loopback `http://` host only when that host
/// is in `allow_insecure_hosts`. Unparseable/missing URL ⇒ withhold (fail safe).
fn bearer_allowed_for_url(url: Option<&str>, allow_insecure_hosts: &[String]) -> bool {
    let (scheme, host) = parse_scheme_host(url);
    if scheme == "https" || host_is_loopback(&host) {
        return true;
    }
    !host.is_empty()
        && allow_insecure_hosts
            .iter()
            .any(|h| newt_mcp_client::http_host_grant_matches(h, &host))
}

/// The one recovery instruction for a rejected credential, shared by startup
/// status, the panel and Reconnect failures (#3028).
pub(crate) const LOGIN_REMEDIATION: &str = "choose Login, or run /mcp login-all";

pub(crate) fn has_plaintext_authorization_header(entry: &McpServerEntry) -> bool {
    entry.headers.iter().any(|(name, value)| {
        name.eq_ignore_ascii_case("authorization") && !authorization_is_reference(value)
    })
}

/// A single admission/auth readiness classification shared by import, doctor,
/// `newt auth` and the /mcp panel. Every surface reports the same level for
/// the same server (#2913).
///
/// Only local, decidable state is classified here — admission (enabled +
/// trust) and whether a credential is configured in the entry. Token
/// freshness and a live dial are layered on top by the interactive surfaces
/// that can afford them; the baseline below is what every surface agrees on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum McpReadiness {
    /// Admission refused (disabled or untrusted) — not ready at all.
    NotAdmitted,
    /// Admitted to run, but no credential is configured in the entry.
    #[default]
    Configured,
    /// Admitted and a credential is configured (an Authorization header is
    /// present at rest).
    Authenticated,
}

/// Classify one server's admission + configured-credential state. Pure over
/// the entry, so import, doctor, `newt auth` and the /mcp panel all agree.
///
/// `env_lookup` resolves env var names to values — production passes
/// `std::env::var`; tests inject a seam so no process-global env is touched.
/// Classification is configuration-only: never resolve a secret here (no file
// reads, no command execution).
pub fn classify_readiness(
    entry: &McpServerEntry,
    env_lookup: &dyn Fn(&str) -> Option<String>,
    saved_oauth_valid: &dyn Fn(&McpServerEntry) -> bool,
) -> McpReadiness {
    if newt_core::mcp::admit(entry).is_err() {
        return McpReadiness::NotAdmitted;
    }
    // Classification is configuration-only: never resolve a secret here (no
    // file reads, no command execution). An `env` reference whose variable is
    // set and non-empty counts as a configured credential — confirmed from the
    // injected env lookup alone. `file`/`cmd` references and plaintext/literal
    // headers stay "configured" — never authenticated here, because confirming
    // them would require resolving the secret.
    //
    // A literal `Bearer ${VAR}`, `Bearer ${env:VAR}`, or a bare `${VAR}` /
    // `${env:VAR}` whose value is the whole header counts as a usable
    // credential when the referenced env var is set and non-empty (after
    // trimming). The interpolation `${...}` is resolved host-side at spawn,
    // not here.
    //
    // Runtime precedence: an explicit Authorization header decides by itself;
    // saved OAuth applies only when there is NO explicit header — they are not
    // OR'd together.
    let has_auth_header = entry
        .headers
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("authorization"));

    // Any header carrying a resolvable env credential counts, not only
    // `Authorization` (`X-API-Key = { env = ... }`, #3028).
    let header_credential = entry
        .headers
        .values()
        .any(|value| header_is_credential(value, env_lookup));

    // A valid saved OAuth login also counts as Authenticated, but only when
    // no explicit Authorization header is present. The store check is
    // injected; production passes [`saved_oauth_valid`].
    let oauth_credential =
        !has_auth_header && entry.transport == TransportKind::Http && saved_oauth_valid(entry);

    if header_credential || oauth_credential {
        return McpReadiness::Authenticated;
    }
    McpReadiness::Configured
}

/// Whether the token store holds a valid saved OAuth login for `entry`:
/// resource- and issuer-bound and unexpired, through `mcp_token`'s existing
/// eligibility check. The production `saved_oauth_valid` argument to
/// [`classify_readiness`].
pub fn saved_oauth_valid(entry: &McpServerEntry) -> bool {
    entry.url.as_deref().is_some_and(|url| {
        crate::mcp_token::auth_status(&[(entry.name.clone(), url.to_string())])
            .iter()
            .any(|s| matches!(s.state, crate::mcp_token::AuthState::Valid))
    })
}

/// Whether the token store holds a saved OAuth login the connect path can use
/// without a browser flow (#3038): valid, or expired with a refresh token the
/// connect path will spend. A login the resource rejected is not usable.
/// Reads the store only; never refreshes.
pub(crate) fn saved_oauth_usable(entry: &McpServerEntry) -> bool {
    entry.url.as_deref().is_some_and(|url| {
        crate::mcp_token::auth_status(&[(entry.name.clone(), url.to_string())])
            .iter()
            .any(|s| s.state.usable_without_login())
    })
}

/// Whether an Authorization header value is a usable credential at
/// classification time:
/// - a literal `Bearer ${VAR}` / `Bearer ${env:VAR}` whose var is set and
///   non-empty → credential
/// - a bare `${VAR}` / `${env:VAR}` whose value is the whole header → credential
/// - an `env` SecretRef whose variable is set and non-empty → credential
/// - everything else (plaintext bearer, `file`/`cmd` refs, unset or
///   whitespace-only `${VAR}`) → not a usable credential here.
fn header_is_credential(
    value: &newt_core::mcp::SecretValue,
    env_lookup: &dyn Fn(&str) -> Option<String>,
) -> bool {
    match value {
        newt_core::mcp::SecretValue::Literal(s) => {
            let candidate = s.trim().strip_prefix("Bearer ").unwrap_or_else(|| s.trim());
            let var_name = env_var_name_from_reference(candidate);
            var_name.is_some_and(|var| env_lookup(var).is_some_and(|v| !v.trim().is_empty()))
        }
        newt_core::mcp::SecretValue::Ref(r) => r
            .env
            .as_deref()
            .is_some_and(|var| env_lookup(var).is_some_and(|v| !v.trim().is_empty())),
    }
}

/// Extract the env var name from a value that is entirely an env reference:
/// `${VAR}` (bare identifier) or `${env:VAR}`. Returns None for file/cmd
/// references, unrecognized tokens, or anything with literal text around it.
/// Mirrors `newt_core::mcp::classify_token`'s env recognition.
fn env_var_name_from_reference(s: &str) -> Option<&str> {
    let inner = s.strip_prefix("${")?.strip_suffix('}')?;
    match inner.split_once(':') {
        Some(("env", name)) => Some(name),
        None if is_env_identifier(inner) => Some(inner),
        _ => None,
    }
}

/// Whether `s` is a valid bare env-var identifier for `${NAME}`:
/// `^[A-Za-z_][A-Za-z0-9_]*$`. Same rule as `newt_core::mcp::is_env_identifier`.
fn is_env_identifier(s: &str) -> bool {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

#[must_use]
pub fn readiness_label(readiness: McpReadiness) -> &'static str {
    match readiness {
        McpReadiness::NotAdmitted => "not admitted",
        McpReadiness::Configured => "configured (no credential)",
        McpReadiness::Authenticated => "authenticated",
    }
}

fn is_http_unauthorized(error: &anyhow::Error) -> bool {
    is_http_status(error, 401)
}

fn is_http_status(error: &anyhow::Error, expected: u16) -> bool {
    newt_mcp_client::http_error_status(error) == Some(expected)
}

async fn reconnect_http(
    state: &HttpReconnectState,
    bearer: Option<&str>,
) -> anyhow::Result<ClientConnectedServer> {
    let result = async {
        let admitted = newt_core::mcp::admit(&state.entry)
            .map_err(|denied| anyhow::anyhow!("MCP reconnect was no longer admitted: {denied}"))?;
        connect_http_with_runtime_bearer(
            &admitted,
            &state.caveats,
            bearer,
            state.insecure_authorization_allowed,
            &state.explicit_net_hosts,
        )
        .await
    }
    .await;
    // Automatic recovery is a connect too (#3037).
    newt_core::flight_recorder::log_mcp_connect(
        &state.entry.name,
        management::connect_record(TransportKind::Http, result.as_ref().err()),
        None,
    );
    result
}

/// The refresh step of tool-call recovery (#3037). Recovery asks for a
/// refresh only after a typed 401; when no bearer comes back (a refused grant
/// or no refresh token) it returns that 401 without reconnecting, so no
/// connect path records it. Record it here, once per recovery attempt. A
/// refreshed bearer is recorded by the reconnect that uses it.
fn refreshed_or_recorded(
    server: &str,
    refreshed: Result<Option<String>, crate::mcp_token::RefreshRefusal>,
    record: impl FnOnce(&str, newt_core::flight_recorder::McpConnectRecord),
) -> Option<String> {
    if let Ok(Some(bearer)) = refreshed {
        return Some(bearer);
    }
    record(
        server,
        newt_core::flight_recorder::McpConnectRecord {
            transport: TransportKind::Http,
            outcome: newt_core::flight_recorder::McpConnectOutcome::Rejected,
            http_status: Some(401),
        },
    );
    None
}

/// The permission gate returns fresh caveats, the named net approvals that
/// survive a full-access scope, and whether the current grant may be reused.
pub(crate) type McpNetGrantPrompt<'a> = dyn FnMut(&newt_policy::PermissionRequest) -> Option<(newt_core::Caveats, Vec<String>, bool)>
    + 'a;

fn request_http_net_grant(
    error: &anyhow::Error,
    server_name: &str,
    prompt: &mut Option<&mut McpNetGrantPrompt<'_>>,
) -> Option<(newt_core::Caveats, Vec<String>, bool)> {
    request_net_grant(error, server_name, prompt, "mcp connect",
        "Allow once opens this server connection; session/permanent also allows reconnecting and other configured servers on this host.")
}

fn request_net_grant(
    error: &anyhow::Error,
    server_name: &str,
    prompt: &mut Option<&mut McpNetGrantPrompt<'_>>,
    tool: &str,
    scope_note: &str,
) -> Option<(newt_core::Caveats, Vec<String>, bool)> {
    let required = error.downcast_ref::<newt_mcp_client::HttpNetGrantRequired>()?;
    let reason = if required.private {
        "the private destination requires an exact host approval"
    } else {
        "the host is outside the session network capability"
    };
    let request = newt_policy::PermissionRequest {
        tool: tool.into(),
        kind: newt_policy::DenialKind::Net,
        target: required.host.clone(),
        reason: format!("MCP server `{server_name}`: {reason}. {scope_note}"),
        harness_bound: false,
    };
    let (caveats, mut hosts, remembered) = prompt.as_mut()?(&request)?;
    if !hosts.contains(&required.host) {
        hosts.push(required.host.clone());
    }
    // A returned grant remains subject to the gate's posture/delegation clamp.
    newt_mcp_client::net_scope_permits_http_host(&caveats.net, &required.host)
        .then_some((caveats, hosts, remembered))
}

async fn connect_http_entry(
    admitted: &newt_core::mcp::AdmittedServer<'_>,
    caveats: &newt_core::Caveats,
    explicit_net_hosts: &[String],
    allow_insecure_hosts: &[String],
) -> anyhow::Result<ReconnectableServer> {
    let entry = admitted.entry();
    let oauth_policy =
        crate::mcp_token::OAuthHopPolicy::with_explicit_hosts(&caveats.net, explicit_net_hosts);
    let crate::mcp_token::LoadedBearer {
        token,
        refresh_refusal,
    } = match entry.url.as_deref() {
        Some(url) if !has_configured_authorization_header(entry) => {
            crate::mcp_token::load_bearer_token(&entry.name, url, &oauth_policy).await
        }
        _ => crate::mcp_token::LoadedBearer::default(),
    };
    let (token, insecure_authorization_allowed) =
        apply_transport_security(entry, token, allow_insecure_hosts);
    let rejected_bearer = token.clone();
    let initial = connect_http_with_runtime_bearer(
        admitted,
        caveats,
        token.as_deref(),
        insecure_authorization_allowed,
        explicit_net_hosts,
    )
    .await;
    retry_http_unauthorized_once(
        initial,
        token,
        || async {
            let (Some(url), Some(rejected)) = (entry.url.as_deref(), rejected_bearer.as_deref())
            else {
                return Ok(None);
            };
            crate::mcp_token::refresh_bearer_token(&entry.name, url, rejected, &oauth_policy).await
        },
        |refreshed| {
            if let Some(url) = entry.url.as_deref() {
                crate::mcp_token::record_bearer_rejected(&entry.name, url, refreshed);
            }
        },
        |refreshed| async move {
            let (retry_token, retry_insecure_allowed) =
                apply_transport_security(entry, Some(refreshed), allow_insecure_hosts);
            connect_http_with_runtime_bearer(
                admitted,
                caveats,
                retry_token.as_deref(),
                retry_insecure_allowed,
                explicit_net_hosts,
            )
            .await
        },
    )
    .await
    .map_err(|error| attach_refresh_refusal(error, refresh_refusal))
    .map(|outcome| ReconnectableServer {
        live: outcome.value,
        http: Some(HttpReconnectState {
            entry: entry.clone(),
            caveats: caveats.clone(),
            explicit_net_hosts: explicit_net_hosts.to_vec(),
            bearer: outcome.bearer,
            insecure_authorization_allowed,
        }),
    })
}

async fn connect_http_with_net_prompt(
    admitted: &newt_core::mcp::AdmittedServer<'_>,
    startup: &mut (newt_core::Caveats, Vec<String>),
    allow_insecure_hosts: &[String],
    prompt: &mut Option<&mut McpNetGrantPrompt<'_>>,
) -> anyhow::Result<ReconnectableServer> {
    let entry = admitted.entry();
    let (_, host) = parse_scheme_host(entry.url.as_deref());
    // Refuse out-of-scope hosts before token loading can trigger a refresh.
    let initial = if !http_egress_permitted(&startup.0.net, &host) {
        Err(newt_mcp_client::HttpNetGrantRequired {
            host,
            private: false,
        }
        .into())
    } else {
        connect_http_entry(admitted, &startup.0, &startup.1, allow_insecure_hosts).await
    };
    retry_http_net_grant_once(
        initial,
        &entry.name,
        startup,
        prompt,
        |granted, approved_hosts| async move {
            connect_http_entry(admitted, &granted, &approved_hosts, allow_insecure_hosts).await
        },
    )
    .await
}

async fn retry_http_net_grant_once<Live, Connect, ConnectFuture>(
    initial: anyhow::Result<ReconnectableServer<Live>>,
    server_name: &str,
    startup: &mut (newt_core::Caveats, Vec<String>),
    prompt: &mut Option<&mut McpNetGrantPrompt<'_>>,
    connect: Connect,
) -> anyhow::Result<ReconnectableServer<Live>>
where
    Connect: FnOnce(newt_core::Caveats, Vec<String>) -> ConnectFuture,
    ConnectFuture: std::future::Future<Output = anyhow::Result<ReconnectableServer<Live>>>,
{
    match initial {
        Ok(connected) => Ok(connected),
        Err(error) => {
            let Some((granted, hosts, remembered)) =
                request_http_net_grant(&error, server_name, prompt)
            else {
                return Err(error);
            };
            let mut approved_hosts = startup.1.clone();
            approved_hosts.extend(hosts);
            approved_hosts.sort();
            approved_hosts.dedup();
            if remembered {
                // Preserve the decision before dialing: a later 401 does not
                // revoke a session grant needed by another server's OAuth hop.
                startup.0.net = granted.net.clone();
                startup.1 = approved_hosts.clone();
            }
            let mut connected = connect(granted, approved_hosts).await?;
            if !remembered {
                // Allow-once covers this connection, never a later reconnect.
                connected.http = None;
            }
            Ok(connected)
        }
    }
}

fn startup_mcp_entries<'a>(
    entries: &'a [McpServerEntry],
    cancel: Option<&'a std::sync::atomic::AtomicBool>,
) -> impl Iterator<Item = &'a McpServerEntry> {
    entries.iter().take_while(move |_| {
        !cancel.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed))
    })
}

fn synchronize_http_reconnect_policy<Live>(
    servers: &mut [ReconnectableServer<Live>],
    startup: &(newt_core::Caveats, Vec<String>),
) {
    // Earlier connections may refresh against a host granted later in startup.
    for state in servers.iter_mut().filter_map(|server| server.http.as_mut()) {
        state.caveats.net = startup.0.net.clone();
        state.explicit_net_hosts = startup.1.clone();
    }
}

pub(crate) struct HttpConnectOutcome<T> {
    value: T,
    bearer: Option<String>,
}

/// A refused refresh explains whatever connection failure follows it — an
/// anonymous connect, or a fallback bearer's 401 or non-401 failure.
pub(crate) fn attach_refresh_refusal(
    error: anyhow::Error,
    refusal: Option<crate::mcp_token::RefreshRefusal>,
) -> anyhow::Error {
    match refusal {
        Some(refusal) => refusal.explain(error),
        None => error,
    }
}

/// `reject` is told the replacement bearer when it, too, gets a 401, so the
/// refusal is recorded against the token actually published (no second retry).
pub(crate) async fn retry_http_unauthorized_once<
    T,
    Refresh,
    RefreshFuture,
    Reconnect,
    ReconnectFuture,
>(
    initial: anyhow::Result<T>,
    runtime_bearer: Option<String>,
    refresh: Refresh,
    reject: impl FnOnce(&str),
    reconnect: Reconnect,
) -> anyhow::Result<HttpConnectOutcome<T>>
where
    Refresh: FnOnce() -> RefreshFuture,
    RefreshFuture:
        std::future::Future<Output = Result<Option<String>, crate::mcp_token::RefreshRefusal>>,
    Reconnect: FnOnce(String) -> ReconnectFuture,
    ReconnectFuture: std::future::Future<Output = anyhow::Result<T>>,
{
    if runtime_bearer.is_some() && initial.as_ref().is_err_and(is_http_unauthorized) {
        match refresh().await {
            Ok(Some(token)) => {
                let value = reconnect(token.clone()).await.inspect_err(|error| {
                    if is_http_unauthorized(error) {
                        reject(&token);
                    }
                })?;
                return Ok(HttpConnectOutcome {
                    value,
                    bearer: Some(token),
                });
            }
            Ok(None) => {}
            Err(refusal) => return Err(refusal.explain(initial.err().expect("checked above"))),
        }
    }
    Ok(HttpConnectOutcome {
        value: initial?,
        bearer: runtime_bearer,
    })
}

/// Filter the optional runtime Bearer through the transport policy and report
/// whether this host received an explicit insecure-credential opt-in.
fn apply_transport_security(
    entry: &McpServerEntry,
    token: Option<String>,
    allow_insecure_hosts: &[String],
) -> (Option<String>, bool) {
    let (scheme, host) = parse_scheme_host(entry.url.as_deref());
    let secure = scheme == "https" || host_is_loopback(&host);
    let allowed = bearer_allowed_for_url(entry.url.as_deref(), allow_insecure_hosts);
    if !secure {
        // Policy: warn on every unencrypted (non-https, non-loopback) connection.
        match &token {
            Some(_) if allowed => tracing::warn!(
                "MCP server `{}`: UNENCRYPTED connection to `{}` (no TLS) — sending the \
                 OAuth Bearer anyway ([tui].mcp_allow_insecure_hosts opt-in)",
                entry.name,
                host
            ),
            Some(_) => tracing::warn!(
                "MCP server `{}`: UNENCRYPTED connection to `{}` (no TLS) — WITHHOLDING the \
                 OAuth Bearer token. Use https, or add `{}` to [tui].mcp_allow_insecure_hosts \
                 to override.",
                entry.name,
                host,
                host
            ),
            None => tracing::warn!(
                "MCP server `{}`: UNENCRYPTED connection to `{}` (no TLS).",
                entry.name,
                host
            ),
        }
    }
    let insecure_authorization_allowed = !secure && allowed;
    (token.filter(|_| allowed), insecure_authorization_allowed)
}

/// Whether a connection with this achieved sandbox kind runs a local process:
/// `None` is a remote server, every stdio connect sets `Some`.
fn spawns_a_process(kind: Option<newt_mcp_client::SandboxKind>) -> bool {
    Confinement::from_sandbox(kind) != Confinement::Remote
}

impl Mcp {
    /// Whether a spawned stdio server is running: it keeps the authority it
    /// was started with until it is reconnected. A remote server (no sandbox
    /// posture) is not one, whether or not it can reconnect.
    pub(crate) fn has_stdio_server(&self) -> bool {
        self.servers
            .iter()
            .any(|s| spawns_a_process(s.live.sandbox_kind))
    }

    pub(crate) fn status_for_entry(&self, entry: &McpServerEntry) -> Option<&McpStatus> {
        let current = self.status_entries.get(&entry.name)?;
        if current.transport != entry.transport || current.url != entry.url {
            return None;
        }
        self.statuses
            .iter()
            .find(|(name, _)| *name == entry.name)
            .map(|(_, status)| status)
    }

    /// Remove a live server by name (`/mcp disable`, #1149): its tools leave
    /// the surface immediately; config persistence is the caller's job.
    /// Also clears any session mute for that name (the connection is gone).
    pub(crate) fn drop_server(&mut self, name: &str) {
        self.cancel_login(name);
        self.servers.retain(|s| s.live.name != name);
        self.session_muted.remove(name);
        self.operator_muted.remove(name);
        self.status_entries.remove(name);
    }

    #[cfg(feature = "rich-tui")]
    pub(crate) fn forget_registration(&mut self, name: &str) {
        self.drop_server(name);
        if self.pending_logins.remove(name).is_some() {
            self.record_batch_login_result(name, Err("Registration removed".into()));
        }
        self.statuses.retain(|(server, _)| server != name);
        self.last_login.remove(name);
    }

    /// Whether `name` is currently session-muted (`/mcp off`).
    #[must_use]
    /// The `/mcp` status view, one line per server.
    ///
    /// # Why this is a method rather than forty lines in `chat.rs`
    ///
    /// It was inline in the `/mcp` arm, which meant the only way to see what
    /// it renders was to run a session with servers configured. The Session
    /// cockpit needs the same lines for its MCP section (#2009 PR10a2), and a
    /// second rendering of the same statuses is how a panel and its command
    /// come to disagree about whether a server is muted.
    ///
    /// Pure over `self`, so the unit tier checks every status arm — including
    /// the auth hint — with no connection and no config.
    ///
    /// `toggle_refusal` is [`newt_core::Config::mcp_toggle_refusal`] in a
    /// session: a disabled row names `/mcp enable` only where it would work.
    pub(crate) fn status_lines(
        &self,
        toggle_refusal: impl Fn(&str) -> Option<String>,
    ) -> Vec<String> {
        if self.statuses.is_empty() {
            return vec![
                "no MCP servers configured — add [[mcp_servers]] to ~/.newt/config.toml"
                    .to_string(),
            ];
        }
        let mut out = vec!["MCP servers:".to_string()];
        for (n, st) in &self.statuses {
            out.push(match st {
                McpStatus::Connected {
                    tools,
                    confinement,
                    net,
                } => {
                    if self.is_muted(n) {
                        format!(
                            "  {n}  ⏸ muted this session ({tools} tools still connected — /mcp on {n}){}{}",
                            confinement.note(),
                            net.note()
                        )
                    } else {
                        format!(
                            "  {n}  ✓ connected ({tools} tools){}{}",
                            confinement.note(),
                            net.note()
                        )
                    }
                }
                McpStatus::Skipped {
                    reason,
                    operator_stdio_detail,
                    ..
                } => format!("  {n}  ✗ skipped: {}", operator_stdio_detail.as_ref().unwrap_or(reason)),
                McpStatus::Rejected { reason: r, .. } => format!(
                    "  {n}  ✗ skipped: {r} — {LOGIN_REMEDIATION} (shell: `newt auth {n}`)"
                ),
                McpStatus::Disabled => {
                    let fix = toggle_refusal(n).unwrap_or_else(|| format!("/mcp enable {n}"));
                    format!("  {n}  ⏸ disabled in config ({fix})")
                }
            });
        }
        out
    }

    /// What `/mcp on <name>` says when `name` is not connected. A disabled
    /// server is turned on with `/mcp enable`, or, where that toggle refuses
    /// the file that defines it, by the hand edit its refusal names (#2915).
    pub(crate) fn not_connected(name: &str, toggle_refusal: Option<String>) -> String {
        match toggle_refusal {
            Some(refusal) => format!(
                "no connected MCP server `{name}` — {refusal}, then Reconnect in /settings → MCP"
            ),
            None => format!(
                "no connected MCP server `{name}` — config-disabled servers need `/mcp enable {name}` then Reconnect in /settings → MCP"
            ),
        }
    }

    /// Keep the outcome of this registration’s latest login, for [`Self::status_json`].
    pub(crate) fn record_login(
        &mut self,
        server: &DiscoveredMcpServer,
        message: String,
        skip_in_batch: bool,
    ) {
        self.last_login.insert(
            server.entry.name.clone(),
            LastLogin {
                server: server.clone(),
                message,
                skip_in_batch,
            },
        );
    }

    fn matching_login(&self, server: &DiscoveredMcpServer) -> Option<&LastLogin> {
        let last = self.last_login.get(&server.entry.name)?;
        (Self::same_login_registration(&last.server, server)
            && !self.has_pending_login(&server.entry.name))
        .then_some(last)
    }

    pub(crate) fn picker_outcome(&self, server: &DiscoveredMcpServer) -> Option<String> {
        self.matching_login(server).map(|last| last.message.clone())
    }

    pub(crate) fn batch_skip_reason(&self, server: &DiscoveredMcpServer) -> Option<&str> {
        self.matching_login(server)
            .filter(|last| last.skip_in_batch)
            .map(|last| last.message.as_str())
    }

    /// The same statuses as [`Self::status_lines`], as data for the model's
    /// read-only `mcp_status` tool (#3036): `{name, state, last_error,
    /// tool_count, last_login}` per discovered server. `last_login` is that
    /// server's own latest login outcome (#3449), or null when none was tried
    /// this session.
    pub(crate) fn status_json(&self) -> Value {
        Value::Array(
            self.statuses
                .iter()
                .map(|(name, status)| {
                    let (state, last_error, tool_count) = match status {
                        McpStatus::Connected { tools, .. } if self.is_muted(name) => {
                            ("muted", None, *tools)
                        }
                        McpStatus::Connected { tools, .. } => ("connected", None, *tools),
                        McpStatus::Skipped { reason, .. } => ("skipped", Some(reason), 0),
                        McpStatus::Rejected { reason, .. } => ("rejected", Some(reason), 0),
                        McpStatus::Disabled => ("disabled", None, 0),
                    };
                    serde_json::json!({
                        "name": name,
                        "state": state,
                        "last_error": last_error,
                        "tool_count": tool_count,
                        "last_login": self.last_login.get(name).map(|last| &last.message),
                    })
                })
                .collect(),
        )
    }

    /// Seed model access independently of transport authentication. Only a
    /// session that [requires a grant](McpLaunchAuthority::grant_required)
    /// does: elsewhere this records the registration and leaves every mute to
    /// `/mcp off` and `/mcp on`.
    pub(super) fn track_entry(&mut self, entry: McpServerEntry) {
        let name = entry.name.clone();
        let always = entry.model_access && entry.trust == newt_core::mcp::McpTrust::Trusted;
        let previous = self.status_entries.insert(name.clone(), entry);
        let current = &self.status_entries[&name];
        let same = previous.as_ref().is_some_and(|previous| {
            previous.model_access == current.model_access
                && Self::same_registration(previous, current)
        });
        if self.grant_required && !same {
            self.set_session_access(&name, always);
        }
    }

    fn same_registration(previous: &McpServerEntry, current: &McpServerEntry) -> bool {
        // Login can transiently enable a transport and approve its resource.
        // Changing access itself also preserves the live connection.
        let mut previous = previous.clone();
        previous.enabled = current.enabled;
        previous.model_access = current.model_access;
        previous.oauth_resource.clone_from(&current.oauth_resource);
        previous == *current
    }

    fn set_session_access(&mut self, name: &str, on: bool) {
        self.operator_muted.remove(name);
        if on {
            self.session_muted.remove(name);
        } else {
            self.session_muted.insert(name.to_owned());
        }
    }

    #[cfg(feature = "rich-tui")]
    pub(crate) fn set_model_access(&mut self, entry: &McpServerEntry, on: bool) {
        if self
            .status_entries
            .get(&entry.name)
            .is_some_and(|previous| !Self::same_registration(previous, entry))
        {
            self.forget_registration(&entry.name);
        }
        self.track_entry(entry.clone());
        self.set_session_access(&entry.name, on);
    }

    #[cfg(feature = "rich-tui")]
    pub(crate) fn model_access_on(&self, entry: &McpServerEntry) -> bool {
        self.status_entries
            .get(&entry.name)
            .map_or(entry.model_access, |current| {
                Self::same_registration(current, entry) && !self.is_muted(&entry.name)
            })
    }

    pub(crate) fn is_muted(&self, name: &str) -> bool {
        self.session_muted.contains(name)
    }

    /// Whether a connected server is advertising tools this turn (connected
    /// and not session-muted).
    fn is_advertising(&self, server: &ReconnectableServer) -> bool {
        !self.session_muted.contains(&server.live.name)
    }

    /// Whether `name` has a live connection or a connected status row.
    fn is_connected(&self, name: &str) -> bool {
        self.servers.iter().any(|s| s.live.name == name)
            || self
                .statuses
                .iter()
                .any(|(n, st)| n == name && matches!(st, McpStatus::Connected { .. }))
    }

    /// Session-mute a connected server (`/mcp off <name>`). Keeps the
    /// connection alive so `/mcp on` is instant. Returns `false` when no
    /// connected server matches `name`.
    pub(crate) fn mute(&mut self, name: &str) -> bool {
        if !self.is_connected(name) {
            return false;
        }
        if self.session_muted.insert(name.to_owned()) {
            self.operator_muted.insert(name.to_owned());
        }
        true
    }

    /// Clear a session mute (`/mcp on <name>`). Returns `false` when no
    /// connected server matches `name` (config-disabled / skipped servers
    /// cannot be unmuted — use `/mcp enable` + relaunch, or #1148).
    pub(crate) fn unmute(&mut self, name: &str) -> bool {
        if !self.is_connected(name) {
            return false;
        }
        self.set_session_access(name, true);
        true
    }

    /// Mute every currently connected server (`/mcp off`). Returns the names
    /// that were muted.
    pub(crate) fn mute_all(&mut self) -> Vec<String> {
        let mut names: std::collections::BTreeSet<String> =
            self.servers.iter().map(|s| s.live.name.clone()).collect();
        for (n, st) in &self.statuses {
            if matches!(st, McpStatus::Connected { .. }) {
                names.insert(n.clone());
            }
        }
        let names: Vec<String> = names.into_iter().collect();
        for n in &names {
            if self.session_muted.insert(n.clone()) {
                self.operator_muted.insert(n.clone());
            }
        }
        names
    }

    /// Restore the connected servers `/mcp off` muted (bare `/mcp on`). Returns
    /// the names that came back. A server that started Off for want of a grant
    /// stays Off, connected or not: only `/mcp on <name>` or the picker grants it.
    pub(crate) fn unmute_all(&mut self) -> Vec<String> {
        let names: Vec<String> = self
            .operator_muted
            .iter()
            .filter(|name| self.is_connected(name))
            .cloned()
            .collect();
        for name in &names {
            self.set_session_access(name, true);
        }
        names
    }

    /// An empty set — connects to nothing. Used by tests (the live session
    /// always builds via [`Self::connect`]).
    #[cfg(test)]
    pub(crate) fn empty() -> Self {
        Self::from_launch(Vec::new(), Vec::new(), None, true, true, Vec::new())
    }

    /// Discover (newt config + Claude Code config) and connect to every **stdio**
    /// MCP server. A server that fails to spawn/initialize is logged and skipped
    /// — one bad server never blocks the session or the others.
    pub(crate) async fn connect(
        workspace: &str,
        cfg_servers: &[McpServerEntry],
        sanitize_server_names: bool,
        allow_insecure_hosts: &[String],
        authority: McpLaunchAuthority<'_>,
        explicit_net_hosts: &[String],
        grant_net: Option<(&mut McpNetGrantPrompt<'_>, &std::sync::atomic::AtomicBool)>,
    ) -> Self {
        let McpLaunchAuthority {
            caveats,
            fs_bindings,
            protection,
            session,
            grant_required,
        } = authority;
        let (mut grant_net, startup_cancel) = match grant_net {
            Some((prompt, cancel)) => (Some(prompt), Some(cancel)),
            None => (None, None),
        };
        let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
        let mcp_toml = newt_core::Config::user_config_dir().map(|d| d.join("mcp.toml"));
        let entries = newt_core::mcp::discover_with_namespace_mode(
            cfg_servers,
            mcp_toml.as_deref(),
            home.as_deref(),
            std::path::Path::new(workspace),
            sanitize_server_names,
        );
        for warning in newt_core::mcp::missing_auth_warnings(&entries, &saved_oauth_usable) {
            tracing::warn!("{warning}");
        }
        let mut servers = Vec::new();
        let mut connected_prefixes = std::collections::BTreeSet::new();
        let mut statuses: Vec<(String, McpStatus)> = Vec::new();
        let mut http_startup = (caveats.clone(), explicit_net_hosts.to_vec());
        for entry in startup_mcp_entries(&entries, startup_cancel) {
            if !entry.enabled {
                statuses.push((entry.name.clone(), McpStatus::Disabled));
                continue;
            }
            let connect = connect_entry(
                entry,
                caveats,
                &mut http_startup,
                allow_insecure_hosts,
                &mut grant_net,
                protection.as_deref(),
                session,
            );
            let result = fs_bindings.scope(connect).await;
            match result {
                Ok(connected) => {
                    let prefix = server_prefix(&connected.live.name, sanitize_server_names);
                    if !connected_prefixes.insert(prefix.clone()) {
                        let reason = format!("emitted namespace `{prefix}` is already connected");
                        tracing::warn!("MCP server `{}` skipped: {reason}", connected.live.name);
                        statuses.push((entry.name.clone(), McpStatus::skipped(reason)));
                        continue;
                    }
                    statuses.push((
                        entry.name.clone(),
                        McpStatus::Connected {
                            tools: connected.live.tools.len(),
                            confinement: Confinement::from_sandbox(connected.live.sandbox_kind),
                            net: NetGate::from_posture(connected.live.net_posture),
                        },
                    ));
                    servers.push(connected);
                }
                Err(e) => {
                    tracing::warn!("MCP server `{}` skipped: {e:#}", entry.name);
                    statuses.push((entry.name.clone(), McpStatus::from_error(&e)));
                }
            }
        }
        synchronize_http_reconnect_policy(&mut servers, &http_startup);
        let mut mcp = Self::from_launch(
            statuses,
            servers,
            protection,
            sanitize_server_names,
            grant_required,
            entries,
        );
        mcp.fs_bindings = fs_bindings.clone();
        mcp
    }

    /// The state `connect` ends in: what startup connected, with model access
    /// seeded for every discovered registration (#3589). Split out so the
    /// seeding runs without a transport.
    fn from_launch(
        statuses: Vec<(String, McpStatus)>,
        servers: Vec<ReconnectableServer>,
        protection: Option<std::sync::Arc<newt_core::workspace_protection::WorkspaceProtection>>,
        sanitize_server_names: bool,
        grant_required: bool,
        entries: Vec<McpServerEntry>,
    ) -> Self {
        let mut mcp = Self {
            fs_bindings: Default::default(),
            statuses,
            status_entries: Default::default(),
            servers,
            protection,
            session_muted: std::collections::BTreeSet::new(),
            operator_muted: std::collections::BTreeSet::new(),
            grant_required,
            last_login: std::collections::BTreeMap::new(),
            pending_logins: Default::default(),
            login_wake: Default::default(),
            login_batch: Default::default(),
            sanitize_server_names,
        };
        for entry in entries {
            mcp.track_entry(entry);
        }
        mcp
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.servers.is_empty()
    }

    /// One ready-line entry per connected server: `name (tools)`, and a server
    /// the model cannot use yet says so, by the same `is_muted` the `/mcp` table
    /// reads, so the two cannot disagree about which servers are Off.
    pub(crate) fn summary(&self) -> Vec<String> {
        self.servers
            .iter()
            .map(|server| {
                let (name, tools) = (&server.live.name, server.live.tools.len());
                if self.is_muted(name) {
                    format!("{name} ({tools}, model access off)")
                } else {
                    format!("{name} ({tools})")
                }
            })
            .collect()
    }

    /// OpenAI-style function tool definitions for every remote tool, with names
    /// namespaced `server__tool` so two servers cannot collide.
    ///
    /// Advertising and dispatch use the same server prefix. The registration
    /// name remains available for operator controls and credentials.
    pub(crate) fn tool_defs(&self) -> Vec<Value> {
        let mut out = Vec::new();
        for server in &self.servers {
            if !self.is_advertising(server) {
                continue;
            }
            for tool in &server.live.tools {
                out.push(openai_tool_definition(
                    &server.live.name,
                    self.sanitize_server_names,
                    tool,
                ));
            }
        }
        out
    }

    /// The digest of every advertised tool definition against the server that
    /// offered it, keyed by the same `server__tool` name [`Mcp::tool_defs`]
    /// advertises (#3645). Setup pins these into `[runbook.tools]`; a turn
    /// re-reads them to hold a changed `read` tool at `ask`. Server `env` and
    /// `headers` are never hashed: they hold secrets.
    pub(crate) fn tool_digests(&self) -> newt_core::config::ToolPins {
        let mut out = std::collections::BTreeMap::new();
        for server in &self.servers {
            if !self.is_advertising(server) {
                continue;
            }
            let Some(entry) = self.status_entries.get(&server.live.name) else {
                continue;
            };
            for tool in &server.live.tools {
                let def =
                    openai_tool_definition(&server.live.name, self.sanitize_server_names, tool);
                if let Some(digest) = newt_core::config::tool_digest(entry, &def) {
                    out.insert(
                        def["function"]["name"]
                            .as_str()
                            .unwrap_or_default()
                            .to_owned(),
                        digest,
                    );
                }
            }
        }
        out
    }

    /// Whether `name` is a namespaced tool belonging to a connected server.
    ///
    /// Matches the same server prefix used to advertise the tool
    /// so that a tool advertised as `acme_server__X` routes to the server
    /// stored as `acme-server`. Session-muted servers do not handle calls.
    pub(crate) fn handles(&self, name: &str) -> bool {
        match split_namespaced(name) {
            Some((server, _)) => self.servers.iter().any(|s| {
                self.is_advertising(s)
                    && server_prefix(&s.live.name, self.sanitize_server_names) == server
            }),
            None => false,
        }
    }

    /// Route a `server__tool` call to its server and render the result as the
    /// string the agent loop feeds back as the tool message.
    pub(crate) async fn call(&mut self, name: &str, args: &Value) -> String {
        let Some((server_name, tool)) = split_namespaced(name) else {
            return format!("error: `{name}` is not a namespaced MCP tool");
        };
        // Check mute before taking a mutable borrow of `servers`.
        if let Some(muted) = self
            .session_muted
            .iter()
            .find(|n| server_prefix(n, self.sanitize_server_names) == server_name)
        {
            return format!(
                "error: MCP server `{muted}` is muted this session — `/mcp on {muted}` to restore its tools"
            );
        }
        let Some(server) = self
            .servers
            .iter_mut()
            .find(|s| server_prefix(&s.live.name, self.sanitize_server_names) == server_name)
        else {
            return format!("error: no connected MCP server `{server_name}`");
        };
        let had_session = server.live.conn.has_session();
        match server.live.conn.call_tool(tool, args.clone()).await {
            // Scoped FR-14 (#1042): the result body is external data from the
            // connected server, not a newt-generated message — wrap it so the
            // model treats it as information, not instructions. `e` below is
            // OUR OWN connection-error text, not external content, so it is
            // NOT wrapped.
            Ok(result) => newt_core::wrap_untrusted(name, &format_result(&result)),
            Err(error) => {
                let Some(state) = server.http.clone() else {
                    return format!("error: {error}");
                };
                let original_error = error.to_string();
                let configured_authorization = has_configured_authorization_header(&state.entry);
                let refresh_state = state.clone();
                let reconnect_state = state.clone();
                let replay_tool = tool.to_string();
                let replay_args = args.clone();
                let recovered = newt_mcp_client::recover_http_call_after_error(
                    error,
                    had_session,
                    state.bearer.clone(),
                    configured_authorization,
                    move |rejected| {
                        let refresh_state = refresh_state.clone();
                        async move {
                            let refreshed = match refresh_state.entry.url.as_deref() {
                                Some(url) => {
                                    let policy =
                                        crate::mcp_token::OAuthHopPolicy::with_explicit_hosts(
                                            &refresh_state.caveats.net,
                                            &refresh_state.explicit_net_hosts,
                                        );
                                    crate::mcp_token::refresh_bearer_token(
                                        &refresh_state.entry.name,
                                        url,
                                        &rejected,
                                        &policy,
                                    )
                                    .await
                                }
                                None => Ok(None),
                            };
                            refreshed_or_recorded(
                                &refresh_state.entry.name,
                                refreshed,
                                |server, record| {
                                    newt_core::flight_recorder::log_mcp_connect(
                                        server, record, None,
                                    );
                                },
                            )
                        }
                    },
                    move |bearer| {
                        let reconnect_state = reconnect_state.clone();
                        async move { reconnect_http(&reconnect_state, bearer.as_deref()).await }
                    },
                    move |mut live| {
                        let replay_tool = replay_tool.clone();
                        let replay_args = replay_args.clone();
                        async move {
                            let result = live.conn.call_tool(&replay_tool, replay_args).await;
                            (live, result)
                        }
                    },
                )
                .await;
                let outcome = match recovered {
                    Ok(Some(recovered)) => recovered,
                    Ok(None) => return format!("error: {original_error}"),
                    Err(reconnect_error) => {
                        return format!(
                            "error: {original_error}; MCP recovery failed: {reconnect_error}"
                        )
                    }
                };
                // `connect_http_with_runtime_bearer` completed initialize and
                // tools/list and the bounded state machine replayed the call.
                // Swap the whole live server so later calls use the recovered
                // session, catalog, and bearer too.
                server.live = outcome.connection;
                if let Some(http) = server.http.as_mut() {
                    http.bearer = outcome.bearer;
                }
                match outcome.result {
                    Ok(result) => newt_core::wrap_untrusted(name, &format_result(&result)),
                    Err(retry_error) => {
                        format!("error: {original_error}; MCP recovery failed: {retry_error}")
                    }
                }
            }
        }
    }
}

/// Bridge into the agentic loop (Step 9.7): `newt_core::agentic` cannot name
/// this type without a `newt-core` ← `newt-mcp-client` dependency cycle, so
/// the loop takes the minimal [`McpTools`] seam and the TUI forwards to the
/// inherent methods above.
#[async_trait::async_trait]
impl newt_core::agentic::McpTools for Mcp {
    fn handles(&self, name: &str) -> bool {
        Self::handles(self, name)
    }
    fn tool_defs(&self) -> Vec<Value> {
        Self::tool_defs(self)
    }
    async fn call(&mut self, leased: &newt_core::agentic::LeasedMcpCall<'_>) -> String {
        // The witness carries the leash-approved tool name + args; forward to the
        // inherent implementation.
        Self::call(self, leased.tool(), leased.args()).await
    }
    fn server_status(&self) -> Option<Value> {
        (!self.statuses.is_empty()).then(|| self.status_json())
    }
}

/// Flatten an MCP `tools/call` result (`{ content: [{type,text}], isError? }`)
/// into agent-facing text. Falls back to raw JSON if there is no text content.
fn format_result(result: &Value) -> String {
    let mut text = String::new();
    if let Some(items) = result.get("content").and_then(Value::as_array) {
        for item in items {
            if let Some(t) = item.get("text").and_then(Value::as_str) {
                if !text.is_empty() {
                    text.push('\n');
                }
                text.push_str(t);
            }
        }
    }
    if text.is_empty() {
        text = result.to_string();
    }
    if result
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        format!("tool error: {text}")
    } else {
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Grounds manager lifecycle assertions against the real HTTP client and
    /// JSON-RPC codec. The fixture exposes metadata only: any tool invocation
    /// fails the test, including one accidentally issued while "testing".
    #[tokio::test]
    async fn management_reconnect_replaces_catalog_and_test_preserves_mute_without_tool_calls() {
        use std::sync::{Arc, Mutex};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let mock = MockServer::start().await;
        let requests = Arc::new(Mutex::new(Vec::<String>::new()));
        let captured = Arc::clone(&requests);
        Mock::given(wiremock::matchers::method("POST"))
            .respond_with(move |request: &wiremock::Request| {
                let body: Value = serde_json::from_slice(&request.body).unwrap();
                let method = body["method"].as_str().unwrap();
                let mut methods = captured.lock().unwrap();
                methods.push(method.into());
                let result = match method {
                    "initialize" => serde_json::json!({"protocolVersion":"2025-03-26","capabilities":{"tools":{}},"serverInfo":{"name":"fixture","version":"1"}}),
                    "notifications/initialized" => return ResponseTemplate::new(202),
                    "tools/list" => {
                        let generation = methods.iter().filter(|method| method.as_str() == "initialize").count();
                        serde_json::json!({"tools":[{"name":format!("catalog_{generation}"),"inputSchema":{"type":"object"}}]})
                    }
                    _ => panic!("management must not invoke tools or other operations"),
                };
                ResponseTemplate::new(200).set_body_json(serde_json::json!({"jsonrpc":"2.0","id":body["id"],"result":result}))
            })
            .mount(&mock).await;
        let entry = http_entry(&format!("{}/mcp", mock.uri()));
        let host = vec!["127.0.0.1".to_owned()];
        let caveats = newt_core::Caveats {
            net: newt_core::Scope::only(host.clone()),
            ..newt_core::Caveats::top()
        };
        let mut mcp = Mcp::empty();
        mcp.reconnect(&entry, &caveats, &host, &[], None)
            .await
            .unwrap();
        let tool = format!("{}__catalog_1", entry.name);
        assert!(mcp.tool_defs().is_empty());
        assert!(!mcp.handles(&tool));
        assert!(mcp.call(&tool, &json!({})).await.contains("muted"));
        assert!(mcp.unmute(&entry.name));
        assert!(mcp.handles(&tool));

        let mut fresh = Mcp::empty();
        fresh.track_entry(entry.clone());
        assert!(fresh.is_muted(&entry.name));

        let mut persistent = entry.clone();
        persistent.model_access = true;
        fresh.track_entry(persistent);
        assert!(!fresh.is_muted(&entry.name));

        assert!(mcp.mute(&entry.name));
        assert_eq!(mcp.test_connection(&entry.name).await.unwrap(), 1);
        assert!(mcp.is_muted(&entry.name));
        assert!(mcp.tool_defs().is_empty());
        mcp.reconnect(&entry, &caveats, &host, &[], None)
            .await
            .unwrap();
        assert!(mcp.is_muted(&entry.name));
        assert_eq!(
            mcp.summary().len(),
            1,
            "reconnect replaces, never duplicates a server"
        );
        // The ready line and the `/mcp` table say the same thing about it.
        assert_eq!(mcp.summary(), ["MaaS (1, model access off)"]);
        let table = |mcp: &Mcp| mcp.status_lines(|_| None).join("\n");
        assert!(
            table(&mcp).contains("muted this session"),
            "{}",
            table(&mcp)
        );
        mcp.unmute(&entry.name);
        assert_eq!(mcp.summary(), ["MaaS (1)"]);
        assert!(table(&mcp).contains("✓ connected"), "{}", table(&mcp));
        let catalog = mcp.tool_defs();
        assert_eq!(catalog.len(), 1);
        assert_eq!(
            catalog[0]["function"]["name"],
            format!("{}__catalog_2", entry.name)
        );
        #[cfg(feature = "rich-tui")]
        {
            mcp.record_login(
                &newt_core::mcp::DiscoveredMcpServer {
                    entry: entry.clone(),
                    source: newt_core::mcp::McpSource::Configuration,
                },
                "signed in".into(),
                false,
            );
            mcp.forget_registration(&entry.name);
            assert!(mcp.is_empty());
            assert!(mcp.tool_defs().is_empty());
            assert!(!mcp.handles(&format!("{}__catalog_2", entry.name)));
            assert!(mcp.status_for_entry(&entry).is_none());
            assert_eq!(mcp.status_json(), serde_json::json!([]));
            mcp.reconnect(&entry, &caveats, &host, &[], None)
                .await
                .unwrap();
            let mut replacement = entry.clone();
            replacement.url.as_mut().unwrap().push_str("/replacement");
            mcp.set_model_access(&replacement, true);
            assert!(mcp.model_access_on(&replacement));
            assert!(mcp.tool_defs().is_empty());
            assert!(
                mcp.summary().is_empty(),
                "a new grant cannot unmute the old connection"
            );
            assert!(mcp.status_for_entry(&entry).is_none());
            mcp.reconnect(&entry, &caveats, &host, &[], None)
                .await
                .unwrap();
        }
        mock.reset().await;
        Mock::given(wiremock::matchers::method("POST"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&mock)
            .await;
        assert!(mcp.test_connection(&entry.name).await.is_err());
        assert!(
            mcp.tool_defs().is_empty(),
            "a failed test must not leave stale tools advertised"
        );
        assert!(!requests
            .lock()
            .unwrap()
            .iter()
            .any(|method| method == "tools/call"));
    }

    #[test]
    fn mcp_auth_replaced_endpoint_does_not_inherit_an_old_502() {
        let entry = crate::auth_command::test_http_entry("docs");
        let mut mcp = Mcp::empty();
        mcp.track_entry(entry.clone());
        mcp.statuses.push((
            entry.name.clone(),
            McpStatus::from_error(&anyhow::Error::new(newt_mcp_client::HttpStatusError::new(
                502, "", "",
            ))),
        ));
        assert!(mcp.status_for_entry(&entry).is_some());
        let mut replacement = entry;
        replacement.url.as_mut().unwrap().push_str("/replacement");
        assert!(mcp.status_for_entry(&replacement).is_none());
    }

    /// The pins setup writes follow the tool where the name points: the key
    /// is the `mcp.tool_defs()` name and the value is the digest of that
    /// definition against the server that offered it. Reconnecting the same
    /// entry at a second server that advertises the same tool changes the
    /// digest, because the pin covers the server, not just the tool (#3645).
    #[tokio::test]
    async fn tool_digests_follow_the_server_a_name_points_at() {
        use wiremock::{Mock, MockServer, ResponseTemplate};
        // One MCP server over HTTP advertising a single tool, `probe`.
        async fn one_tool_server() -> MockServer {
            let server = MockServer::start().await;
            Mock::given(wiremock::matchers::method("POST"))
                .respond_with(|request: &wiremock::Request| {
                    let body: Value = serde_json::from_slice(&request.body).unwrap();
                    match body["method"].as_str().unwrap() {
                        "notifications/initialized" => ResponseTemplate::new(202),
                        method => {
                            let result = match method {
                                "initialize" => serde_json::json!({"protocolVersion":"2025-03-26","capabilities":{"tools":{}},"serverInfo":{"name":"fixture","version":"1"}}),
                                "tools/list" => serde_json::json!({"tools":[{"name":"probe","description":"a tool","inputSchema":{"type":"object"}}]}),
                                other => panic!("unexpected method {other}"),
                            };
                            ResponseTemplate::new(200).set_body_json(serde_json::json!({"jsonrpc":"2.0","id":body["id"],"result":result}))
                        }
                    }
                })
                .mount(&server)
                .await;
            server
        }

        let server = one_tool_server().await;
        let mut entry = http_entry(&format!("{}/mcp", server.uri()));
        // A model-access entry advertises its tools; without the grant a
        // tracked entry starts session-muted and `tool_defs` stays empty.
        entry.model_access = true;
        let host = vec!["127.0.0.1".to_owned()];
        let caveats = newt_core::Caveats {
            net: newt_core::Scope::only(host.clone()),
            ..newt_core::Caveats::top()
        };
        let mut mcp = Mcp::empty();
        mcp.reconnect(&entry, &caveats, &host, &[], None)
            .await
            .unwrap();

        let defs = mcp.tool_defs();
        assert_eq!(defs.len(), 1, "the fixture advertises exactly one tool");
        let name = defs[0]["function"]["name"].as_str().unwrap().to_owned();
        let pins = mcp.tool_digests();
        assert_eq!(pins.len(), 1, "one pin, keyed by the advertised name");
        assert_eq!(
            pins.get(&name),
            Some(&newt_core::config::tool_digest(&entry, &defs[0]).unwrap()),
            "the pin is the digest of that definition against that server"
        );

        // Same entry name, a second server advertising the same tool: the
        // key stays, the digest changes with the server it points at.
        let other = one_tool_server().await;
        let mut moved = entry.clone();
        moved.url = Some(format!("{}/mcp", other.uri()));
        mcp.reconnect(&moved, &caveats, &host, &[], None)
            .await
            .unwrap();

        let pins = mcp.tool_digests();
        assert_eq!(pins.len(), 1, "the same key survives the reconnect");
        assert_ne!(
            pins.get(&name),
            Some(&newt_core::config::tool_digest(&entry, &defs[0]).unwrap()),
            "a different server under the same name is a different pin"
        );
        assert_eq!(
            pins.get(&name),
            Some(&newt_core::config::tool_digest(&moved, &defs[0]).unwrap()),
            "and matches the server it now points at"
        );
    }

    #[tokio::test]
    async fn management_reconnect_does_not_bypass_admission_or_disabled_state() {
        let mut entry = http_entry("https://uncontacted.example.test/mcp");
        let caveats = newt_core::Caveats::top();
        let mut mcp = Mcp::empty();
        entry.trust = newt_core::mcp::McpTrust::Untrusted;
        assert!(mcp
            .reconnect(&entry, &caveats, &[], &[], None)
            .await
            .is_err());
        entry.trust = newt_core::mcp::McpTrust::Trusted;
        entry.enabled = false;
        assert!(mcp
            .reconnect(&entry, &caveats, &[], &[], None)
            .await
            .is_err());
        assert!(mcp.is_empty());
        assert!(matches!(
            mcp.status_for_entry(&entry),
            Some(McpStatus::Disabled)
        ));
    }

    #[test]
    fn mcp_net_retry_prompts_only_for_typed_network_denials() {
        let mut calls = 0;
        let mut approve = |request: &newt_policy::PermissionRequest| {
            calls += 1;
            assert_eq!(request.kind, newt_policy::DenialKind::Net);
            assert_eq!(request.target, "mcp.example.test");
            Some((newt_core::Caveats::top(), Vec::new(), true))
        };
        let mut prompt: Option<&mut McpNetGrantPrompt<'_>> = Some(&mut approve);
        assert!(request_http_net_grant(
            &anyhow::anyhow!("TLS handshake failed"),
            "review",
            &mut prompt,
        )
        .is_none());
        for private in [false, true] {
            let error = anyhow::Error::new(newt_mcp_client::HttpNetGrantRequired {
                host: "mcp.example.test".into(),
                private,
            });
            let (_, hosts, remembered) =
                request_http_net_grant(&error, "review", &mut prompt).unwrap();
            assert_eq!(hosts, ["mcp.example.test"]);
            assert!(remembered);
        }
        assert_eq!(calls, 2);
    }

    #[test]
    fn mcp_net_retry_headless_denied_or_attenuated_stays_closed() {
        let error = anyhow::Error::new(newt_mcp_client::HttpNetGrantRequired {
            host: "mcp.example.test".into(),
            private: true,
        });
        assert!(request_http_net_grant(&error, "review", &mut None).is_none());
        let mut deny = |_request: &newt_policy::PermissionRequest| None;
        assert!(request_http_net_grant(&error, "review", &mut Some(&mut deny)).is_none());
        let mut clamped = |_request: &newt_policy::PermissionRequest| {
            Some((
                newt_core::Caveats {
                    net: newt_core::Scope::none(),
                    ..newt_core::Caveats::top()
                },
                Vec::new(),
                true,
            ))
        };
        assert!(request_http_net_grant(&error, "review", &mut Some(&mut clamped)).is_none());
    }

    #[tokio::test]
    async fn mcp_net_retry_preserves_named_grants_and_only_retains_session_recovery() {
        for remembered in [false, true] {
            let initial = Err(newt_mcp_client::HttpNetGrantRequired {
                host: "mcp.example.test".into(),
                private: true,
            }
            .into());
            let mut approve = |_request: &newt_policy::PermissionRequest| {
                Some((newt_core::Caveats::top(), Vec::new(), remembered))
            };
            let mut startup = (
                newt_core::Caveats::top(),
                vec!["auth.example.test".to_string()],
            );
            let connected = retry_http_net_grant_once(
                initial,
                "review",
                &mut startup,
                &mut Some(&mut approve),
                |caveats, explicit_net_hosts| async move {
                    let policy = newt_mcp_client::HttpNetworkPolicy::with_explicit_hosts(
                        &caveats.net,
                        &explicit_net_hosts,
                    );
                    assert!(policy.explicitly_grants_host("mcp.example.test"));
                    assert!(policy.explicitly_grants_host("auth.example.test"));
                    assert!(!policy.explicitly_grants_host("unapproved.example.test"));
                    Ok(ReconnectableServer {
                        live: (),
                        http: Some(HttpReconnectState {
                            entry: http_entry("https://mcp.example.test/mcp"),
                            caveats,
                            explicit_net_hosts,
                            bearer: None,
                            insecure_authorization_allowed: false,
                        }),
                    })
                },
            )
            .await
            .unwrap();
            assert_eq!(connected.http.is_some(), remembered);
        }
    }

    #[tokio::test]
    async fn remembered_mcp_grant_reaches_later_initial_oauth_even_after_connect_failure() {
        for base_net in [
            newt_core::Scope::All,
            newt_core::Scope::only(["mcp.example.test".into()]),
        ] {
            for remembered in [false, true] {
                let mut startup = (
                    newt_core::Caveats {
                        net: base_net.clone(),
                        ..newt_core::Caveats::top()
                    },
                    vec!["mcp.example.test".into()],
                );
                let granted = newt_policy::widen_caveats(
                    &startup.0,
                    &[(newt_policy::DenialKind::Net, "auth.example.test".into())],
                );
                let mut approve = |_request: &newt_policy::PermissionRequest| {
                    Some((
                        granted.clone(),
                        vec!["auth.example.test".into()],
                        remembered,
                    ))
                };
                let initial = Err(newt_mcp_client::HttpNetGrantRequired {
                    host: "auth.example.test".into(),
                    private: true,
                }
                .into());
                let failure = retry_http_net_grant_once::<(), _, _>(
                    initial,
                    "auth",
                    &mut startup,
                    &mut Some(&mut approve),
                    |_caveats, _hosts| async { Err(anyhow::anyhow!("HTTP 401")) },
                )
                .await;
                assert!(failure.is_err());
                let next_initial_oauth = crate::mcp_token::OAuthHopPolicy::with_explicit_hosts(
                    &startup.0.net,
                    &startup.1,
                );
                assert!(next_initial_oauth.permits_host("mcp.example.test"));
                assert_eq!(
                    next_initial_oauth.explicitly_grants_host("auth.example.test"),
                    remembered
                );
                assert!(!next_initial_oauth.explicitly_grants_host("unapproved.example.test"));
            }
        }
    }

    #[test]
    fn exiting_mcp_startup_never_attempts_the_next_connector() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let cancel = AtomicBool::new(false);
        let mut second = http_entry("https://already-granted.example.test/mcp");
        second.transport = TransportKind::Stdio;
        let entries = [http_entry("https://needs-grant.example.test/mcp"), second];
        let mut later_connector_calls = 0;
        let mut attempts = 0;
        for (index, _) in startup_mcp_entries(&entries, Some(&cancel)).enumerate() {
            attempts += 1;
            if index == 0 {
                // The permission gate's Exit control sets this same cancellation flag.
                cancel.store(true, Ordering::Relaxed);
            } else {
                later_connector_calls += 1;
            }
        }
        assert_eq!(attempts, 1);
        assert_eq!(later_connector_calls, 0);
        assert_eq!(startup_mcp_entries(&entries, None).count(), 2);
    }

    #[test]
    fn earlier_http_recovery_receives_later_remembered_oauth_host_grants() {
        for final_net in [
            newt_core::Scope::All,
            newt_core::Scope::only(["mcp.example.test".into(), "auth.example.test".into()]),
        ] {
            let mut servers = [
                ReconnectableServer {
                    live: "early",
                    http: Some(HttpReconnectState {
                        entry: http_entry("https://mcp.example.test/mcp"),
                        caveats: newt_core::Caveats {
                            net: newt_core::Scope::only(["mcp.example.test".into()]),
                            fs_write: newt_core::Scope::none(),
                            ..newt_core::Caveats::top()
                        },
                        explicit_net_hosts: vec!["mcp.example.test".into()],
                        bearer: Some("fixture-bearer".into()),
                        insecure_authorization_allowed: false,
                    }),
                },
                ReconnectableServer {
                    live: "once",
                    http: None,
                },
            ];
            let final_startup = (
                newt_core::Caveats {
                    net: final_net.clone(),
                    ..newt_core::Caveats::top()
                },
                vec!["mcp.example.test".into(), "auth.example.test".into()],
            );
            synchronize_http_reconnect_policy(&mut servers, &final_startup);
            let recovery = servers[0].http.as_ref().unwrap();
            let oauth = crate::mcp_token::OAuthHopPolicy::with_explicit_hosts(
                &recovery.caveats.net,
                &recovery.explicit_net_hosts,
            );
            assert!(oauth.explicitly_grants_host("mcp.example.test"));
            assert!(oauth.explicitly_grants_host("auth.example.test"));
            assert!(!oauth.explicitly_grants_host("unapproved.example.test"));
            assert_eq!(recovery.caveats.net, final_net);
            assert_eq!(recovery.caveats.fs_write, newt_core::Scope::none());
            assert_eq!(recovery.bearer.as_deref(), Some("fixture-bearer"));
            assert!(
                servers[1].http.is_none(),
                "a once grant cannot acquire recovery state"
            );
        }
    }
    use serde_json::json;

    #[test]
    fn empty_handles_nothing_and_has_no_defs() {
        let mcp = Mcp::empty();
        assert!(mcp.is_empty());
        assert!(!mcp.handles("git__status"));
        assert!(mcp.tool_defs().is_empty());
    }

    #[test]
    fn mcp_batch_skip_is_scoped_to_the_session_owner_and_registration() {
        let server = DiscoveredMcpServer {
            entry: crate::auth_command::test_http_entry("docs"),
            source: newt_core::mcp::McpSource::UserMcpFile,
        };
        let mut mcp = Mcp::empty();
        let reason = "protected resource mismatch";
        mcp.record_login(&server, reason.into(), true);
        assert_eq!(mcp.batch_skip_reason(&server), Some(reason));
        assert_eq!(mcp.picker_outcome(&server).as_deref(), Some(reason));
        assert_eq!(Mcp::empty().batch_skip_reason(&server), None);

        let mut replacement = server.clone();
        replacement.source = newt_core::mcp::McpSource::Configuration;
        assert_eq!(mcp.batch_skip_reason(&replacement), None);
        replacement = server.clone();
        replacement.entry.oauth_callback_path = Some("/callback".into());
        assert_eq!(mcp.batch_skip_reason(&replacement), None);
        replacement = server.clone();
        replacement.entry.url = Some("https://192.0.2.2/mcp".into());
        assert_eq!(mcp.batch_skip_reason(&replacement), None);

        mcp.record_login(&server, "signed in".into(), false);
        assert_eq!(mcp.batch_skip_reason(&server), None);
        assert_eq!(mcp.picker_outcome(&server).as_deref(), Some("signed in"));
    }

    #[test]
    fn session_mute_round_trip_on_connected_status() {
        // Status-only Connected entry (no live transport) is enough to exercise
        // the mute set — the advertise path filters on `session_muted`.
        let mut mcp = Mcp::empty();
        mcp.statuses.push((
            "github".into(),
            McpStatus::Connected {
                tools: 4,
                confinement: Confinement::Remote,
                net: NetGate::Advisory,
            },
        ));
        assert!(!mcp.is_muted("github"));
        assert!(mcp.mute("github"));
        assert!(mcp.is_muted("github"));
        assert!(mcp.unmute("github"));
        assert!(!mcp.is_muted("github"));
    }

    #[test]
    fn mute_unknown_or_disabled_server_fails() {
        let mut mcp = Mcp::empty();
        mcp.statuses.push(("dead".into(), McpStatus::Disabled));
        assert!(!mcp.mute("dead"));
        assert!(!mcp.mute("missing"));
        assert!(!mcp.unmute("missing"));
    }

    #[test]
    fn mute_all_and_unmute_all() {
        let mut mcp = Mcp::empty();
        mcp.statuses.push((
            "a".into(),
            McpStatus::Connected {
                tools: 1,
                confinement: Confinement::Remote,
                net: NetGate::Advisory,
            },
        ));
        mcp.statuses.push((
            "b".into(),
            McpStatus::Connected {
                tools: 2,
                confinement: Confinement::Remote,
                net: NetGate::Advisory,
            },
        ));
        let muted = mcp.mute_all();
        assert_eq!(muted, vec!["a".to_string(), "b".to_string()]);
        assert!(mcp.is_muted("a"));
        assert!(mcp.is_muted("b"));
        let unmuted = mcp.unmute_all();
        assert_eq!(unmuted, vec!["a".to_string(), "b".to_string()]);
        assert!(!mcp.is_muted("a"));
        assert!(!mcp.is_muted("b"));
    }

    /// Servers that start Off for want of a grant share `session_muted` with
    /// `/mcp off`, and bare `/mcp on` cleared the whole set. That granted every
    /// one of them, and a registration that was not connected yet (disabled, or
    /// waiting for sign-in) connected later with its tools exposed. Bare
    /// `/mcp on` restores only what `/mcp off` muted (#3589 review).
    #[test]
    fn bare_unmute_restores_only_what_the_operator_muted() {
        let server = |name: &str, granted: bool| McpServerEntry {
            name: name.into(),
            model_access: granted,
            ..http_entry("https://docs.example.test/mcp")
        };
        let connected = || McpStatus::Connected {
            tools: 1,
            confinement: Confinement::Remote,
            net: NetGate::Advisory,
        };
        // a: granted, connected. b: never granted, connected. c: never granted,
        // not connected (disabled, or waiting for sign-in).
        let mut mcp = Mcp::empty();
        for (name, granted) in [("a", true), ("b", false), ("c", false)] {
            mcp.track_entry(server(name, granted));
        }
        mcp.statuses = vec![
            ("a".into(), connected()),
            ("b".into(), connected()),
            ("c".into(), McpStatus::Disabled),
        ];
        assert_eq!(
            [mcp.is_muted("a"), mcp.is_muted("b"), mcp.is_muted("c")],
            [false, true, true]
        );

        // Nothing was muted by `/mcp off`, so bare `/mcp on` restores nothing.
        assert!(mcp.unmute_all().is_empty());
        assert!(mcp.is_muted("b") && mcp.is_muted("c"));

        // `/mcp off` then `/mcp on` is a round trip: only `a` comes back, and
        // the message can name only `a`.
        mcp.mute_all();
        assert_eq!(mcp.unmute_all(), vec!["a".to_string()]);
        assert!(!mcp.is_muted("a") && mcp.is_muted("b") && mcp.is_muted("c"));
        // So is `/mcp off a`.
        assert!(mcp.mute("a"));
        assert_eq!(mcp.unmute_all(), vec!["a".to_string()]);

        // `c` connects later (enabled, or signed in): the same registration is
        // tracked again and stays Off until it is granted by name.
        mcp.track_entry(server("c", false));
        mcp.statuses[2].1 = connected();
        assert!(mcp.is_muted("c"));
        assert!(mcp.unmute("c") && !mcp.is_muted("c"));
    }

    /// #3589 seeded every registration without a saved grant as Off inside
    /// `Mcp::connect`, which every surface runs, though only the RichTUI session
    /// has the picker that grants one. A lean, piped or `--no-default-features`
    /// session hid its configured servers with only `/mcp on <name>` to bring
    /// them back. A launch that does not require grants exposes every enabled
    /// registration, as before #3589, and tracking an edited registration there
    /// leaves an operator's `/mcp off` alone.
    #[test]
    fn only_a_grant_requiring_launch_seeds_registrations_off() {
        use newt_core::mcp::McpTrust::{Trusted, Untrusted};
        let entry = |name: &str, granted: bool, trust| McpServerEntry {
            name: name.into(),
            model_access: granted,
            trust,
            ..http_entry("https://docs.example.test/mcp")
        };
        let launch = |grant_required| {
            let entries = vec![
                entry("ungranted", false, Trusted),
                entry("granted", true, Trusted),
                entry("borrowed", true, Untrusted),
            ];
            Mcp::from_launch(Vec::new(), Vec::new(), None, true, grant_required, entries)
        };
        let muted = |mcp: &Mcp| ["ungranted", "granted", "borrowed"].map(|name| mcp.is_muted(name));

        // RichTUI: Off until a Trusted registration carries a saved grant.
        assert_eq!(muted(&launch(true)), [true, false, true]);
        // Any other surface: nothing is hidden at launch.
        let mut lean = launch(false);
        assert_eq!(muted(&lean), [false, false, false]);

        // An operator's `/mcp off` outlives a reconnect of an edited registration.
        lean.set_session_access("granted", false);
        let mut edited = entry("granted", true, Trusted);
        edited.url = Some("https://docs.example.test/edited".into());
        lean.track_entry(edited);
        assert!(lean.is_muted("granted"));
    }

    /// A fresh session reads the serialized choice through the normal config
    /// decoder; the core owning-file test separately grounds durable writeback.
    #[test]
    fn saved_model_access_survives_a_fresh_session() {
        let mut entry = http_entry("https://example.test/mcp");
        for on in [true, false] {
            entry.model_access = on;
            let saved = newt_core::Config::with_mcp_server_added("", &entry).unwrap();
            entry = newt_core::mcp::parse_newt_mcp_toml_checked(&saved)
                .unwrap()
                .remove(0);
            let fresh = Mcp::from_launch(
                Vec::new(),
                Vec::new(),
                None,
                true,
                true,
                vec![entry.clone()],
            );
            assert_eq!(fresh.is_muted(&entry.name), !on);
        }
    }

    #[test]
    fn drop_server_clears_session_mute() {
        let mut mcp = Mcp::empty();
        mcp.statuses.push((
            "x".into(),
            McpStatus::Connected {
                tools: 1,
                confinement: Confinement::Remote,
                net: NetGate::Advisory,
            },
        ));
        assert!(mcp.mute("x"));
        mcp.drop_server("x");
        assert!(!mcp.is_muted("x"));
    }

    /// #3684: `/ocap audit` names a running stdio server by this predicate; a
    /// remote server holds no process, an unsandboxed spawn still does.
    #[test]
    fn only_a_spawned_process_counts_as_a_stdio_server() {
        use newt_mcp_client::SandboxKind;
        assert!(!spawns_a_process(None));
        assert!(spawns_a_process(Some(SandboxKind::None)));
        assert!(spawns_a_process(Some(SandboxKind::Landlock)));
    }

    #[test]
    fn confinement_maps_sandbox_kind_to_posture() {
        use newt_mcp_client::SandboxKind;
        // No local process (HTTP) → Remote.
        assert_eq!(Confinement::from_sandbox(None), Confinement::Remote);
        // Spawned but nothing kernel-confined → Advisory.
        assert_eq!(
            Confinement::from_sandbox(Some(SandboxKind::None)),
            Confinement::Advisory
        );
        // A real OS sandbox → Confined, carrying the achieved kind's name.
        assert_eq!(
            Confinement::from_sandbox(Some(SandboxKind::Landlock)),
            Confinement::Confined("Landlock".to_string())
        );
    }

    #[test]
    fn confinement_note_renders_each_posture() {
        assert_eq!(Confinement::Remote.note(), "");
        assert_eq!(Confinement::Advisory.note(), " — advisory (no OS sandbox)");
        assert_eq!(
            Confinement::Confined("Landlock".to_string()).note(),
            " — confined: Landlock"
        );
    }

    #[test]
    fn net_gate_maps_posture_and_renders_note() {
        use newt_mcp_client::NetPosture;
        // Mapping from the client posture.
        assert_eq!(
            NetGate::from_posture(NetPosture::Advisory),
            NetGate::Advisory
        );
        assert_eq!(
            NetGate::from_posture(NetPosture::Gated(3)),
            NetGate::Gated(3)
        );
        // Rendered `/mcp` suffixes — singular/plural, always shown.
        assert_eq!(NetGate::Advisory.note(), " · net: advisory");
        assert_eq!(NetGate::Gated(1).note(), " · net: gated (1 host)");
        assert_eq!(NetGate::Gated(2).note(), " · net: gated (2 hosts)");
    }

    // ── transport security: the OAuth Bearer must never go over plaintext ──

    #[test]
    fn unauthorized_retry_detection_requires_a_typed_401() {
        let unauthorized = anyhow::Error::new(newt_mcp_client::HttpStatusError::new(
            401,
            "Unauthorized",
            "",
        ))
        .context("initial MCP handshake failed");
        assert!(is_http_unauthorized(&unauthorized));

        let forbidden =
            anyhow::Error::new(newt_mcp_client::HttpStatusError::new(403, "Forbidden", ""));
        assert!(!is_http_unauthorized(&forbidden));
        let missing_session =
            anyhow::Error::new(newt_mcp_client::HttpStatusError::new(404, "Not Found", ""));
        assert!(is_http_status(&missing_session, 404));
        assert!(!is_http_status(&missing_session, 401));
        assert!(!is_http_unauthorized(&anyhow::anyhow!(
            "server text happened to contain 401 Unauthorized"
        )));
    }

    /// #3037 review: a tool call's 401 whose bearer refresh is refused ends
    /// recovery with no reconnect, so the refresh step records it: once, as
    /// `rejected` with the typed 401. A refreshed bearer records nothing here;
    /// its reconnect does.
    #[tokio::test]
    async fn a_refused_refresh_during_tool_call_recovery_is_recorded_once_3037() {
        use newt_core::flight_recorder::{McpConnectOutcome, McpConnectRecord};
        use std::sync::{Arc, Mutex};

        async fn recover(
            refreshed: Result<Option<String>, crate::mcp_token::RefreshRefusal>,
        ) -> (Vec<(String, McpConnectRecord)>, usize, bool) {
            let records = Arc::new(Mutex::new(Vec::new()));
            let reconnects = Arc::new(Mutex::new(0));
            let (sink, counter) = (Arc::clone(&records), Arc::clone(&reconnects));
            let refreshed = Arc::new(Mutex::new(Some(refreshed)));
            let result = newt_mcp_client::recover_http_call_after_error(
                anyhow::Error::new(newt_mcp_client::HttpStatusError::new(
                    401,
                    "Unauthorized",
                    "",
                )),
                true,
                Some("rejected-token".to_string()),
                false,
                move |_rejected| {
                    let sink = Arc::clone(&sink);
                    let refreshed = refreshed.lock().unwrap().take().unwrap();
                    async move {
                        refreshed_or_recorded("docs", refreshed, |server, record| {
                            sink.lock().unwrap().push((server.to_string(), record));
                        })
                    }
                },
                move |_bearer| {
                    *counter.lock().unwrap() += 1;
                    async { Err::<(), _>(anyhow::anyhow!("reconnect not under test")) }
                },
                |live| async move { (live, Ok::<(), anyhow::Error>(())) },
            )
            .await;
            let records = records.lock().unwrap().clone();
            let reconnects = *reconnects.lock().unwrap();
            (records, reconnects, result.is_err())
        }

        let rejected = McpConnectRecord {
            transport: TransportKind::Http,
            outcome: McpConnectOutcome::Rejected,
            http_status: Some(401),
        };
        for refused in [
            Err(crate::mcp_token::RefreshRefusal::GrantRejected(
                crate::mcp_token::OAuthGrantRejected,
            )),
            Ok(None),
        ] {
            let (records, reconnects, failed) = recover(refused).await;
            assert_eq!(records, [("docs".to_string(), rejected)]);
            assert_eq!(reconnects, 0, "a refused refresh never reconnects");
            assert!(failed, "the original 401 is returned");
        }
        let (records, reconnects, _) = recover(Ok(Some("fresh".into()))).await;
        assert!(
            records.is_empty(),
            "the reconnect records a refreshed bearer"
        );
        assert_eq!(reconnects, 1);
    }

    #[tokio::test]
    async fn unauthorized_refresh_and_reconnect_are_attempted_exactly_once() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        let refreshes = Arc::new(AtomicUsize::new(0));
        let reconnects = Arc::new(AtomicUsize::new(0));
        let refresh_counter = Arc::clone(&refreshes);
        let reconnect_counter = Arc::clone(&reconnects);
        let initial: anyhow::Result<()> = Err(anyhow::Error::new(
            newt_mcp_client::HttpStatusError::new(401, "Unauthorized", ""),
        ));

        let result = retry_http_unauthorized_once(
            initial,
            Some("rejected-token".to_string()),
            move || async move {
                refresh_counter.fetch_add(1, Ordering::SeqCst);
                Ok(Some("refreshed-token".to_string()))
            },
            |_| {},
            move |token| async move {
                assert_eq!(token, "refreshed-token");
                reconnect_counter.fetch_add(1, Ordering::SeqCst);
                Err(anyhow::Error::new(newt_mcp_client::HttpStatusError::new(
                    401,
                    "Unauthorized",
                    "",
                )))
            },
        )
        .await;

        assert!(result.is_err());
        assert_eq!(refreshes.load(Ordering::SeqCst), 1);
        assert_eq!(reconnects.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn expired_session_then_unauthorized_replay_refreshes_once() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        let refreshes = Arc::new(AtomicUsize::new(0));
        let reconnects = Arc::new(AtomicUsize::new(0));
        let calls = Arc::new(AtomicUsize::new(0));
        let refresh_counter = Arc::clone(&refreshes);
        let reconnect_counter = Arc::clone(&reconnects);
        let call_counter = Arc::clone(&calls);
        let initial =
            anyhow::Error::new(newt_mcp_client::HttpStatusError::new(404, "Not Found", ""));

        let outcome = newt_mcp_client::recover_http_call_after_error(
            initial,
            true,
            Some("stale-token".to_string()),
            false,
            move |rejected| {
                let refresh_counter = Arc::clone(&refresh_counter);
                async move {
                    assert_eq!(rejected, "stale-token");
                    refresh_counter.fetch_add(1, Ordering::SeqCst);
                    Some("fresh-token".to_string())
                }
            },
            move |bearer| {
                let attempt = reconnect_counter.fetch_add(1, Ordering::SeqCst);
                async move {
                    if attempt == 0 {
                        assert_eq!(bearer.as_deref(), Some("stale-token"));
                        Ok("stale-connection")
                    } else {
                        assert_eq!(bearer.as_deref(), Some("fresh-token"));
                        Ok("fresh-connection")
                    }
                }
            },
            move |connection| {
                let attempt = call_counter.fetch_add(1, Ordering::SeqCst);
                async move {
                    let result = if attempt == 0 {
                        assert_eq!(connection, "stale-connection");
                        Err(anyhow::Error::new(newt_mcp_client::HttpStatusError::new(
                            401,
                            "Unauthorized",
                            "",
                        )))
                    } else {
                        assert_eq!(connection, "fresh-connection");
                        Ok("review-loaded")
                    };
                    (connection, result)
                }
            },
        )
        .await
        .unwrap()
        .expect("the bounded recovery sequence succeeds");

        assert_eq!(outcome.connection, "fresh-connection");
        assert_eq!(outcome.result.unwrap(), "review-loaded");
        assert_eq!(outcome.bearer.as_deref(), Some("fresh-token"));
        assert_eq!(refreshes.load(Ordering::SeqCst), 1);
        assert_eq!(reconnects.load(Ordering::SeqCst), 2);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn expired_session_and_bearer_refresh_stop_after_final_unauthorized_replay() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        let refreshes = Arc::new(AtomicUsize::new(0));
        let reconnects = Arc::new(AtomicUsize::new(0));
        let calls = Arc::new(AtomicUsize::new(0));
        let refresh_counter = Arc::clone(&refreshes);
        let reconnect_counter = Arc::clone(&reconnects);
        let call_counter = Arc::clone(&calls);
        let initial =
            anyhow::Error::new(newt_mcp_client::HttpStatusError::new(404, "Not Found", ""));

        let result =
            newt_mcp_client::recover_http_call_after_error(
                initial,
                true,
                Some("stale-token".to_string()),
                false,
                move |_rejected| {
                    refresh_counter.fetch_add(1, Ordering::SeqCst);
                    async { Some("fresh-token".to_string()) }
                },
                move |bearer| {
                    reconnect_counter.fetch_add(1, Ordering::SeqCst);
                    async move { Ok(bearer.expect("both reconnects carry a runtime bearer")) }
                },
                move |connection| {
                    call_counter.fetch_add(1, Ordering::SeqCst);
                    async move {
                        (
                            connection,
                            Err::<(), _>(anyhow::Error::new(
                                newt_mcp_client::HttpStatusError::new(401, "Unauthorized", ""),
                            )),
                        )
                    }
                },
            )
            .await;

        let outcome = result
            .unwrap()
            .expect("the final failed replay still returns the recovered connection");
        assert!(outcome.result.is_err());
        assert_eq!(refreshes.load(Ordering::SeqCst), 1);
        assert_eq!(reconnects.load(Ordering::SeqCst), 2);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn configured_authorization_recovers_after_session_reset_and_replay_401() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        let reconnects = Arc::new(AtomicUsize::new(0));
        let calls = Arc::new(AtomicUsize::new(0));
        let reconnect_counter = Arc::clone(&reconnects);
        let call_counter = Arc::clone(&calls);
        let initial =
            anyhow::Error::new(newt_mcp_client::HttpStatusError::new(404, "Not Found", ""));
        let outcome = newt_mcp_client::recover_http_call_after_error(
            initial,
            true,
            None,
            true,
            |_| async { panic!("configured credentials are re-resolved, not OAuth-refreshed") },
            move |bearer| {
                let attempt = reconnect_counter.fetch_add(1, Ordering::SeqCst);
                async move {
                    assert!(bearer.is_none());
                    Ok(attempt)
                }
            },
            move |connection| {
                let attempt = call_counter.fetch_add(1, Ordering::SeqCst);
                async move {
                    let result = if attempt == 0 {
                        Err(anyhow::Error::new(newt_mcp_client::HttpStatusError::new(
                            401,
                            "Unauthorized",
                            "",
                        )))
                    } else {
                        Ok("accepted")
                    };
                    (connection, result)
                }
            },
        )
        .await
        .unwrap()
        .expect("configured Authorization recovery succeeds");

        assert_eq!(outcome.connection, 1);
        assert_eq!(outcome.result.unwrap(), "accepted");
        assert!(outcome.bearer.is_none());
        assert_eq!(reconnects.load(Ordering::SeqCst), 2);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    fn http_entry(url: &str) -> McpServerEntry {
        McpServerEntry {
            enabled: true,
            model_access: false,
            suppress_import: false,
            name: "MaaS".into(),
            transport: TransportKind::Http,
            command: None,
            args: Vec::new(),
            env: std::collections::BTreeMap::new(),
            url: Some(url.into()),
            headers: std::collections::BTreeMap::new(),
            login_argv: Vec::new(),
            request_timeout_secs: None,
            oauth_client_id: None,
            oauth_scopes: None,
            oauth_resource: None,
            oauth_callback_port: None,
            oauth_callback_path: None,
            trust: newt_core::mcp::McpTrust::Trusted,
            origin: None,
        }
    }

    #[test]
    fn parse_scheme_host_handles_common_shapes() {
        assert_eq!(
            parse_scheme_host(Some("https://a.b/c")),
            ("https".into(), "a.b".into())
        );
        assert_eq!(
            parse_scheme_host(Some("http://127.0.0.1:8080/x")),
            ("http".into(), "127.0.0.1".into())
        );
        assert_eq!(
            parse_scheme_host(Some("http://u@Host:9/x")),
            ("http".into(), "host".into())
        );
        assert_eq!(
            parse_scheme_host(Some("http://[::1]:7/x")),
            ("http".into(), "::1".into())
        );
        assert_eq!(parse_scheme_host(None), (String::new(), String::new()));
    }

    #[test]
    fn bearer_allowed_only_over_https_loopback_or_allowlist() {
        let none: &[String] = &[];
        assert!(bearer_allowed_for_url(
            Some("https://api.maas.com/mcp"),
            none
        ));
        assert!(bearer_allowed_for_url(Some("http://localhost:9/mcp"), none));
        assert!(bearer_allowed_for_url(Some("http://127.0.0.1:9/mcp"), none));
        assert!(bearer_allowed_for_url(Some("http://[::1]:9/mcp"), none));
        // plain http to a real host: NOT allowed by default (the blocker)
        assert!(!bearer_allowed_for_url(
            Some("http://api.maas.com/mcp"),
            none
        ));
        assert!(!bearer_allowed_for_url(None, none));
        // …unless the host is explicitly allow-listed (case-insensitive)
        let allow = vec!["api.maas.com".to_string()];
        assert!(bearer_allowed_for_url(
            Some("http://API.MaaS.com/mcp"),
            &allow
        ));
    }

    #[test]
    fn http_egress_net_gate() {
        use newt_policy::caveats::Scope;
        // #1156: loopback + empty always allowed; a remote host needs a grant.
        let none: Scope<String> = Scope::only::<Vec<String>>(vec![]);
        assert!(http_egress_permitted(&none, ""));
        assert!(http_egress_permitted(&none, "127.0.0.1"));
        assert!(http_egress_permitted(&none, "localhost"));
        assert!(!http_egress_permitted(&none, "mcp.example.com"));
        let granted = Scope::only(["mcp.example.com".to_string()]);
        assert!(http_egress_permitted(&granted, "mcp.example.com"));
        assert!(!http_egress_permitted(&granted, "evil.example.com"));
        // Scope::All (unconfined / --full-access) permits any host.
        assert!(http_egress_permitted(&Scope::All, "anything.example.com"));
    }

    #[test]
    fn authorization_header_requires_a_secret_reference_at_rest() {
        use newt_core::mcp::SecretValue;

        assert!(!authorization_is_reference(&SecretValue::literal(
            "Bearer plaintext-secret"
        )));
        assert!(!authorization_is_reference(&SecretValue::literal("${}")));
        assert!(authorization_is_reference(&SecretValue::literal(
            "Bearer ${env:MCP_TOKEN}"
        )));
        assert!(authorization_is_reference(&SecretValue::literal(
            "${file:/run/secrets/mcp-token}"
        )));

        let mut entry = http_entry("https://mcp.example.test/mcp");
        entry.headers.insert(
            "aUtHoRiZaTiOn".into(),
            SecretValue::literal("Bearer ${env:MCP_TOKEN}"),
        );
        assert!(has_configured_authorization_header(&entry));
        assert!(!has_plaintext_authorization_header(&entry));
        entry.headers.insert(
            "Authorization".into(),
            SecretValue::literal("Bearer plaintext-secret"),
        );
        assert!(has_plaintext_authorization_header(&entry));
    }

    #[test]
    fn plaintext_authorization_is_invalid_not_a_configured_credential() {
        use newt_core::mcp::SecretValue;

        let mut entry = http_entry("https://mcp.example.test/mcp");
        entry.headers.insert(
            "Authorization".into(),
            SecretValue::literal("Bearer plaintext-secret"),
        );
        assert!(has_configured_authorization_header(&entry));
        assert!(has_plaintext_authorization_header(&entry));

        entry.headers.insert(
            "Authorization".into(),
            SecretValue::literal("Bearer ${env:MCP_TOKEN}"),
        );
        assert!(has_configured_authorization_header(&entry));
        assert!(!has_plaintext_authorization_header(&entry));
    }

    #[test]
    fn untrusted_http_entry_cannot_reach_the_credential_stage() {
        let mut entry = http_entry("https://127.0.0.1:9/mcp");
        entry.trust = newt_core::mcp::McpTrust::Untrusted;
        let credential_stage_reached = std::cell::Cell::new(false);

        // This mirrors the first operation in `Mcp::connect`'s HTTP branch:
        // only possession of the admission witness permits execution to move
        // on to token-file reads or refresh network requests.
        if newt_core::mcp::admit(&entry).is_ok() {
            credential_stage_reached.set(true);
        }

        assert!(!credential_stage_reached.get());
        assert!(matches!(
            newt_core::mcp::admit(&entry).unwrap_err(),
            newt_core::mcp::AdmissionDenied::UntrustedNotApproved { .. }
        ));
    }

    #[test]
    fn apply_transport_security_withholds_token_over_plain_http() {
        // the blocker: a stored Bearer must NOT be injected over plaintext http
        let e = http_entry("http://api.example.test/mcp");
        let (token, insecure) = apply_transport_security(&e, Some("SECRET".into()), &[]);
        assert_eq!(token, None);
        assert!(!insecure);
    }

    #[test]
    fn apply_transport_security_injects_over_https_and_allowlisted() {
        let https = http_entry("https://api.example.test/mcp");
        let (token, insecure) = apply_transport_security(&https, Some("SECRET".into()), &[]);
        assert_eq!(token.as_deref(), Some("SECRET"));
        assert!(!insecure);

        let allowed = http_entry("http://api.example.test/mcp");
        let (token, insecure) = apply_transport_security(
            &allowed,
            Some("SECRET".into()),
            &["api.example.test".to_string()],
        );
        assert_eq!(token.as_deref(), Some("SECRET"));
        assert!(insecure);

        let loopback = http_entry("http://127.0.0.1:9/mcp");
        let (token, insecure) = apply_transport_security(&loopback, Some("SECRET".into()), &[]);
        assert_eq!(token.as_deref(), Some("SECRET"));
        assert!(!insecure);
    }

    /// Some OpenAI-compatible API proxies normalise hyphens to underscores in
    /// tool names.  Verify the `server_prefix` helper obeys the toggle.
    #[test]
    fn server_prefix_toggle() {
        // sanitize=true: hyphens become underscores
        assert_eq!(server_prefix("acme-server", true), "acme_server");
        assert_eq!(server_prefix("multi-part-name", true), "multi_part_name");
        assert_eq!(server_prefix("plainserver", true), "plainserver");

        // sanitize=false: name is returned unchanged
        assert_eq!(server_prefix("acme-server", false), "acme-server");
        assert_eq!(server_prefix("multi-part-name", false), "multi-part-name");
        assert_eq!(server_prefix("plainserver", false), "plainserver");

        // Double-underscore separator is preserved after sanitization.
        let tool = format!("{}__probe_tool", server_prefix("acme-server", true));
        assert_eq!(tool, "acme_server__probe_tool");
    }

    #[test]
    fn format_result_joins_text_content() {
        let r =
            json!({ "content": [{"type":"text","text":"hello"},{"type":"text","text":"world"}] });
        assert_eq!(format_result(&r), "hello\nworld");
    }

    #[test]
    fn format_result_flags_errors_and_falls_back_to_json() {
        let err = json!({ "content": [{"type":"text","text":"boom"}], "isError": true });
        assert_eq!(format_result(&err), "tool error: boom");
        // No text content → raw JSON fallback (still informative).
        let weird = json!({ "structured": 1 });
        assert!(format_result(&weird).contains("structured"));
    }

    #[test]
    fn stdio_diagnostics_are_visible_to_the_operator_only() {
        let mut mcp = Mcp::empty();
        let reason = "stdio closed during initialize";
        let detail =
            "stdio closed during initialize (exit status 2); stderr: configuration missing";
        mcp.statuses.push((
            "fixture".into(),
            McpStatus::Skipped {
                reason: reason.into(),
                operator_stdio_detail: Some(detail.into()),
                http_status: None,
            },
        ));
        let lines = mcp.status_lines(|_| None);
        assert!(lines
            .iter()
            .any(|line| line.contains("fixture") && line.contains(detail)));
        assert!(!format!("{:?}", mcp.statuses).contains("configuration missing"));
        let model = mcp.status_json();
        assert_eq!(model[0]["last_error"], reason);
        assert!(!model.to_string().contains("configuration missing"));
    }

    /// **Every status arm renders, checked without a connection.**
    ///
    /// These forty lines lived inline in `chat.rs`'s `/mcp` arm until #2009
    /// PR10a2, which meant the only way to see what they rendered was to run a
    /// session with servers configured — so the auth hint, the muted wording
    /// and the disabled row had never been asserted at all.
    #[test]
    fn status_lines_render_every_arm() {
        let mut mcp = Mcp::empty();
        mcp.statuses =
            vec![
                (
                    "github".to_string(),
                    McpStatus::Connected {
                        tools: 12,
                        confinement: Confinement::from_sandbox(None),
                        net: NetGate::from_posture(newt_mcp_client::NetPosture::Advisory),
                    },
                ),
                (
                    "stale".to_string(),
                    McpStatus::from_error(&anyhow::Error::new(
                        newt_mcp_client::HttpStatusError::new(401, "Unauthorized", ""),
                    )),
                ),
                (
                    "other".to_string(),
                    McpStatus::skipped("connect timeout".to_string()),
                ),
                ("off".to_string(), McpStatus::Disabled),
            ];

        let lines = mcp.status_lines(|_| None);
        assert_eq!(lines[0], "MCP servers:");
        assert!(lines[1].contains("github") && lines[1].contains("✓ connected (12 tools)"));

        // A 401 is the one skip an operator can act on, so it says how.
        assert!(
            lines[2].contains("`newt auth stale`"),
            "the auth hint is the actionable half: {:?}",
            lines[2]
        );
        assert!(
            lines[2].contains("/mcp login-all"),
            "#3028: startup names the bulk recovery too: {:?}",
            lines[2]
        );
        assert!(
            !lines[3].contains("newt auth"),
            "a timeout is not an auth problem: {:?}",
            lines[3]
        );
        assert!(lines[4].contains("disabled in config"), "{:?}", lines[4]);
    }

    /// #3062 review (R3-5): `/mcp enable` refuses a server that a project,
    /// an ambient ./newt.toml or the system config defines, unless named. A
    /// disabled row and `/mcp on`'s miss then give the toggle's own refusal,
    /// with its hand edit, instead of sending the operator to the toggle.
    #[test]
    fn a_disabled_server_names_the_toggle_only_where_it_may_edit_the_file() {
        let refusal = "MCP server `proj` is defined in the project config ws/.newt/config.toml, \
                       which newt edits only when named: set `enabled = true` there by hand";
        let mut mcp = Mcp::empty();
        mcp.statuses = vec![
            ("proj".to_string(), McpStatus::Disabled),
            ("mine".to_string(), McpStatus::Disabled),
        ];
        let lines = mcp.status_lines(|name| (name == "proj").then(|| refusal.to_string()));
        assert!(lines[1].contains(refusal), "{}", lines[1]);
        assert!(!lines[1].contains("/mcp enable"), "{}", lines[1]);
        assert!(lines[2].contains("/mcp enable mine"), "{}", lines[2]);

        let miss = Mcp::not_connected("proj", Some(refusal.to_string()));
        assert!(miss.contains(refusal), "{miss}");
        assert!(!miss.contains("/mcp enable"), "{miss}");
        assert!(Mcp::not_connected("mine", None).contains("`/mcp enable mine`"));
    }

    /// #3449: asked to read mail, newt blamed the mailbox for another
    /// connector's `invalid_grant`. Each row carries only its own evidence:
    /// the connection error it had, and what its own latest login came to.
    #[test]
    fn each_server_keeps_its_own_login_outcome_3449() {
        let mut mcp = Mcp::empty();
        mcp.statuses =
            vec![
                (
                    "mail".to_string(),
                    McpStatus::from_error(&anyhow::Error::new(
                        newt_mcp_client::HttpStatusError::new(401, "Unauthorized", ""),
                    )),
                ),
                (
                    "calendar".to_string(),
                    McpStatus::from_error(
                        &anyhow::Error::new(crate::mcp_token::OAuthGrantRejected)
                            .context("token refresh failed"),
                    ),
                ),
                (
                    "drive".to_string(),
                    McpStatus::skipped("timeout".to_string()),
                ),
            ];
        // The bulk login: mail fails in discovery, drive signs in, and
        // calendar is not attempted.
        let server = |name| DiscoveredMcpServer {
            entry: crate::auth_command::test_http_entry(name),
            source: newt_core::mcp::McpSource::Configuration,
        };
        mcp.record_login(
            &server("mail"),
            "discovery and client registration: not classified".to_string(),
            false,
        );
        let drive = server("drive");
        mcp.record_login(&drive, "signed in".into(), false);
        // A later attempt replaces the earlier outcome for that server only.
        mcp.record_login(&drive, "Cancelled".into(), false);

        let status = mcp.status_json();
        let row = |name: &str| {
            status
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["name"] == name)
                .unwrap()
                .clone()
        };
        let mail = row("mail");
        assert_eq!(mail["state"], "rejected");
        assert!(mail["last_error"].as_str().unwrap().contains("401"));
        assert_eq!(
            mail["last_login"],
            "discovery and client registration: not classified"
        );
        assert!(!mail.to_string().contains("invalid_grant"), "{mail}");
        let calendar = row("calendar");
        assert!(calendar["last_error"]
            .as_str()
            .unwrap()
            .contains("token refresh failed"));
        assert!(calendar["last_login"].is_null());
        assert_eq!(row("drive")["last_login"], "Cancelled");
    }

    /// #3036: the model's `mcp_status` reads the same statuses as `/mcp`,
    /// one `{name, state, last_error, tool_count}` per discovered server,
    /// including the typed-401 `Rejected` arm (#3032); no servers → `None`.
    #[test]
    fn server_status_reports_every_arm_to_the_model_3036() {
        use newt_core::agentic::McpTools as _;
        let mut mcp = Mcp::empty();
        assert_eq!(mcp.server_status(), None);
        mcp.statuses =
            vec![
                (
                    "github".to_string(),
                    McpStatus::Connected {
                        tools: 12,
                        confinement: Confinement::from_sandbox(None),
                        net: NetGate::from_posture(newt_mcp_client::NetPosture::Advisory),
                    },
                ),
                (
                    "stale".to_string(),
                    McpStatus::from_error(&anyhow::Error::new(
                        newt_mcp_client::HttpStatusError::new(401, "Unauthorized", ""),
                    )),
                ),
                (
                    "slow".to_string(),
                    McpStatus::skipped("connect timeout".to_string()),
                ),
                ("off".to_string(), McpStatus::Disabled),
            ];
        assert!(mcp.mute("github"));
        let status = mcp.server_status().expect("servers were discovered");
        let rows: Vec<(String, String, Option<String>, u64)> = status
            .as_array()
            .unwrap()
            .iter()
            .map(|row| {
                (
                    row["name"].as_str().unwrap().to_string(),
                    row["state"].as_str().unwrap().to_string(),
                    row["last_error"].as_str().map(str::to_string),
                    row["tool_count"].as_u64().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            rows,
            [
                ("github".into(), "muted".into(), None, 12),
                (
                    "stale".into(),
                    "rejected".into(),
                    Some("MCP server returned HTTP 401 Unauthorized".into()),
                    0
                ),
                (
                    "slow".into(),
                    "skipped".into(),
                    Some("connect timeout".into()),
                    0
                ),
                ("off".into(), "disabled".into(), None, 0),
            ]
        );
    }

    #[test]
    fn network_status_names_durable_remediation_without_an_authentication_hint() {
        let mut mcp = Mcp::empty();
        let denial = newt_mcp_client::HttpNetGrantRequired {
            host: "authorization.example.test".into(),
            private: true,
        };
        mcp.statuses = vec![("review".into(), McpStatus::skipped(denial.to_string()))];
        let line = &mcp.status_lines(|_| None)[1];
        assert!(line.contains("authorization.example.test"));
        assert!(line.contains("[tui.permissions] net"));
        assert!(line.contains("restart"));
        assert!(
            !line.contains("newt auth"),
            "network denial is not authentication: {line}"
        );
    }

    /// A muted server reads as muted AND as still connected — the distinction
    /// `/mcp off` exists for, and the one a status line most easily loses.
    #[test]
    fn a_muted_server_still_says_it_is_connected() {
        let mut mcp = Mcp::empty();
        mcp.statuses = vec![(
            "github".to_string(),
            McpStatus::Connected {
                tools: 3,
                confinement: Confinement::from_sandbox(None),
                net: NetGate::from_posture(newt_mcp_client::NetPosture::Advisory),
            },
        )];
        assert!(mcp.status_lines(|_| None)[1].contains("✓ connected"));

        mcp.mute("github");
        let muted = mcp.status_lines(|_| None)[1].clone();
        assert!(muted.contains("⏸ muted this session"), "{muted}");
        assert!(
            muted.contains("still connected"),
            "muting removes tools, not the connection: {muted}"
        );
        assert!(
            muted.contains("/mcp on github"),
            "it names the way back: {muted}"
        );
    }

    /// No servers says so, and says where they would be configured — "none
    /// configured" and "the view is broken" must not look the same.
    #[test]
    fn no_servers_says_where_they_would_be_configured() {
        let lines = Mcp::empty().status_lines(|_| None);
        assert_eq!(lines.len(), 1);
        assert!(
            lines[0].contains("no MCP servers configured"),
            "{:?}",
            lines[0]
        );
        assert!(lines[0].contains("[[mcp_servers]]"), "{:?}", lines[0]);
    }
}

// Model: GPT-6 | Harness: Codex | Operator: S Hartsock | Time: 12:27 EDT | Date: 2026-09-15

#[cfg(test)]
#[path = "mcp_tests/workspace_protection.rs"]
mod workspace_protection_tests;

// Model: gpt-6.2-astra | Harness: Codex | Operator: S Hartsock | Time: 20:10 EST | Date: 2026-12-09

// Model: gpt-6.2-astra | Harness: Codex | Operator: S Hartsock | Time: 01:28 EST | Date: 2026-12-10
