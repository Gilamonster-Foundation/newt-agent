//! Shared MCP server discovery.
//!
//! newt does not define its MCP servers in isolation. It **auto-discovers the
//! same servers you already configured for Claude Code** (so you do not
//! duplicate config) and merges in a newt-native `[[mcp_servers]]` section for
//! extras or overrides. This module only *resolves the merged list*; actually
//! connecting to the servers (the MCP client transport) is a separate layer.
//!
//! Sources, in precedence order (earlier wins on a name clash):
//! 1. newt's own `[[mcp_servers]]` (from the resolved `config.toml`)
//! 2. newt's user-owned `~/.newt/mcp.toml`
//! 3. Claude Code user config: `~/.claude.json` → `mcpServers`
//! 4. Project config: `<workspace>/.mcp.json` → `mcpServers`
//!
//! One [`McpServerEntry`] type is the common target for newt, Claude, and Codex
//! shapes. Borrowed Claude/Codex configuration is parsed permissively for
//! discovery but strictly for explicit adoption, where unsupported authority or
//! transport semantics must fail instead of being silently erased.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};
use crate::secrets::{Secret, SecretRef};

/// Which transport an MCP server speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TransportKind {
    /// Local subprocess speaking JSON-RPC over stdio — the common case, and the
    /// default when a Claude entry omits `type` but carries a `command`.
    #[default]
    Stdio,
    /// Server-sent-events HTTP endpoint.
    Sse,
    /// Streamable-HTTP endpoint.
    Http,
}

impl TransportKind {
    /// The lowercase config keyword for this transport (the `type` field).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stdio => "stdio",
            Self::Sse => "sse",
            Self::Http => "http",
        }
    }

    /// Parse a config keyword (`stdio` / `sse` / `http`) — the inverse of
    /// [`as_str`](Self::as_str). Keeps newt-core clap-free: the CLI's
    /// `--transport` value parser delegates here (the `ColorMode` pattern).
    #[must_use]
    pub fn from_keyword(s: &str) -> Option<Self> {
        match s {
            "stdio" => Some(Self::Stdio),
            "sse" => Some(Self::Sse),
            "http" => Some(Self::Http),
            _ => None,
        }
    }
}

fn default_true() -> bool {
    true
}

// ---------------------------------------------------------------------------
// Trust boundary on secret resolution (#1301 security review)
// ---------------------------------------------------------------------------

/// Whether a discovered [`McpServerEntry`] came from a **newt-owned** config
/// source or a **borrowed** Claude/project overlay — the trust boundary that
/// governs how its `env` / `headers` secrets resolve.
///
/// newt-owned config (a `[[mcp_servers]]` in `config.toml`, or `~/.newt/mcp.toml`)
/// is the operator's own machine config, exactly like a line in their shell
/// profile: it may name a command to run (`${cmd:…}` / `{ cmd = … }`), a file to
/// read (`${file:…}` / `{ file = … }`), or an env var, and newt resolves all of
/// it host-side.
///
/// A discovered Claude/project overlay (`~/.claude.json`,
/// `<workspace>/.mcp.json`) is attacker-reachable — a freshly cloned repo can
/// ship a hostile `.mcp.json`. So for an **untrusted** entry the literal
/// env/header values pass to the child **verbatim** (NO `${…}` interpolation, NO
/// `cmd:`/`file:` execution or read — the pre-#1301 behavior, which also restores
/// Claude-overlay compatibility), and a structured `{ env | file | cmd }`
/// reference is **rejected**: untrusted config must never be able to name a
/// command to run or a file to read on the host.
///
/// The marker is set at discovery ([`discover`] / [`parse_claude_mcp`]); it is
/// never serialized (it is provenance, not config the user writes) and defaults
/// to [`McpTrust::Trusted`] so an entry constructed in newt's own code
/// (`newt mcp add`/`install`/`probe`, catalog installs) is trusted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum McpTrust {
    /// newt-owned config — full `${…}` interpolation and `{env|file|cmd}` refs.
    #[default]
    Trusted,
    /// A borrowed Claude/project overlay — literals pass verbatim, refs rejected.
    Untrusted,
}

/// Resolve one `env` / `headers` value to its plaintext [`Secret`] under a trust
/// level — the single choke point for the #1301 trust boundary.
///
/// - [`McpTrust::Trusted`] (newt-owned config): the value is resolved fully via
///   [`SecretValue::resolve`] — `${…}` interpolation for a literal, the
///   `{env|file|cmd}` machinery for a reference.
/// - [`McpTrust::Untrusted`] (a discovered Claude/project overlay): a
///   [`SecretValue::Literal`] passes through **verbatim** (never interpolated,
///   so a `${cmd:…}` in an untrusted value is inert text, not a host command),
///   and a [`SecretValue::Ref`] is a hard error — untrusted config may not name
///   a command to run or a file to read.
pub fn resolve_secret_under_trust(value: &SecretValue, trust: McpTrust) -> Result<Secret> {
    match trust {
        McpTrust::Trusted => value.resolve(),
        McpTrust::Untrusted => match value {
            SecretValue::Literal(s) => Ok(Secret::new(s.clone())),
            SecretValue::Ref(_) => Err(Error::Config(
                "a discovered (untrusted) MCP config source (a project `.mcp.json` or \
                 `~/.claude.json`) may not use a `{ env | file | cmd }` secret reference — \
                 only newt-owned config (`config.toml`, `~/.newt/mcp.toml`) may name a command \
                 to run or a file to read. Adopt the server as trusted with `newt mcp import` (the \
                 untrusted-server refusal names the exact command)."
                    .to_string(),
            )),
        },
    }
}

// ---------------------------------------------------------------------------
// MCP admission gate (the single spawn/dial/expose decision)
// ---------------------------------------------------------------------------

/// Why an MCP server was refused admission (i.e. must not be spawned, dialed,
/// or have its tools exposed to the model).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdmissionDenied {
    /// `enabled = false` — the operator turned it off. `enabled` is a
    /// visibility switch, not a trust decision, but a disabled entry is never
    /// admitted regardless of trust.
    Disabled,
    /// A discovered (untrusted) overlay — a repo `.mcp.json`, `~/.claude.json`,
    /// or a walked-up project `config.toml` — with no approval recorded OUTSIDE
    /// the repo. Untrusted config may not spawn a process, dial an endpoint, or
    /// expose tools until it is explicitly approved; no such approval record
    /// exists yet and headless has no interactive path, so it fails closed.
    /// Carries the server and where it came from so the ONE `Display` can name
    /// the exact `newt mcp import` command that fixes it.
    UntrustedNotApproved {
        /// The entry's name — untrusted text, rendered Debug-quoted, and put in a
        /// command only if it passes [`is_portable_import_name`].
        server: String,
        /// Where discovery found it, when known.
        origin: Option<McpOrigin>,
    },
}

impl std::fmt::Display for AdmissionDenied {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Disabled => write!(f, "disabled (`enabled = false`)"),
            Self::UntrustedNotApproved { server, origin } => write!(
                f,
                "untrusted MCP config not approved — a discovered `.mcp.json` / \
                 `~/.claude.json` / project overlay may not spawn or dial without an \
                 approval recorded outside the repo; {}",
                import_fix_hint(server, origin.as_ref())
            ),
        }
    }
}

/// Whether `name` may be imported: imported names later participate in tool
/// prefixes and token-store lookup, so they must be one portable path component
/// (no separators, traversal aliases, controls, or Windows-reserved punctuation).
#[must_use]
pub fn is_portable_import_name(name: &str) -> bool {
    let mut chars = name.chars();
    let safe_shape = name.len() <= 128
        && chars.next().is_some_and(|ch| ch.is_ascii_alphanumeric())
        && chars.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_'));
    // Tool calls use `server__tool` on the wire. Reject names that contain that
    // separator either now or after the default hyphen-to-underscore mapping;
    // otherwise `split_once("__")` routes the call to the wrong server.
    let unambiguous_namespace = runtime_server_prefix_is_unambiguous(name, false)
        && runtime_server_prefix_is_unambiguous(name, true);
    // Windows treats these basenames as devices even when an extension follows
    // (`CON.json`, `LPT1.meta.json`, ...), so they are not portable token names.
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    let windows_device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || stem
            .strip_prefix("COM")
            .or_else(|| stem.strip_prefix("LPT"))
            .is_some_and(|number| {
                matches!(number, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9")
            });
    // Win32 strips trailing dots when resolving a path component, so a name
    // ending in `.` can alias a different token-store filename.
    safe_shape && unambiguous_namespace && !windows_device && !name.ends_with('.')
}

/// Quote `arg` for a paste-ready shell command: left bare if it is only
/// `[A-Za-z0-9._/~+-]`, else single-quoted with embedded `'` escaped as `'\''`.
#[must_use]
pub fn shell_quote_arg(arg: &str) -> String {
    if arg
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "._/~+-".contains(c))
    {
        arg.to_string()
    } else {
        format!("'{}'", arg.replace('\'', "'\\''"))
    }
}

/// The fix for a refused untrusted server: the exact `newt mcp import` command
/// for where it came from. Never puts an untrusted string into a paste-ready
/// command: a name that cannot be imported is Debug-quoted (escaping control
/// bytes) and no command is printed.
#[must_use]
pub fn import_fix_hint(server: &str, origin: Option<&McpOrigin>) -> String {
    if !is_portable_import_name(server) {
        return format!(
            "server {server:?} cannot be imported under that name; rename it in its source file"
        );
    }
    match origin {
        Some(McpOrigin::ClaudeUser) => {
            format!("adopt it as trusted with `newt mcp import --from-claude --name {server}`")
        }
        Some(McpOrigin::File(path)) => format!(
            "adopt it as trusted with `newt mcp import {} --name {server}`",
            shell_quote_arg(&path.to_string_lossy())
        ),
        None => format!(
            "adopt server {server:?} as trusted with `newt mcp import` on the file that \
             defines it (`newt mcp list` shows where each server came from)"
        ),
    }
}

/// An MCP server that PASSED [`admit`] — the unforgeable witness the transport
/// constructors require before they may spawn or dial. The inner reference is
/// private, so the ONLY way to obtain an `AdmittedServer` is through [`admit`];
/// and because the `newt-mcp-client` transport constructors (`StdioTransport::spawn`
/// and `HttpTransport::connect`) take `&AdmittedServer` — not a bare
/// `&McpServerEntry` — a spawn/dial of an un-admitted server does not type-check.
/// This guarantee is **structural**, not by-convention: step-1.2 (#1562 follow-up)
/// sealed the constructors so no call site — in-crate or downstream — can reach a
/// spawn without the witness. `entry()` hands back a read-only `&McpServerEntry`
/// for the transport to build against, which cannot reopen the bypass (the
/// constructors want the witness, not the entry).
#[derive(Debug, Clone, Copy)]
pub struct AdmittedServer<'a> {
    entry: &'a McpServerEntry,
}

impl<'a> AdmittedServer<'a> {
    /// The admitted entry, read-only, for the transport to spawn/dial against.
    pub fn entry(&self) -> &'a McpServerEntry {
        self.entry
    }
}

/// The single MCP admission gate: decide whether a configured server may be
/// connected — spawned, dialed, and its tools exposed — at all. This is where
/// `enabled ≠ trusted ≠ approved` separate: a disabled entry is refused; an
/// untrusted overlay fails closed (no approval-record type exists yet, and
/// headless has no interactive approval path); only a trusted, enabled entry is
/// admitted, returning an [`AdmittedServer`] witness the transport layer
/// requires. Both the TUI and the headless connection planners route through
/// here, so admission is decided in ONE place rather than two divergent loops.
pub fn admit(entry: &McpServerEntry) -> std::result::Result<AdmittedServer<'_>, AdmissionDenied> {
    if !entry.enabled || entry.suppress_import {
        return Err(AdmissionDenied::Disabled);
    }
    match entry.trust {
        McpTrust::Trusted => Ok(AdmittedServer { entry }),
        McpTrust::Untrusted => Err(AdmissionDenied::UntrustedNotApproved {
            server: entry.name.clone(),
            origin: entry.origin.clone(),
        }),
    }
}

// ---------------------------------------------------------------------------
// Secret-bearing MCP config values (`env` / `headers`)
// ---------------------------------------------------------------------------

/// The value of one `env` or `headers` entry on an [`McpServerEntry`].
///
/// Two shapes, distinguished structurally (serde `untagged`) so config stays
/// backward-compatible and Claude-Code-interoperable:
///
/// - a **plain string** deserializes to [`SecretValue::Literal`] (a bare Claude
///   `"env": { "TOKEN": "abc" }` value, or a newt literal). A literal may embed
///   `${...}` interpolation tokens (see [`interpolate`]) — including Claude's
///   `${VAR}` — resolved host-side at spawn.
/// - a **table** (`{ env = … }` / `{ file = … }` / `{ cmd = … }`) deserializes to
///   [`SecretValue::Ref`], the existing [`SecretRef`] secret-by-reference scheme,
///   for a value that is wholly a secret.
///
/// Both resolve, host-side and just before the confined spawn, into a redacting
/// [`Secret`] via [`SecretValue::resolve`] — so plaintext never lives in
/// `config.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum SecretValue {
    /// A literal string (may carry `${...}` interpolation tokens).
    Literal(String),
    /// A structured secret reference (`{ env | file | cmd }`).
    Ref(SecretRef),
}

impl SecretValue {
    /// Construct a literal value.
    pub fn literal(value: impl Into<String>) -> Self {
        Self::Literal(value.into())
    }

    /// Borrow the literal string, if this is a [`SecretValue::Literal`]. A
    /// [`SecretValue::Ref`] returns `None` (its value is not known until
    /// resolved).
    #[must_use]
    pub fn as_literal(&self) -> Option<&str> {
        match self {
            Self::Literal(s) => Some(s),
            Self::Ref(_) => None,
        }
    }

    /// Resolve this value to its [`Secret`], host-side.
    ///
    /// A [`SecretValue::Literal`] is `${...}`-interpolated (a token-free literal
    /// is returned verbatim); a [`SecretValue::Ref`] is resolved through
    /// [`SecretRef::resolve`]. A reference that resolves to nothing (missing env
    /// var / empty file / empty command output) is a hard error — a missing
    /// secret fails loudly at spawn, never silently empty.
    pub fn resolve(&self) -> Result<Secret> {
        match self {
            Self::Literal(s) => Ok(Secret::new(interpolate(s)?)),
            Self::Ref(r) => r.resolve()?.ok_or_else(|| {
                Error::Config(
                    "MCP secret reference resolved to nothing (missing env var, empty file, \
                     or empty command output)"
                        .to_string(),
                )
            }),
        }
    }
}

mod interpolation;
#[allow(unused_imports)]
pub use interpolation::interpolate;
#[allow(unused_imports)]
use interpolation::{
    classify_token, interpolate_with, is_env_identifier, resolve_token_live, InterpToken,
};

/// One discovered MCP server, in a shape that parses from both Claude Code's
/// `mcpServers` JSON entries and newt's `[[mcp_servers]]` TOML tables.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerEntry {
    /// Server name. In newt TOML this is the `name` field; for a Claude entry it
    /// is injected from the `mcpServers` map key (see [`parse_claude_mcp`]).
    #[serde(default)]
    pub name: String,

    /// Whether this server is connected at launch (`/mcp enable|disable` —
    /// #1149). Default true; a disabled entry stays in config, shows in
    /// `/mcp` as disabled, and costs nothing at startup.
    #[serde(default = "default_true")]
    pub enabled: bool,

    /// Explicit persistent authorization to expose this server's tools in the TUI.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub model_access: bool,

    /// Native disabled marker hiding a borrowed registration without adopting its transport.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub suppress_import: bool,

    /// Transport. Defaults to [`TransportKind::Stdio`] when absent.
    #[serde(default, rename = "type")]
    pub transport: TransportKind,

    /// stdio: the executable to spawn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// stdio: arguments to the executable.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// Operator-configured login command, executed as literal argv after confirmation.
    /// Only trusted, enabled stdio entries may offer it; borrowed configuration
    /// cannot supply host-side login commands.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub login_argv: Vec<String>,
    /// stdio: extra environment for the child. Each value is a [`SecretValue`]
    /// (a literal — possibly `${...}`-interpolated — or a `{ env | file | cmd }`
    /// reference), resolved host-side at spawn.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, SecretValue>,

    /// sse/http: the endpoint URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// sse/http: extra request headers. Each value is a [`SecretValue`] (a
    /// literal — possibly `${...}`-interpolated — or a `{ env | file | cmd }`
    /// reference), resolved host-side at connect.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, SecretValue>,

    /// Per-request timeout override, in seconds. `None` ⇒ the client's default
    /// (`newt_mcp_client::DEFAULT_REQUEST_TIMEOUT`). Raise it for a server whose
    /// tools legitimately run long — e.g. a routine engine that fans out across
    /// many repos and live APIs in a single `tools/call` — so the client does
    /// not give up on a call that is still making progress. The client clamps
    /// the resolved value to a sane ceiling. Accepts `requestTimeoutSecs` in
    /// Claude-format JSON.
    #[serde(
        default,
        alias = "requestTimeoutSecs",
        skip_serializing_if = "Option::is_none"
    )]
    pub request_timeout_secs: Option<u64>,

    /// Static OAuth public-client ID. When present, `newt auth` authenticates
    /// with this pre-registered public PKCE client instead of running dynamic
    /// client registration. Claude Code spells it as a nested
    /// `oauth.clientId`; newt TOML spells it `oauth_client_id`. Both are folded
    /// into this flat field at their respective parse funnels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_client_id: Option<String>,

    /// Pinned OAuth scopes (Claude's `oauth.scopes`): one RFC 6749 §3.3
    /// space-separated string. When present, `newt auth` requests exactly
    /// these scopes instead of the server-discovered set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_scopes: Option<String>,

    /// Operator-approved OAuth protected-resource identifier, for a server
    /// behind a gateway whose RFC 9728 metadata advertises a `resource` that
    /// differs from `url` (#3489). `newt auth` still dials `url`, but accepts
    /// the metadata only when its `resource` equals this value exactly, and
    /// asks the authorization server for it (RFC 8707). The saved login stays
    /// bound to `url`, like any other. Unset keeps the strict default: the
    /// advertised resource must equal `url`. Only newt's own configuration can
    /// set it: an entry in `mcp.toml`, or in the user's own `config.toml`. A
    /// borrowed Claude or Codex config cannot, and an entry from a project file
    /// (an ambient `./newt.toml` or a project `.newt/config.toml`) is never
    /// admitted for login at all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_resource: Option<String>,

    /// Fixed loopback callback port for a static client (Claude's
    /// `oauth.callbackPort`), matching a pre-registered redirect URI of the
    /// form `http://localhost:PORT/callback`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_callback_port: Option<u16>,

    /// Fixed path of the loopback callback newt registers for this server, for
    /// an authorization server that checks `redirect_uri` against fixed paths
    /// at its authorize endpoint (`/callback`). Unset, newt registers a path of
    /// its own per issuer. That path is what tells one server's response from
    /// another's (RFC 9700 §4.4) when the server does not advertise `iss`
    /// support (RFC 9207), and setting this gives that separation up for such a
    /// server. Dynamic registration only: a static `oauth_client_id` uses its
    /// callback port and `/callback`. Only newt's own configuration can set it,
    /// as for `oauth_resource`: a borrowed Claude or Codex config cannot, and an
    /// entry from a project file (an ambient `./newt.toml` or a project
    /// `.newt/config.toml`) is never admitted for login at all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_callback_path: Option<String>,

    /// Provenance / trust marker (#1301): whether this entry came from newt-owned
    /// config (TRUSTED — full secret resolution) or a borrowed Claude/project
    /// overlay (UNTRUSTED — literals verbatim, refs rejected). Set at discovery
    /// ([`discover`] / [`parse_claude_mcp`]); **never serialized** (`#[serde(skip)]`)
    /// and defaults to [`McpTrust::Trusted`] — see [`McpTrust`].
    #[serde(skip)]
    pub trust: McpTrust,

    /// Where a borrowed (untrusted) entry was discovered, so a refusal can name
    /// the exact `newt mcp import` command for that source. Set at discovery;
    /// **never serialized**; `None` for newt-owned entries and for borrowed ones
    /// whose file is not tracked (a resolved project overlay).
    #[serde(skip)]
    pub origin: Option<McpOrigin>,
}

/// The file a borrowed MCP entry came from — enough to build its import command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpOrigin {
    /// `~/.claude.json` — imported with `newt mcp import --from-claude`.
    ClaudeUser,
    /// A project file such as `<workspace>/.mcp.json` — imported by path.
    File(PathBuf),
}

impl McpServerEntry {
    /// The explicitly configured operator login, never a server-advertised command.
    pub fn operator_login_argv(&self) -> Option<&[String]> {
        (self.enabled
            && self.trust == McpTrust::Trusted
            && self.transport == TransportKind::Stdio
            && self
                .login_argv
                .first()
                .is_some_and(|program| !program.trim().is_empty()))
        .then_some(self.login_argv.as_slice())
    }

    /// Whether this entry has the fields its transport requires. An invalid
    /// entry (e.g. a stdio server with no `command`) is dropped during discovery
    /// rather than silently producing a server that can never connect.
    pub fn is_valid(&self) -> bool {
        if self.suppress_import {
            return self.trust == McpTrust::Trusted
                && !self.enabled
                && !self.model_access
                && self.command.is_none()
                && self.url.is_none()
                && self.oauth_client_id.is_none();
        }
        match self.transport {
            TransportKind::Stdio => self.command.is_some(),
            TransportKind::Sse | TransportKind::Http => self.url.is_some(),
        }
    }
}

/// Validate an entry for a comment-preserving write — shared by the config's
/// `[[mcp_servers]]` writer and the catalog's `[[servers]]` writer. An empty
/// name can never be addressed again; an entry failing [`McpServerEntry::is_valid`]
/// could never connect.
pub fn validate_entry_for_write(entry: &McpServerEntry) -> crate::error::Result<()> {
    if entry.name.trim().is_empty() {
        return Err(crate::error::Error::Config(
            "MCP server name cannot be empty".to_string(),
        ));
    }
    if !entry.is_valid() {
        let need = match entry.transport {
            TransportKind::Stdio => "a `command`",
            TransportKind::Sse | TransportKind::Http => "a `url`",
        };
        return Err(crate::error::Error::Config(format!(
            "a {} MCP server requires {need}",
            entry.transport.as_str()
        )));
    }
    Ok(())
}

/// Render an entry as a `toml_edit` table — the shape both writers append.
/// `description` (the catalog form) lands right after `name`. Defaults stay
/// implicit (no `enabled = true`, no `type = "stdio"`) so files stay minimal.
pub fn entry_to_toml_table(
    entry: &McpServerEntry,
    description: Option<&str>,
) -> crate::error::Result<toml_edit::Table> {
    let mut table = toml_edit::Table::new();
    table["name"] = toml_edit::value(&entry.name);
    if let Some(description) = description {
        table["description"] = toml_edit::value(description);
    }
    if !entry.enabled {
        table["enabled"] = toml_edit::value(false);
    }
    if entry.suppress_import {
        table["suppress_import"] = toml_edit::value(true);
    }
    if entry.model_access {
        table["model_access"] = toml_edit::value(true);
    }
    if entry.transport != TransportKind::Stdio {
        table["type"] = toml_edit::value(entry.transport.as_str());
    }
    if let Some(command) = &entry.command {
        table["command"] = toml_edit::value(command);
    }
    if !entry.args.is_empty() {
        table["args"] = toml_edit::value(toml_edit::Array::from_iter(&entry.args));
    }
    if !entry.login_argv.is_empty() {
        table["login_argv"] = toml_edit::value(toml_edit::Array::from_iter(&entry.login_argv));
    }
    if !entry.env.is_empty() {
        table["env"] = toml_edit::value(secret_map_to_inline_table(&entry.env));
    }
    if let Some(url) = &entry.url {
        table["url"] = toml_edit::value(url);
    }
    if !entry.headers.is_empty() {
        table["headers"] = toml_edit::value(secret_map_to_inline_table(&entry.headers));
    }
    if let Some(secs) = entry.request_timeout_secs {
        table["request_timeout_secs"] = toml_edit::value(i64::try_from(secs).map_err(|_| {
            crate::error::Error::Config(format!("request timeout {secs}s is out of range"))
        })?);
    }
    if let Some(client_id) = &entry.oauth_client_id {
        table["oauth_client_id"] = toml_edit::value(client_id);
    }
    if let Some(scopes) = &entry.oauth_scopes {
        table["oauth_scopes"] = toml_edit::value(scopes);
    }
    if let Some(resource) = &entry.oauth_resource {
        table["oauth_resource"] = toml_edit::value(resource);
    }
    if let Some(port) = entry.oauth_callback_port {
        table["oauth_callback_port"] = toml_edit::value(i64::from(port));
    }
    if let Some(path) = &entry.oauth_callback_path {
        table["oauth_callback_path"] = toml_edit::value(path);
    }
    Ok(table)
}

/// The written form of a default [`entry_to_toml_table`] leaves out, so a local
/// value reset to it can be overwritten in place with its comment kept. `None`
/// for an optional field, whose only default is absence.
#[allow(dead_code)]
pub fn implicit_default(key: &str) -> Option<toml_edit::Value> {
    match key {
        "enabled" => Some(true.into()),
        "type" => Some(TransportKind::Stdio.as_str().into()),
        "args" | "login_argv" => Some(toml_edit::Array::new().into()),
        "env" | "headers" => Some(toml_edit::InlineTable::new().into()),
        _ => None,
    }
}

/// Render a `SecretValue` as a `toml_edit` value: a literal becomes a string, a
/// reference becomes an inline table with only its set `{ env | file | cmd }`
/// key — the inverse of the `untagged` deserialize, so a config round-trips.
fn secret_value_to_toml(value: &SecretValue) -> toml_edit::Value {
    match value {
        SecretValue::Literal(s) => toml_edit::Value::from(s.as_str()),
        SecretValue::Ref(r) => {
            let mut table = toml_edit::InlineTable::new();
            if let Some(env) = &r.env {
                table.insert("env", env.as_str().into());
            }
            if let Some(file) = &r.file {
                table.insert("file", file.as_str().into());
            }
            if let Some(cmd) = &r.cmd {
                table.insert("cmd", cmd.as_str().into());
            }
            toml_edit::Value::InlineTable(table)
        }
    }
}

/// Render an `env` / `headers` map as one inline table (`{ K = V, … }`).
fn secret_map_to_inline_table(map: &BTreeMap<String, SecretValue>) -> toml_edit::InlineTable {
    let mut table = toml_edit::InlineTable::new();
    for (k, v) in map {
        table.insert(k, secret_value_to_toml(v));
    }
    table
}

/// Parse the `mcpServers` object out of a Claude Code config value
/// (`~/.claude.json` or a project `.mcp.json`). The server name is taken from
/// each map key. Unparseable entries are skipped, not fatal.
pub fn parse_claude_mcp(value: &serde_json::Value) -> Vec<McpServerEntry> {
    let Some(map) = value
        .get("mcpServers")
        .and_then(serde_json::Value::as_object)
    else {
        return Vec::new();
    };
    map.iter()
        .filter_map(|(name, entry)| {
            let mut parsed: McpServerEntry = serde_json::from_value(entry.clone()).ok()?;
            // The name lives in the map key, not the entry body.
            parsed.name = name.clone();
            // Fold Claude's nested `oauth` object into the flat fields; an
            // entry whose OAuth restrictions cannot be honoured is dropped.
            parse_claude_oauth(entry).ok()?.apply(&mut parsed);
            // A Claude/project overlay is borrowed, attacker-reachable config —
            // mark it UNTRUSTED at the single parse funnel so its secrets never
            // interpolate / execute a `${cmd:…}` or `{ cmd = … }` (#1301).
            parsed.trust = McpTrust::Untrusted;
            parsed.login_argv.clear();
            Some(parsed)
        })
        .collect()
}

/// Claude Code's nested `oauth` object, validated fail-closed. Only the
/// fields newt can honour are accepted: `clientId` (a pre-registered public
/// client), `scopes` (pinned requested scopes) and `callbackPort` (the fixed
/// port of the pre-registered `http://localhost:PORT/callback`). Anything
/// else — `authServerMetadataUrl`, a secret, an unknown key — refuses the
/// entry rather than being silently dropped.
#[derive(Default)]
struct ClaudeOAuth {
    client_id: Option<String>,
    scopes: Option<String>,
    callback_port: Option<u16>,
}

fn parse_claude_oauth(
    entry: &serde_json::Value,
) -> std::result::Result<ClaudeOAuth, McpImportIssue> {
    let Some(raw) = entry.get("oauth") else {
        return Ok(ClaudeOAuth::default());
    };
    let object = raw.as_object().ok_or(McpImportIssue::InvalidShape)?;
    if object
        .keys()
        .any(|key| !matches!(key.as_str(), "clientId" | "scopes" | "callbackPort"))
    {
        return Err(McpImportIssue::UnknownField);
    }
    let string = |key: &str, valid: fn(&str) -> bool| match object.get(key) {
        None => Ok(None),
        Some(serde_json::Value::String(value)) if valid(value) => Ok(Some(value.clone())),
        Some(_) => Err(McpImportIssue::InvalidShape),
    };
    let client_id = string("clientId", valid_oauth_client_id)?;
    let scopes = string("scopes", valid_oauth_scopes)?;
    let callback_port = match object.get("callbackPort") {
        None => None,
        Some(value) => Some(
            value
                .as_u64()
                .and_then(|port| u16::try_from(port).ok())
                .filter(|port| *port != 0)
                .ok_or(McpImportIssue::InvalidShape)?,
        ),
    };
    if callback_port.is_some() && client_id.is_none() {
        // Dynamic registration registers newt's own callback; a lone port
        // would be ignored, so refuse rather than drop it.
        return Err(McpImportIssue::UnsupportedSemantics);
    }
    Ok(ClaudeOAuth {
        client_id,
        scopes,
        callback_port,
    })
}

impl ClaudeOAuth {
    fn apply(self, entry: &mut McpServerEntry) {
        entry.oauth_client_id = self.client_id;
        entry.oauth_scopes = self.scopes;
        entry.oauth_callback_port = self.callback_port;
        // Borrowed config deserializes straight into the entry, so a flat
        // `oauth_resource` (#3489) or `oauth_callback_path` key would otherwise
        // survive. Each approves something for newt's own configuration only.
        entry.oauth_resource = None;
        entry.oauth_callback_path = None;
        entry.model_access = false;
        entry.suppress_import = false;
    }
}

/// An OAuth `client_id` newt will send: non-empty visible ASCII (RFC 6749
/// VSCHAR minus space), bounded. Padding or embedded whitespace is refused,
/// not trimmed.
#[must_use]
pub fn valid_oauth_client_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 256 && id.bytes().all(|byte| byte.is_ascii_graphic())
}

/// The visible ASCII characters RFC 3986 allows nowhere in a URI. A conforming
/// identifier has none of them, and refusing them keeps the
/// `oauth_resource = "<value>"` line a mismatch error offers valid TOML, with
/// the value it names, whatever a server advertised.
const NOT_URI_CHARACTERS: &[u8] = b"\"<>\\^`{|}";

/// An OAuth protected-resource identifier newt will approve and send as the RFC
/// 8707 `resource`: an `https` URL the MCP URL parser accepts
/// ([`canonical_mcp_http_url`]: a host, no userinfo, query or fragment), in
/// visible ASCII without a character RFC 3986 allows nowhere in a URI (a quote,
/// a backslash, a backtick, `<`, `>`, `^`, `{`, `|` or `}`), and bounded.
/// `newt auth` compares it with the server's metadata exactly, so nothing is
/// normalized here, including the scheme: it must be written `https://` in
/// lower case.
#[must_use]
pub fn valid_oauth_resource(resource: &str) -> bool {
    resource.len() <= 2048
        && resource.starts_with("https://")
        && resource
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && !NOT_URI_CHARACTERS.contains(&byte))
        && canonical_mcp_http_url(resource).is_ok()
}

/// A fixed OAuth callback path newt will register and serve: absolute, made of
/// non-empty segments of RFC 3986 unreserved characters, none a dot segment,
/// and bounded. Nothing is normalized or decoded, so the path newt registers is
/// the path its listener matches.
#[must_use]
pub fn valid_oauth_callback_path(path: &str) -> bool {
    path.len() <= 128
        && path.strip_prefix('/').is_some_and(|rest| {
            rest.split('/').all(|segment| {
                !matches!(segment, "" | "." | "..")
                    && segment.bytes().all(|byte| {
                        byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~')
                    })
            })
        })
}

/// An RFC 6749 §3.3 scope string: one or more NQCHAR tokens separated by
/// single spaces.
#[must_use]
pub fn valid_oauth_scopes(scopes: &str) -> bool {
    scopes.split(' ').all(|token| {
        !token.is_empty()
            && token
                .bytes()
                .all(|byte| byte.is_ascii_graphic() && byte != b'"' && byte != b'\\')
    })
}

const DIAGNOSTIC_TRANSPORT_NAMES: &[&str] = &["websocket", "ws", "wss", "grpc", "tcp", "unix"];

/// Why a borrowed MCP entry cannot be adopted. Only transport names and
/// project keys enter diagnostics. Server payloads can contain credentials.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpImportIssue {
    /// The source entry contains a field newt cannot preserve.
    UnknownField,
    /// The entry is not an object/table or has values of the wrong shape.
    InvalidShape,
    /// Transport or authority semantics cannot be preserved safely.
    UnsupportedSemantics,
    /// Only a recognized transport word is retained for diagnostics.
    UnknownTransport(Option<&'static str>),
    /// A project's `mcpServers` is present but is not an object.
    InvalidProjectServerList(String),
    /// Importing this project-local definition would widen its scope.
    UnsupportedScope(String),
}

impl std::fmt::Display for McpImportIssue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownField => f.write_str("unsupported fields"),
            Self::InvalidShape => f.write_str("an invalid entry shape"),
            Self::UnsupportedSemantics => {
                f.write_str("unsupported or ambiguous transport semantics")
            }
            Self::UnknownTransport(Some(name))
                if name.len() <= 32 && DIAGNOSTIC_TRANSPORT_NAMES.contains(name) =>
            {
                write!(f, "unknown transport {name:?}")
            }
            Self::UnknownTransport(_) => f.write_str("an unknown transport"),
            Self::InvalidProjectServerList(project) => {
                write!(
                    f,
                    "invalid mcpServers in project {project:?} (expected an object)"
                )
            }
            Self::UnsupportedScope(project) => {
                write!(f, "unsupported scope (project {project:?})")
            }
        }
    }
}

/// One independently rejected entry. `name` is absent when the source's
/// top-level MCP container itself has the wrong shape.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpImportRejection {
    pub name: Option<String>,
    pub issue: McpImportIssue,
}

/// Strict import parse result. Discovery remains best-effort and permissive;
/// explicit adoption consumes this report and must account for every entry.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct McpImportParseReport {
    pub entries: Vec<McpServerEntry>,
    pub rejected: Vec<McpImportRejection>,
    /// The newt `[[mcp_servers]]` keys each accepted entry's source spelled
    /// out, by server name. Deserialization cannot tell `"args": []` from an
    /// omitted `args`; a force import applies these keys even when empty or
    /// default and keeps local values only for the keys the source omits.
    pub provided: BTreeMap<String, BTreeSet<&'static str>>,
}

/// A source field and the newt `[[mcp_servers]]` keys it sets.
type ImportField = (&'static str, &'static [&'static str]);

/// Every field the strict Claude parser accepts, and the keys it sets.
const CLAUDE_IMPORT_FIELDS: &[ImportField] = &[
    ("enabled", &["enabled"]),
    ("type", &["type"]),
    ("command", &["command"]),
    ("args", &["args"]),
    ("env", &["env"]),
    ("url", &["url"]),
    ("headers", &["headers"]),
    ("request_timeout_secs", &["request_timeout_secs"]),
    ("requestTimeoutSecs", &["request_timeout_secs"]),
    (
        "oauth",
        &["oauth_client_id", "oauth_scopes", "oauth_callback_port"],
    ),
];

/// Every field the strict Codex parser accepts, and the keys it sets.
const CODEX_IMPORT_FIELDS: &[ImportField] = &[
    ("url", &["url"]),
    ("command", &["command"]),
    ("args", &["args"]),
    ("env", &["env"]),
    ("bearer_token_env_var", &["headers"]),
    ("http_headers", &["headers"]),
    ("env_http_headers", &["headers"]),
    ("env_vars", &["env"]),
    ("auth", &[]),
    ("oauth_client_id", &["oauth_client_id"]),
    ("startup_timeout_sec", &[]),
    ("tool_timeout_sec", &["request_timeout_secs"]),
    ("required", &[]),
    ("enabled", &["enabled"]),
];

fn import_field_supported(fields: &[ImportField], field: &str) -> bool {
    fields.iter().any(|(name, _)| *name == field)
}

/// Whether every import source format has a field that sets the newt `key`,
/// so advice to supply it in the source can be followed whatever the source.
#[allow(dead_code)]
pub fn every_import_format_sets(key: &str) -> bool {
    [CLAUDE_IMPORT_FIELDS, CODEX_IMPORT_FIELDS]
        .iter()
        .all(|fields| fields.iter().any(|(_, keys)| keys.contains(&key)))
}

fn provided_keys<'a>(
    fields: &[ImportField],
    present: impl IntoIterator<Item = &'a String>,
) -> BTreeSet<&'static str> {
    present
        .into_iter()
        .flat_map(|field| {
            fields
                .iter()
                .filter(move |(name, _)| *name == field.as_str())
                .flat_map(|(_, keys)| keys.iter().copied())
        })
        .collect()
}

/// A value-independent error for a Newt-owned MCP TOML file: what kind, and
/// the 1-based line and column where parsing stopped, when known.
///
/// TOML parser errors include the offending line, which may contain credentials.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpConfigError {
    /// The file is not valid TOML.
    Syntax(Option<(usize, usize)>),
    /// Valid TOML whose `mcp_servers` do not fit the MCP server schema.
    Shape(Option<(usize, usize)>),
}

impl McpConfigError {
    /// The 1-based line and column in `text` where a parser error `span`
    /// starts; the position quotes nothing from the file. A leading BOM,
    /// which the parser skips and an editor hides, is not a column.
    pub fn position(text: &str, span: Option<std::ops::Range<usize>>) -> Option<(usize, usize)> {
        let before = text.get(..span?.start)?;
        let before = before.strip_prefix('\u{feff}').unwrap_or(before);
        let line_start = before.rfind('\n').map_or(0, |newline| newline + 1);
        Some((
            before.matches('\n').count() + 1,
            before[line_start..].chars().count() + 1,
        ))
    }
}

impl std::fmt::Display for McpConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (what, at) = match self {
            Self::Syntax(at) => ("invalid MCP TOML syntax", at),
            Self::Shape(at) => ("invalid MCP config", at),
        };
        f.write_str(what)?;
        match at {
            Some((line, column)) => write!(f, " at line {line}, column {column}"),
            None => Ok(()),
        }
    }
}

impl std::error::Error for McpConfigError {}

/// Secret-safe syntax error for borrowed Codex TOML. The original TOML parser
/// error embeds the complete offending line, so it must never cross the CLI
/// diagnostic boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct McpImportSyntaxError;

impl std::fmt::Display for McpImportSyntaxError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("invalid configuration syntax")
    }
}

impl std::error::Error for McpImportSyntaxError {}

/// Value-independent reason an HTTP MCP URL cannot cross the explicit import
/// boundary. The variants deliberately carry no source text so callers can
/// report failures without echoing credentials embedded in a borrowed URL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpHttpUrlIssue {
    Invalid,
    UnsupportedScheme,
    UserInfo,
    Query,
    Fragment,
    MissingHost,
}

impl std::fmt::Display for McpHttpUrlIssue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Invalid => "an invalid URL",
            Self::UnsupportedScheme => "an unsupported URL scheme",
            Self::UserInfo => "URL userinfo",
            Self::Query => "a URL query",
            Self::Fragment => "a URL fragment",
            Self::MissingHost => "a URL without a hostname",
        })
    }
}

impl std::error::Error for McpHttpUrlIssue {}

/// One canonical representation used by import persistence and net grants.
/// Runtime consumers should use the same host value rather than reparsing with
/// transport-specific rules. IPv6 brackets are removed from `host`; domains are
/// lowercased and IDNA-normalized by `Url`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanonicalMcpHttpUrl {
    pub url: String,
    pub host: String,
}

/// Validate and canonicalize a remotely imported MCP URL. Imported URLs are
/// control-plane authority, not arbitrary web links: userinfo, every query, and
/// every fragment are rejected fail-closed because newt cannot prove those
/// components are credential-free.
pub fn canonical_mcp_http_url(
    raw: &str,
) -> std::result::Result<CanonicalMcpHttpUrl, McpHttpUrlIssue> {
    let parsed = url::Url::parse(raw).map_err(|_| McpHttpUrlIssue::Invalid)?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(McpHttpUrlIssue::UnsupportedScheme);
    }
    let raw_authority_has_userinfo = raw
        .split_once("://")
        .and_then(|(_, rest)| rest.split(['/', '?', '#']).next())
        .is_some_and(|authority| authority.contains('@'));
    if raw_authority_has_userinfo || !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(McpHttpUrlIssue::UserInfo);
    }
    if parsed.query().is_some() {
        return Err(McpHttpUrlIssue::Query);
    }
    if parsed.fragment().is_some() {
        return Err(McpHttpUrlIssue::Fragment);
    }
    let host = parsed
        .host_str()
        .filter(|host| !host.is_empty())
        .ok_or(McpHttpUrlIssue::MissingHost)?
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    Ok(CanonicalMcpHttpUrl {
        url: parsed.to_string(),
        host,
    })
}

/// Whether `next` names a different MCP endpoint than `previous`. URLs are
/// compared in canonical form, so a respelling is not a move but a resource
/// path change (`/mcp` → `/mcp/`) is: a saved login is bound to the exact
/// resource, and configured credentials to the destination they were set for.
#[must_use]
pub fn mcp_endpoint_changed(previous: Option<&str>, next: Option<&str>) -> bool {
    let canonical = |url: Option<&str>| {
        url.map(|url| canonical_mcp_http_url(url).map_or_else(|_| url.to_owned(), |c| c.url))
    };
    canonical(previous) != canonical(next)
}

fn portable_env_names<T>(values: &BTreeMap<String, T>) -> bool {
    let mut canonical = std::collections::BTreeSet::new();
    values
        .keys()
        .all(|name| is_safe_env_var_name(name) && canonical.insert(name.to_ascii_uppercase()))
}

fn portable_header_names<T>(values: &BTreeMap<String, T>) -> bool {
    let mut canonical = std::collections::BTreeSet::new();
    values.keys().all(|name| {
        is_safe_http_header_name(name)
            && !is_transport_owned_mcp_header(name)
            && canonical.insert(name.to_ascii_lowercase())
    })
}

/// Headers owned by the streamable-HTTP MCP transport. Allowing an imported
/// connector to configure any of these would either change the request origin
/// or conflict with the session/protocol values negotiated by the client.
#[must_use]
pub fn is_transport_owned_mcp_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "host" | "mcp-protocol-version" | "mcp-session-id"
    )
}

/// Strict, import-only Claude parser. Unlike discovery, adoption rejects
/// unknown fields and ambiguous transport shapes instead of silently erasing
/// semantics before stamping an entry trusted.
#[must_use]
pub fn parse_claude_mcp_for_import(value: &serde_json::Value) -> McpImportParseReport {
    let mut report = McpImportParseReport::default();
    if let Some(projects) = value["projects"].as_object() {
        for (project, config) in projects {
            if let Some(servers) = claude_import_server_map(config, Some(project), &mut report) {
                report
                    .rejected
                    .extend(servers.keys().map(|name| McpImportRejection {
                        name: Some(name.clone()),
                        issue: McpImportIssue::UnsupportedScope(project.clone()),
                    }));
            }
        }
    }
    let Some(servers) = claude_import_server_map(value, None, &mut report) else {
        return report;
    };
    for (name, raw) in servers {
        let Some(object) = raw.as_object() else {
            report.rejected.push(McpImportRejection {
                name: Some(name.clone()),
                issue: McpImportIssue::InvalidShape,
            });
            continue;
        };
        if let Some(kind) = raw["type"]
            .as_str()
            .filter(|kind| TransportKind::from_keyword(kind).is_none())
        {
            // A pasted credential can look like a transport token. Keep only a
            // fixed label so neither the reason nor its Debug output can echo it.
            let label = DIAGNOSTIC_TRANSPORT_NAMES
                .iter()
                .copied()
                .find(|word| *word == kind);
            report.rejected.push(McpImportRejection {
                name: Some(name.clone()),
                issue: McpImportIssue::UnknownTransport(label),
            });
            continue;
        }
        if object
            .keys()
            .any(|field| !import_field_supported(CLAUDE_IMPORT_FIELDS, field))
        {
            report.rejected.push(McpImportRejection {
                name: Some(name.clone()),
                issue: McpImportIssue::UnknownField,
            });
            continue;
        }
        let Ok(mut entry) = serde_json::from_value::<McpServerEntry>(raw.clone()) else {
            report.rejected.push(McpImportRejection {
                name: Some(name.clone()),
                issue: McpImportIssue::InvalidShape,
            });
            continue;
        };
        entry.name = name.clone();
        entry.trust = McpTrust::Untrusted;
        // Fold Claude's nested `oauth` object into the flat fields, refusing
        // the entry rather than dropping any restriction it carries.
        match parse_claude_oauth(raw) {
            Ok(oauth) => oauth.apply(&mut entry),
            Err(issue) => {
                report.rejected.push(McpImportRejection {
                    name: Some(name.clone()),
                    issue,
                });
                continue;
            }
        }
        let semantics_preserved = match entry.transport {
            TransportKind::Stdio => {
                entry.command.is_some()
                    && entry.url.is_none()
                    && entry.headers.is_empty()
                    && portable_env_names(&entry.env)
            }
            TransportKind::Http => {
                entry.url.is_some()
                    && entry.command.is_none()
                    && entry.args.is_empty()
                    && entry.env.is_empty()
                    && portable_header_names(&entry.headers)
            }
            // Newt's runtime deliberately skips legacy SSE, so adopting one
            // would report success for a connector that can never run.
            TransportKind::Sse => false,
        };
        if semantics_preserved {
            report.entries.push(entry);
            report.provided.insert(
                name.clone(),
                provided_keys(CLAUDE_IMPORT_FIELDS, object.keys()),
            );
        } else {
            report.rejected.push(McpImportRejection {
                name: Some(name.clone()),
                issue: McpImportIssue::UnsupportedSemantics,
            });
        }
    }
    report
}

fn claude_import_server_map<'a>(
    config: &'a serde_json::Value,
    project: Option<&str>,
    report: &mut McpImportParseReport,
) -> Option<&'a serde_json::Map<String, serde_json::Value>> {
    let servers = config.get("mcpServers")?;
    let map = servers.as_object();
    if map.is_none() {
        report.rejected.push(McpImportRejection {
            name: None,
            issue: project.map_or(McpImportIssue::InvalidShape, |path| {
                McpImportIssue::InvalidProjectServerList(path.to_owned())
            }),
        });
    }
    map
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SourcedCodexEnvVar {
    name: String,
    #[serde(default)]
    source: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum CodexEnvVar {
    Name(String),
    Sourced(SourcedCodexEnvVar),
}

impl CodexEnvVar {
    fn local_name(self) -> Option<String> {
        match self {
            Self::Name(name) => Some(name),
            Self::Sourced(SourcedCodexEnvVar { name, source }) => match source.as_deref() {
                None | Some("local") => Some(name),
                _ => None,
            },
        }
    }
}

/// A Codex `[mcp_servers.<name>]` table. [`CODEX_IMPORT_FIELDS`] has a row
/// for each field.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CodexEntry {
    url: Option<String>,
    command: Option<String>,
    args: Option<Vec<String>>,
    env: Option<BTreeMap<String, String>>,
    bearer_token_env_var: Option<String>,
    http_headers: Option<BTreeMap<String, String>>,
    env_http_headers: Option<BTreeMap<String, String>>,
    env_vars: Option<Vec<CodexEnvVar>>,
    auth: Option<String>,
    oauth_client_id: Option<String>,
    startup_timeout_sec: Option<u64>,
    tool_timeout_sec: Option<u64>,
    required: Option<bool>,
    enabled: Option<bool>,
}

/// Parse Codex's `[mcp_servers.<name>]` TOML tables into newt's shared MCP
/// representation.
///
/// Codex selects transport by shape rather than a `type` field: `url` is
/// streamable HTTP, while `command` (with optional `args`) is stdio. Entries
/// that mix the two shapes, contain fields newt cannot preserve without
/// widening access, or use an unknown field are dropped independently.
///
/// This parser deliberately imports credential *references*, never credential
/// values. `bearer_token_env_var` becomes an `Authorization` interpolation and
/// each `env_http_headers` value becomes a structured [`SecretRef`] environment
/// reference. Local `env_vars` are forwarded through the same reference type.
/// Literal `http_headers` and stdio `env` cannot be imported because Codex may
/// store plaintext credentials there. `tool_timeout_sec` maps to newt's
/// per-request timeout; `auth = "oauth"` is accepted because Newt performs
/// OAuth discovery. Startup timeouts are rejected because Newt cannot currently
/// preserve their failure contract.
/// Every result is marked
/// [`McpTrust::Untrusted`], matching other borrowed configuration; an explicit
/// `newt mcp import` is required before its process or endpoint may be used.
#[must_use]
pub fn parse_codex_mcp_toml(text: &str) -> Vec<McpServerEntry> {
    let Ok(document) = toml::from_str::<toml::Value>(text) else {
        return Vec::new();
    };
    let Some(servers) = document.get("mcp_servers").and_then(toml::Value::as_table) else {
        return Vec::new();
    };

    servers
        .iter()
        .filter_map(|(name, value)| {
            if name.trim().is_empty() {
                return None;
            }
            let parsed: CodexEntry = value.clone().try_into().ok()?;
            if parsed
                .oauth_client_id
                .as_deref()
                .is_some_and(|id| !valid_oauth_client_id(id))
            {
                return None;
            }
            let CodexEntry {
                url,
                command,
                args,
                env,
                bearer_token_env_var,
                http_headers,
                env_http_headers,
                env_vars,
                auth,
                oauth_client_id,
                startup_timeout_sec,
                tool_timeout_sec,
                required,
                enabled,
            } = parsed;

            // Newt discovers OAuth automatically, so Codex's default `oauth`
            // intent carries over without storing an extra field. ChatGPT
            // session auth, required-startup semantics, and a per-connector
            // startup timeout cannot be preserved; accepting any of them would
            // silently change authority or failure behavior.
            if auth.as_deref().is_some_and(|kind| kind != "oauth")
                || required.unwrap_or(false)
                || startup_timeout_sec.is_some()
            {
                return None;
            }

            match (url, command) {
                (Some(url), None) => {
                    // `args` and `env` are stdio-only. Their presence alongside
                    // a URL is an ambiguous transport, even when empty.
                    if args.is_some()
                        || env.is_some()
                        || env_vars.is_some()
                        || url.trim().is_empty()
                    {
                        return None;
                    }
                    if http_headers
                        .as_ref()
                        .is_some_and(|values| !portable_header_names(values))
                    {
                        return None;
                    }

                    let mut headers = BTreeMap::new();
                    let mut canonical_header_names = std::collections::BTreeSet::new();
                    for (header, env_var) in env_http_headers.unwrap_or_default() {
                        if !is_safe_http_header_name(&header)
                            || is_transport_owned_mcp_header(&header)
                            || !is_safe_env_var_name(&env_var)
                            || !canonical_header_names.insert(header.to_ascii_lowercase())
                        {
                            return None;
                        }
                        headers.insert(
                            header,
                            SecretValue::Ref(SecretRef {
                                env: Some(env_var),
                                ..Default::default()
                            }),
                        );
                    }
                    if let Some(env_var) = bearer_token_env_var {
                        if !is_safe_env_var_name(&env_var)
                            || !canonical_header_names.insert("authorization".to_string())
                        {
                            return None;
                        }
                        headers.insert(
                            "Authorization".to_string(),
                            SecretValue::literal(format!("Bearer ${{env:{env_var}}}")),
                        );
                    }

                    Some(McpServerEntry {
                        name: name.clone(),
                        enabled: enabled.unwrap_or(true),
                        model_access: false,
                        suppress_import: false,
                        transport: TransportKind::Http,
                        command: None,
                        args: Vec::new(),
                        env: BTreeMap::new(),
                        url: Some(url),
                        headers,
                        login_argv: Vec::new(),
                        request_timeout_secs: tool_timeout_sec,
                        oauth_client_id,
                        oauth_scopes: None,
                        oauth_resource: None,
                        oauth_callback_port: None,
                        oauth_callback_path: None,
                        trust: McpTrust::Untrusted,
                        origin: None,
                    })
                }
                (None, Some(command)) => {
                    // HTTP credential fields are invalid on a stdio entry. The
                    // literal stdio `env` map itself is accepted but omitted:
                    // there is no safe way to distinguish configuration from a
                    // plaintext token in Codex's string-to-string map.
                    if bearer_token_env_var.is_some()
                        || http_headers.is_some()
                        || env_http_headers.is_some()
                        || auth.is_some()
                        || command.trim().is_empty()
                    {
                        return None;
                    }
                    if env
                        .as_ref()
                        .is_some_and(|values| !portable_env_names(values))
                    {
                        return None;
                    }
                    let mut forwarded_env = BTreeMap::new();
                    let mut canonical_env_names = std::collections::BTreeSet::new();
                    for env_var in env_vars.unwrap_or_default() {
                        let name = env_var.local_name()?;
                        if !is_safe_env_var_name(&name)
                            || !canonical_env_names.insert(name.to_ascii_uppercase())
                        {
                            return None;
                        }
                        forwarded_env.insert(
                            name.clone(),
                            SecretValue::Ref(SecretRef {
                                env: Some(name),
                                ..Default::default()
                            }),
                        );
                    }

                    Some(McpServerEntry {
                        name: name.clone(),
                        enabled: enabled.unwrap_or(true),
                        model_access: false,
                        suppress_import: false,
                        transport: TransportKind::Stdio,
                        command: Some(command),
                        args: args.unwrap_or_default(),
                        env: forwarded_env,
                        url: None,
                        headers: BTreeMap::new(),
                        login_argv: Vec::new(),
                        request_timeout_secs: tool_timeout_sec,
                        oauth_client_id: None,
                        oauth_scopes: None,
                        oauth_resource: None,
                        oauth_callback_port: None,
                        oauth_callback_path: None,
                        trust: McpTrust::Untrusted,
                        origin: None,
                    })
                }
                // Neither transport, or both transports at once.
                _ => None,
            }
        })
        .collect()
}

/// Strict Codex parser for explicit adoption. The discovery parser above keeps
/// its best-effort behavior; this wrapper accounts for every source entry and
/// converts syntax failures to a source-text-free error.
pub fn parse_codex_mcp_toml_for_import(
    text: &str,
) -> std::result::Result<McpImportParseReport, McpImportSyntaxError> {
    let document = toml::from_str::<toml::Value>(text).map_err(|_| McpImportSyntaxError)?;
    let Some(raw_servers) = document.get("mcp_servers") else {
        return Ok(McpImportParseReport::default());
    };
    let Some(raw_servers) = raw_servers.as_table() else {
        return Ok(McpImportParseReport {
            entries: Vec::new(),
            rejected: vec![McpImportRejection {
                name: None,
                issue: McpImportIssue::InvalidShape,
            }],
            provided: BTreeMap::new(),
        });
    };

    let entries = parse_codex_mcp_toml(text);
    let accepted: BTreeMap<&str, TransportKind> = entries
        .iter()
        .map(|entry| (entry.name.as_str(), entry.transport))
        .collect();
    let mut rejected = Vec::new();
    let mut provided = BTreeMap::new();
    for (name, raw) in raw_servers {
        if let Some(transport) = accepted.get(name.as_str()) {
            if let Some(table) = raw.as_table() {
                let mut keys = provided_keys(CODEX_IMPORT_FIELDS, table.keys());
                // The stdio branch drops a client id, so it decides none there.
                if *transport == TransportKind::Stdio {
                    keys.remove("oauth_client_id");
                }
                provided.insert(name.clone(), keys);
            }
            continue;
        }
        let issue = match raw.as_table() {
            None => McpImportIssue::InvalidShape,
            Some(table)
                if table
                    .keys()
                    .any(|field| !import_field_supported(CODEX_IMPORT_FIELDS, field)) =>
            {
                McpImportIssue::UnknownField
            }
            // As in a Claude source, an unusable client id is a bad value.
            Some(table)
                if table
                    .get("oauth_client_id")
                    .is_some_and(|id| !id.as_str().is_some_and(valid_oauth_client_id)) =>
            {
                McpImportIssue::InvalidShape
            }
            Some(_) => McpImportIssue::UnsupportedSemantics,
        };
        rejected.push(McpImportRejection {
            name: Some(name.clone()),
            issue,
        });
    }
    Ok(McpImportParseReport {
        entries,
        rejected,
        provided,
    })
}

/// Count fields omitted by [`parse_codex_mcp_toml`] because Codex represents
/// their values as plaintext strings. Keys and values are never copied into this
/// result, so an importer can fail loudly without trusting source-controlled
/// diagnostic text.
#[must_use]
pub fn codex_mcp_omitted_field_counts(text: &str) -> BTreeMap<String, usize> {
    let Ok(document) = toml::from_str::<toml::Value>(text) else {
        return BTreeMap::new();
    };
    let Some(servers) = document.get("mcp_servers").and_then(toml::Value::as_table) else {
        return BTreeMap::new();
    };

    let mut omitted = BTreeMap::new();
    for (name, value) in servers {
        let Some(table) = value.as_table() else {
            continue;
        };
        let mut count = 0;
        for source in ["env", "http_headers"] {
            let Some(values) = table.get(source).and_then(toml::Value::as_table) else {
                continue;
            };
            count += values.len();
        }
        if count > 0 {
            omitted.insert(name.clone(), count);
        }
    }
    omitted
}

/// Restrict imported environment references to portable shell variable names.
fn is_safe_env_var_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    matches!(bytes.next(), Some(b'A'..=b'Z' | b'a'..=b'z' | b'_'))
        && bytes.all(|b| matches!(b, b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_'))
}

/// RFC 9110 `token` syntax used for HTTP field names.
fn is_safe_http_header_name(name: &str) -> bool {
    !name.is_empty()
        && name.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'!' | b'#'
                        | b'$'
                        | b'%'
                        | b'&'
                        | b'\''
                        | b'*'
                        | b'+'
                        | b'-'
                        | b'.'
                        | b'^'
                        | b'_'
                        | b'`'
                        | b'|'
                        | b'~'
                )
        })
}

/// Read + parse a Claude-format MCP config file. Missing or malformed files
/// yield an empty list (discovery is best-effort, never fatal).
fn load_claude_file(path: &Path) -> Vec<McpServerEntry> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
        return Vec::new();
    };
    parse_claude_mcp(&value)
}

/// Parse a newt-owned `mcp.toml` document — a bare `[[mcp_servers]]` array in
/// the exact same schema as `config.toml`'s section. Best-effort: a malformed
/// document yields an empty list (discovery is never fatal — mirrors
/// [`load_claude_file`]). Pure.
pub fn parse_newt_mcp_toml(text: &str) -> Vec<McpServerEntry> {
    parse_newt_mcp_toml_checked(text).unwrap_or_default()
}

/// Parse a Newt-owned MCP TOML document without discarding syntax or shape
/// errors. Management commands use this instead of discovery's best-effort
/// parser so malformed files cannot look empty and be overwritten.
pub fn parse_newt_mcp_toml_checked(
    text: &str,
) -> std::result::Result<Vec<McpServerEntry>, McpConfigError> {
    #[derive(Deserialize, Default)]
    struct Doc {
        #[serde(default)]
        mcp_servers: Vec<McpServerEntry>,
    }

    let at = |error: toml::de::Error| McpConfigError::position(text, error.span());
    toml::from_str::<toml::Table>(text).map_err(|error| McpConfigError::Syntax(at(error)))?;
    toml::from_str::<Doc>(text)
        .map(|doc| doc.mcp_servers)
        .map_err(|error| McpConfigError::Shape(at(error)))
}

/// Which of one file's `entries` is the one named `name`: the first valid
/// entry, which discovery keeps, else the first, which `newt mcp list` flags
/// as dropped. The writers and the import read and edit this one (#2915).
#[must_use]
pub fn effective_entry_index(entries: &[McpServerEntry], name: &str) -> Option<usize> {
    let named = || {
        entries
            .iter()
            .enumerate()
            .filter(move |(_, entry)| entry.name == name)
    };
    named()
        .find(|(_, entry)| entry.is_valid())
        .or_else(|| named().next())
        .map(|(index, _)| index)
}

/// Read + parse a newt-owned `~/.newt/mcp.toml`. A missing file is empty; one
/// that cannot be read or parsed is a value-independent diagnostic, so it never
/// looks like a file with no servers (#2915).
fn load_newt_mcp_toml(path: &Path) -> std::result::Result<Vec<McpServerEntry>, String> {
    newt_mcp_file_servers(path, std::fs::read_to_string(path))
}

/// [`load_newt_mcp_toml`] over an already-attempted read. Pure.
fn newt_mcp_file_servers(
    path: &Path,
    read: std::io::Result<String>,
) -> std::result::Result<Vec<McpServerEntry>, String> {
    let skipped = "its MCP servers were not loaded";
    match read {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(format!("{}: {error}; {skipped}", path.display())),
        Ok(text) => parse_newt_mcp_toml_checked(&text)
            .map_err(|error| format!("{}: {error}; {skipped}", path.display())),
    }
}

/// Whether `a` and `b` name one member of the `[[mcp_servers]]` map `field`:
/// HTTP header names are case-insensitive, environment variable names are not.
#[must_use]
pub fn same_mcp_map_member(field: &str, a: &str, b: &str) -> bool {
    if field == "headers" {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

/// Whether `entry` configures an `Authorization` header (any value).
pub fn has_configured_authorization_header(entry: &McpServerEntry) -> bool {
    entry
        .headers
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("authorization"))
}

/// Any header whose value is a credential reference (`{ env | file | cmd }` or
/// a whole `${VAR}`), whatever its name: such a server owns its own auth and is
/// never sent to browser OAuth. A plain literal such as `Accept:
/// application/json` is protocol, not a credential (#3028).
pub fn has_credential_reference_header(entry: &McpServerEntry) -> bool {
    entry.headers.values().any(authorization_is_reference)
}

/// Configured Authorization credentials must remain references at rest. A raw
/// bearer string in TOML/borrowed JSON is easy to leak through audit, import,
/// or repository history; the auto-loaded OAuth token is injected only after
/// this check and is therefore unaffected.
pub fn authorization_is_reference(value: &SecretValue) -> bool {
    match value {
        SecretValue::Ref(_) => true,
        SecretValue::Literal(value) => {
            let candidate = value
                .trim()
                .strip_prefix("Bearer ")
                .unwrap_or_else(|| value.trim());
            candidate.len() > 3
                && candidate.starts_with("${")
                && candidate.ends_with('}')
                && !candidate[2..candidate.len() - 1].contains(['{', '}'])
        }
    }
}

/// The load-time auth completeness pass (#3038): one warning per admitted
/// HTTP server with no `Authorization` header, no credential-reference header,
/// no `oauth_client_id`, and no saved login the connect path can use.
///
/// `has_saved_login` is the caller's token store: the TUI passes its saved
/// OAuth check; headless, which loads no saved login, passes `|_| false`. A
/// missing `oauth_client_id` alone is not a gap: `newt auth` registers a client
/// dynamically (RFC 7591) when the authorization server allows it, so a server
/// with a usable saved login is not warned. Pure; callers emit the lines
/// before their first connect.
pub fn missing_auth_warnings(
    entries: &[McpServerEntry],
    has_saved_login: &dyn Fn(&McpServerEntry) -> bool,
) -> Vec<String> {
    entries
        .iter()
        .filter(|entry| {
            entry.transport == TransportKind::Http
                && entry.url.is_some()
                && admit(entry).is_ok()
                && !has_configured_authorization_header(entry)
                && !has_credential_reference_header(entry)
                && entry.oauth_client_id.is_none()
                && !has_saved_login(entry)
        })
        .map(|entry| {
            let name = &entry.name;
            format!(
                "MCP server `{name}` (http) has no auth: no `headers.Authorization`, no `oauth_client_id`, no usable saved login; run `newt auth {name}`, or set one of those keys"
            )
        })
        .collect()
}

/// The exact server prefix emitted into MCP tool names for this runtime mode.
/// Every discovery, catalog, and routing surface uses this function so a
/// sanitized collision cannot become a first-match dispatch ambiguity.
#[must_use]
pub fn runtime_server_prefix(name: &str, sanitize: bool) -> String {
    use std::fmt::Write as _;

    if !sanitize {
        return name.to_owned();
    }
    let mut prefix = String::with_capacity(name.len());
    for ch in name.chars() {
        match ch {
            '-' => prefix.push('_'),
            'a'..='z' | 'A'..='Z' | '0'..='9' | '_' => prefix.push(ch),
            // Use only letters and digits in an escape so adjacent characters
            // cannot manufacture the reserved double-underscore separator.
            _ => write!(prefix, "x{:x}x", u32::from(ch)).expect("writing to a String cannot fail"),
        }
    }
    prefix
}

/// Whether a server name can be losslessly separated from its remote tool
/// name under the runtime's `server__tool` wire convention.
#[must_use]
pub fn runtime_server_prefix_is_unambiguous(name: &str, sanitize: bool) -> bool {
    !runtime_server_prefix(name, sanitize).contains("__")
}

/// Discovery origin, retained for inspection without changing authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum McpSource {
    /// The resolved Newt configuration; individual entries retain their trust.
    Configuration,
    /// The user-owned Newt MCP file.
    UserMcpFile,
    /// Borrowed Claude user configuration.
    ClaudeUser,
    /// Borrowed workspace configuration.
    ClaudeProject,
}

/// A valid discovered entry and its source, before connection.
#[derive(Debug, Clone)]
pub struct DiscoveredMcpServer {
    /// The winning configuration, including its original trust marker.
    pub entry: McpServerEntry,
    /// Where discovery found it.
    pub source: McpSource,
}

/// A lower-precedence entry hidden by an existing tool namespace.
#[derive(Debug, Clone)]
pub struct McpConflict {
    /// The hidden server name.
    pub name: String,
    /// Its discovery source.
    pub source: McpSource,
    /// The selected server owning the emitted namespace.
    pub winner: String,
}

/// An ephemeral discovery view. It grants no authority and contains no resolved secrets.
#[derive(Debug, Default)]
pub struct McpDiscoveryReport {
    /// Valid entries in precedence order.
    pub servers: Vec<DiscoveredMcpServer>,
    /// Valid entries shadowed by an earlier namespace.
    pub conflicts: Vec<McpConflict>,
    /// Newt-owned sources that could not be loaded, as value-independent
    /// messages. Discovery continues without them, but says so.
    pub diagnostics: Vec<String>,
}

fn dedup_report(sources: Vec<DiscoveredMcpServer>, sanitize: bool) -> McpDiscoveryReport {
    let mut seen = BTreeMap::new();
    let mut report = McpDiscoveryReport::default();
    for server in sources {
        let entry = &server.entry;
        if !entry.is_valid() || !runtime_server_prefix_is_unambiguous(&entry.name, sanitize) {
            continue;
        }
        let prefix = runtime_server_prefix(&entry.name, sanitize);
        if let Some(winner) = seen.get(&prefix) {
            report.conflicts.push(McpConflict {
                name: entry.name.clone(),
                source: server.source,
                winner: String::clone(winner),
            });
        } else {
            seen.insert(prefix, entry.name.clone());
            report.servers.push(server);
        }
    }
    report
}

#[cfg(test)]
fn dedup_valid_first_wins(sources: Vec<McpServerEntry>, sanitize: bool) -> Vec<McpServerEntry> {
    dedup_report(
        sources
            .into_iter()
            .map(|entry| DiscoveredMcpServer {
                entry,
                source: McpSource::Configuration,
            })
            .collect(),
        sanitize,
    )
    .servers
    .into_iter()
    .map(|server| server.entry)
    .collect()
}

/// Resolve the merged, deduped MCP server list.
///
/// Sources, in precedence order (earlier wins on a name clash):
/// 1. `newt_servers` — newt's own `config.toml` `[[mcp_servers]]`.
/// 2. `~/.newt/mcp.toml` — the newt-owned broken-out source (`newt_mcp_toml`
///    path; pass `None` to skip). Same `[[mcp_servers]]` schema as (1).
/// 3. `~/.claude.json` `mcpServers` — Claude Code user config (`home`; `None`
///    skips it).
/// 4. `<workspace>/.mcp.json` `mcpServers` — Claude Code project config.
///
/// Both newt-owned sources (1, 2) outrank the borrowed Claude overlays. On a
/// name clash the higher-precedence source wins; invalid entries are dropped.
/// Missing/malformed sources are non-fatal.
pub fn discover(
    newt_servers: &[McpServerEntry],
    newt_mcp_toml: Option<&Path>,
    home: Option<&Path>,
    workspace: &Path,
) -> Vec<McpServerEntry> {
    discover_with_namespace_mode(newt_servers, newt_mcp_toml, home, workspace, false)
}

/// Discover with the caller's actual tool-name sanitization mode. When
/// sanitization is enabled, `foo-bar` and `foo_bar` claim the same emitted
/// prefix and only the higher-precedence entry survives. With it disabled the
/// raw names remain distinct.
pub fn discover_with_namespace_mode(
    newt_servers: &[McpServerEntry],
    newt_mcp_toml: Option<&Path>,
    home: Option<&Path>,
    workspace: &Path,
    sanitize_server_names: bool,
) -> Vec<McpServerEntry> {
    let report = discover_report_with_namespace_mode(
        newt_servers,
        newt_mcp_toml,
        home,
        workspace,
        sanitize_server_names,
    );
    for diagnostic in &report.diagnostics {
        tracing::warn!("{diagnostic}");
    }
    report
        .servers
        .into_iter()
        .map(|server| server.entry)
        .collect()
}

/// The same discovery and precedence used for connection, retaining origins and conflicts.
pub fn discover_report_with_namespace_mode(
    newt_servers: &[McpServerEntry],
    newt_mcp_toml: Option<&Path>,
    home: Option<&Path>,
    workspace: &Path,
    sanitize_server_names: bool,
) -> McpDiscoveryReport {
    // Resolved project entries retain Untrusted; native user files are trusted.
    // Borrowed parsers stamp Untrusted and strip operator-only login commands.
    let mut sources = Vec::new();
    let mut append = |entries: Vec<McpServerEntry>, source| {
        sources.extend(
            entries
                .into_iter()
                .map(|entry| DiscoveredMcpServer { entry, source }),
        );
    };
    append(newt_servers.to_vec(), McpSource::Configuration);
    let mut diagnostics = Vec::new();
    match newt_mcp_toml.map(load_newt_mcp_toml) {
        Some(Ok(entries)) => append(entries, McpSource::UserMcpFile),
        Some(Err(diagnostic)) => diagnostics.push(diagnostic),
        None => {}
    }
    // Borrowed files record where they came from, so a refusal can name the
    // import command for that exact file.
    let stamp = |mut entries: Vec<McpServerEntry>, origin: McpOrigin| {
        for entry in &mut entries {
            entry.origin = Some(origin.clone());
        }
        entries
    };
    if let Some(home) = home {
        append(
            stamp(
                load_claude_file(&home.join(".claude.json")),
                McpOrigin::ClaudeUser,
            ),
            McpSource::ClaudeUser,
        );
    }
    let project_file = workspace.join(".mcp.json");
    append(
        stamp(
            load_claude_file(&project_file),
            McpOrigin::File(project_file.clone()),
        ),
        McpSource::ClaudeProject,
    );
    McpDiscoveryReport {
        diagnostics,
        ..dedup_report(sources, sanitize_server_names)
    }
}

/// Every name serde accepts for a field of `T`, aliases included, read from
/// the derive itself, so a test can hold a hand-kept field list to it.
///
/// Gated behind `test-support` rather than `#[cfg(test)]`: the assertion that
/// consumes it drives `Config::with_mcp_server_merged`, which stayed in
/// newt-core, so the test lives there while the helper it checks lives here
/// (#MCP Refactor). `cfg(test)` would make it invisible across that boundary.
#[cfg(any(test, feature = "test-support"))]
pub fn serde_field_names<T: serde::de::DeserializeOwned>() -> &'static [&'static str] {
    use serde::de::{Error, Visitor};
    struct Names(std::cell::Cell<&'static [&'static str]>);
    impl<'de> serde::Deserializer<'de> for &Names {
        type Error = serde::de::value::Error;
        fn deserialize_any<V: Visitor<'de>>(
            self,
            _: V,
        ) -> std::result::Result<V::Value, Self::Error> {
            Err(Error::custom("field names only"))
        }
        fn deserialize_struct<V: Visitor<'de>>(
            self,
            _: &'static str,
            fields: &'static [&'static str],
            _: V,
        ) -> std::result::Result<V::Value, Self::Error> {
            self.0.set(fields);
            Err(Error::custom("field names only"))
        }
        serde::forward_to_deserialize_any! {
            bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
            bytes byte_buf option unit unit_struct newtype_struct seq tuple
            tuple_struct map enum identifier ignored_any
        }
    }
    let names = Names(std::cell::Cell::new(&[]));
    let _ = T::deserialize(&names);
    names.0.get()
}

#[cfg(test)]
#[path = "mcp_tests/mod.rs"]
mod tests;

// Model: GPT-5 | Harness: Codex | Operator: Shawn Hartsock | Time: 15:16 EDT | Date: 2026-08-12

// Model: gpt-6.2-astra | Harness: Codex | Operator: S Hartsock | Time: 01:28 EST | Date: 2026-12-10
