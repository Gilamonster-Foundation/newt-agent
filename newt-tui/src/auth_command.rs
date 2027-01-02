//! `newt auth` — the MCP OAuth status table and the interactive flow's driver.
//!
//! Discovers the HTTP-transport MCP servers, reports each one's auth state,
//! and for a named server runs the OAuth 2.1 PKCE flow. The flow itself lives
//! in [`super::mcp_token`] (`run_oauth_flow`, `auth_status`, `OAuthHopPolicy`)
//! and the admission rules in [`super::mcp`]; this is the command driver that
//! resolves config, picks the servers and prints for a human.

use super::*;

/// Carry the permission set and its exact host approvals through both OAuth
/// and the subsequent MCP handshake. A wildcard alone never grants a private host.
struct LoginGrants {
    caveats: newt_core::Caveats,
    hosts: Vec<String>,
}

impl LoginGrants {
    fn from_config(config: &newt_core::Config, workspace: &std::path::Path) -> Self {
        let permissions = config
            .tui
            .as_ref()
            .map(|tui| &tui.permissions)
            .cloned()
            .unwrap_or_default();
        Self {
            caveats: permissions.to_caveats(&workspace.to_string_lossy()),
            hosts: permissions.net,
        }
    }

    fn oauth_policy(&self) -> mcp_token::OAuthHopPolicy {
        mcp_token::OAuthHopPolicy::with_explicit_hosts(&self.caveats.net, &self.hosts)
    }
}

/// The servers `newt auth --all` and `/mcp login-all` sign in to (#3028), in
/// discovery order: admitted HTTP servers with no Authorization header and no
/// credential-reference header of any name (those own their auth) and no
/// usable saved OAuth login.
pub(crate) fn login_all_targets(
    entries: &[newt_mcp_config::mcp::McpServerEntry],
    env_lookup: &dyn Fn(&str) -> Option<String>,
    saved_oauth_valid: &dyn Fn(&newt_mcp_config::mcp::McpServerEntry) -> bool,
) -> Vec<newt_mcp_config::mcp::McpServerEntry> {
    entries
        .iter()
        .filter(|entry| {
            entry.transport == newt_mcp_config::mcp::TransportKind::Http
                && entry.url.is_some()
                && !mcp::has_configured_authorization_header(entry)
                && !mcp::has_credential_reference_header(entry)
                && classify_readiness(entry, env_lookup, saved_oauth_valid)
                    == McpReadiness::Configured
        })
        .cloned()
        .collect()
}

/// Sign in to each target in turn through `login` (#3028), writing a ✓/✗ line
/// per server and a summary to `out`. `stop` (Ctrl-C) ends the run early;
/// logins that already finished stay saved. An error when any login failed or
/// the run stopped, so `newt auth --all` exits non-zero.
pub(crate) fn login_all(
    targets: &[newt_mcp_config::mcp::McpServerEntry],
    mut login: impl FnMut(&newt_mcp_config::mcp::McpServerEntry) -> Result<(), String>,
    stop: &dyn Fn() -> bool,
    out: &mut dyn FnMut(&str),
) -> anyhow::Result<()> {
    login_batch(
        targets,
        |entry| &entry.name,
        |entry| BatchOutcome::Attempted(login(entry)),
        stop,
        out,
    )
}

pub(crate) enum BatchOutcome {
    Attempted(Result<(), String>),
    Skipped(Option<String>),
    Stopped,
}

#[derive(Default)]
pub(crate) struct BatchReport {
    total: usize,
    signed_in: usize,
    failed: usize,
    skipped: usize,
    rows: Vec<String>,
}

impl BatchReport {
    pub(crate) fn new(total: usize) -> Self {
        Self {
            total,
            ..Self::default()
        }
    }

    pub(crate) fn record(&mut self, name: &str, outcome: &BatchOutcome) {
        let result = match outcome {
            BatchOutcome::Attempted(Ok(())) => {
                self.signed_in += 1;
                "signed in".to_owned()
            }
            BatchOutcome::Attempted(Err(reason)) => {
                self.failed += 1;
                format!("failed · {reason}")
            }
            BatchOutcome::Skipped(reason) => {
                self.skipped += 1;
                match reason {
                    Some(reason) => format!("skipped · {reason}"),
                    None => "skipped by operator".into(),
                }
            }
            BatchOutcome::Stopped => "not attempted · batch stopped".into(),
        };
        self.rows.push(format!("{}  {result}", name.escape_debug()));
    }

    pub(crate) fn table(&self) -> String {
        format!(
            "Server  Result\n{}\n{}",
            self.rows.join("\n"),
            self.summary()
        )
    }

    fn remaining(&self) -> usize {
        self.total - self.signed_in - self.failed - self.skipped
    }

    pub(crate) fn summary(&self) -> String {
        let mut summary = format!(
            "signed in to {} of {} server(s)",
            self.signed_in, self.total
        );
        if self.failed > 0 {
            summary.push_str(&format!("; {} failed", self.failed));
        }
        if self.skipped > 0 {
            summary.push_str(&format!("; {} skipped", self.skipped));
        }
        if self.remaining() > 0 {
            summary.push_str(&format!("; stopped, {} not attempted", self.remaining()));
        }
        summary
    }
}

pub(crate) fn login_batch<T>(
    targets: &[T],
    name: impl Fn(&T) -> &str,
    mut step: impl FnMut(&T) -> BatchOutcome,
    stop: &dyn Fn() -> bool,
    out: &mut dyn FnMut(&str),
) -> anyhow::Result<()> {
    let mut report = BatchReport::new(targets.len());
    for target in targets {
        if stop() {
            break;
        }
        let name = name(target);
        let outcome = step(target);
        report.record(name, &outcome);
        let name = name.escape_debug();
        match outcome {
            BatchOutcome::Stopped => break,
            BatchOutcome::Skipped(Some(reason)) => out(&format!("  –  {name}  skipped · {reason}")),
            BatchOutcome::Skipped(None) => out(&format!("  –  {name}  skipped")),
            BatchOutcome::Attempted(Ok(())) => out(&format!("  ✓  {name}")),
            BatchOutcome::Attempted(Err(reason)) => out(&format!("  ✗  {name}  {reason}")),
        }
    }
    out(&report.summary());
    anyhow::ensure!(
        report.failed == 0 && report.remaining() == 0,
        "not every MCP login succeeded"
    );
    Ok(())
}

/// Saving the credential and using it are separate outcomes (#2914).
/// Connect to this registration alone and drop the catalog after checking it.
async fn finish_login(
    entry: &newt_mcp_config::mcp::McpServerEntry,
    grants: &LoginGrants,
    login: impl std::future::Future<Output = anyhow::Result<()>>,
) -> anyhow::Result<()> {
    login.await?;
    anyhow::ensure!(
        entry.transport == newt_mcp_config::mcp::TransportKind::Http,
        "OAuth requires an HTTP registration"
    );
    let count = Mcp::empty()
        .reconnect(entry, &grants.caveats, &grants.hosts, &[], None)
        .await
        .map_err(|error| error.context(mcp_token::LoginPhase::Reconnect))?;
    println!(
        "✓ Connected to `{}` · {count} tools",
        entry.name.escape_debug()
    );
    Ok(())
}

/// The single-server OAuth login `newt auth <server>` runs; `--all` loops it.
fn login_one(
    entry: &newt_mcp_config::mcp::McpServerEntry,
    grants: &LoginGrants,
    show_url: bool,
) -> anyhow::Result<()> {
    let name = entry.name.as_str();
    newt_mcp_config::mcp::admit(entry).map_err(|denied| {
        anyhow::anyhow!(
            "Server `{name}` is not admitted for authentication: {denied}. Import/approve it before running OAuth."
        )
    })?;
    if mcp::has_plaintext_authorization_header(entry) {
        anyhow::bail!(
            "Server `{name}` has an invalid plaintext Authorization credential; replace it with an environment/file reference before authenticating"
        );
    }
    if mcp::has_configured_authorization_header(entry) {
        anyhow::bail!(
            "Server `{name}` already has a configured Authorization credential; OAuth is not applicable unless that explicit header is removed"
        );
    }
    let configured_oauth = mcp_token::ConfiguredOAuth::from_entry(entry);
    let url = entry.url.clone().ok_or_else(|| {
        anyhow::anyhow!(
            "Server `{name}` not found in discovered HTTP MCP servers.\n\
                 Run `newt auth` (no argument) to list available servers."
        )
    })?;
    tokio::task::block_in_place(|| {
        let policy = grants.oauth_policy();
        let login = mcp_token::run_oauth_flow(name, &url, &configured_oauth, &policy, show_url);
        tokio::runtime::Handle::current().block_on(finish_login(entry, grants, login))
    })
}

/// Report auth status for every discovered HTTP MCP server, and optionally run
/// the interactive OAuth 2.1 PKCE browser flow for a named server.
///
/// `server_name = None` → print a status table and exit.
/// `server_name = Some(name)` → run the full browser-based flow for `name`.
/// `all` → run that flow for every server [`login_all_targets`] selects.
pub fn run_auth(server_name: Option<&str>, all: bool, show_url: bool) -> anyhow::Result<()> {
    // Discover the HTTP MCP servers from ~/.claude.json and ~/.newt/config.toml.
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(std::path::PathBuf::from);
    let workspace = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    let resolved = crate::migration_notices::read(|report| newt_core::Config::resolve(report))
        .map_err(|error| {
            anyhow::anyhow!(
                "failed to resolve {title} configuration: {error}",
                title = newt_core::build_info::agent_title()
            )
        })?;
    let grants = LoginGrants::from_config(&resolved, &workspace);
    let cfg_servers: Vec<newt_mcp_config::mcp::McpServerEntry> = resolved.mcp_servers;
    let mcp_toml = newt_core::Config::user_config_dir().map(|d| d.join("mcp.toml"));
    let entries = newt_mcp_config::mcp::discover(
        &cfg_servers,
        mcp_toml.as_deref(),
        home.as_deref(),
        &workspace,
    );

    // Collect HTTP-transport servers (the only ones that use OAuth).
    let http_servers: Vec<newt_mcp_config::mcp::McpServerEntry> = entries
        .into_iter()
        .filter(|e| e.transport == newt_mcp_config::mcp::TransportKind::Http)
        .filter(|e| e.url.is_some())
        .collect();

    if all {
        let targets = login_all_targets(
            &http_servers,
            &|v| std::env::var(v).ok(),
            &crate::mcp::saved_oauth_valid,
        );
        // Ctrl-C ends the process (newt auth installs no SIGINT handler);
        // each finished login is already saved.
        return login_all(
            &targets,
            |entry| login_one(entry, &grants, false).map_err(|error| format!("{error:#}")),
            &|| false,
            &mut |line| println!("{line}"),
        );
    }
    match server_name {
        None => {
            // List mode — print a table.
            println!("\nMCP server auth status:\n");
            for entry in &http_servers {
                match classify_readiness(
                    entry,
                    &|v| std::env::var(v).ok(),
                    &crate::mcp::saved_oauth_valid,
                ) {
                    McpReadiness::NotAdmitted => {
                        let denied = newt_mcp_config::mcp::admit(entry)
                            .expect_err("classified NotAdmitted implies admission denied");
                        println!("  !  {:<30}  not admitted: {denied}", entry.name);
                        continue;
                    }
                    McpReadiness::Authenticated => {
                        println!("  ✓  {:<30}  configured credential", entry.name);
                        continue;
                    }
                    McpReadiness::Configured => {}
                }
                let url = entry.url.clone().expect("HTTP entries were URL-filtered");
                let mut statuses = mcp_token::auth_status(&[(entry.name.clone(), url)]);
                let s = statuses.pop().expect("one auth status requested");
                let icon = match s.state {
                    mcp_token::AuthState::Valid => "✓",
                    mcp_token::AuthState::Expired => "↺",
                    mcp_token::AuthState::NeedsFlow => "○",
                    mcp_token::AuthState::NeedsMigration => "!",
                    mcp_token::AuthState::Unregistered => "✗",
                };
                let label = match s.state {
                    mcp_token::AuthState::Valid => "authenticated",
                    mcp_token::AuthState::Expired => "token expired (will refresh on connect)",
                    mcp_token::AuthState::NeedsFlow => "needs login  →  newt auth",
                    mcp_token::AuthState::NeedsMigration => {
                        "legacy/unbound auth state  →  newt auth"
                    }
                    mcp_token::AuthState::Unregistered => "no client registration",
                };
                println!("  {icon}  {:<30}  {label}", s.name);
            }
            println!(
                "\nRun `newt auth <server>` to authenticate a server, or `newt auth --all` for every server that needs it."
            );
            Ok(())
        }
        Some(name) => {
            // Flow mode — find the URL and run the browser flow.
            let url = http_servers
                .iter()
                .find(|entry| entry.name == name)
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "Server `{name}` not found in discovered HTTP MCP servers.\n\
                         Run `newt auth` (no argument) to list available servers."
                    )
                })?;
            login_one(url, &grants, show_url)
        }
    }
}

/// An admitted HTTP server entry with no credential, for tests of the login paths.
#[cfg(test)]
pub(crate) fn test_http_entry(name: &str) -> newt_mcp_config::mcp::McpServerEntry {
    newt_mcp_config::mcp::McpServerEntry {
        enabled: true,
        model_access: false,
        suppress_import: false,
        name: name.into(),
        transport: newt_mcp_config::mcp::TransportKind::Http,
        command: None,
        args: Vec::new(),
        env: std::collections::BTreeMap::new(),
        url: Some(format!("https://192.0.2.1/{name}")),
        headers: std::collections::BTreeMap::new(),
        login_argv: Vec::new(),
        request_timeout_secs: None,
        oauth_client_id: None,
        oauth_scopes: None,
        oauth_resource: None,
        oauth_callback_port: None,
        oauth_callback_path: None,
        trust: newt_mcp_config::mcp::McpTrust::Trusted,
        origin: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_policy_reloads_permanent_hosts_in_confined_and_full_access_config() {
        for (preset, grants) in [
            ("workspace_dev", r#"["*", "auth.example.test"]"#),
            ("full_access", r#"["auth.example.test"]"#),
            ("workspace_dev", r#"["auth.example.test"]"#),
        ] {
            let original = format!(
                "# Network approvals\n[tui.permissions]\npreset = \"{preset}\"\nnet = {grants} # Keep this note\n"
            );
            let saved = newt_core::Config::with_net_host(&original, "localhost").unwrap();
            assert!(saved.contains("# Network approvals"));
            assert!(saved.contains("# Keep this note"));
            let config: newt_core::Config = toml::from_str(&saved).unwrap();
            let policy =
                LoginGrants::from_config(&config, std::path::Path::new(".")).oauth_policy();
            assert!(policy.permits_host("auth.example.test"));
            assert!(policy.explicitly_grants_host("auth.example.test"));
            assert!(policy.permits_host("localhost"));
            assert!(policy.explicitly_grants_host("localhost"));
            assert!(!policy.explicitly_grants_host("127.0.0.2"));
            assert!(!policy.explicitly_grants_host("*"));
            assert_eq!(
                policy.permits_host("other.example.test"),
                preset == "full_access" || grants.contains("\"*\"")
            );
        }
    }

    #[test]
    fn auth_policy_keeps_default_and_confined_capabilities() {
        let default =
            LoginGrants::from_config(&newt_core::Config::default(), std::path::Path::new("."));
        assert!(!default.oauth_policy().permits_host("auth.example.test"));

        let config: newt_core::Config = toml::from_str(
            r#"
                [tui.permissions]
                preset = "workspace_dev"
                net = ["auth.example.test"]
            "#,
        )
        .unwrap();
        let policy = LoginGrants::from_config(&config, std::path::Path::new(".")).oauth_policy();
        assert!(policy.permits_host("auth.example.test"));
        assert!(policy.explicitly_grants_host("auth.example.test"));
        assert!(!policy.permits_host("other.example.test"));
    }

    use super::test_http_entry as http;

    /// #2914: the CLI used to report success as soon as OAuth saved a login.
    /// An independently denied connection must retain its exact host.
    #[tokio::test]
    async fn saved_login_still_needs_a_permitted_connection() {
        let entry = http("docs");
        let denied =
            LoginGrants::from_config(&newt_core::Config::default(), std::path::Path::new("."));
        let error = finish_login(&entry, &denied, async { Ok(()) })
            .await
            .unwrap_err();
        assert_eq!(
            error.downcast_ref::<mcp_token::LoginPhase>(),
            Some(&mcp_token::LoginPhase::Reconnect)
        );
        let required = error
            .downcast_ref::<newt_mcp_client::HttpNetGrantRequired>()
            .unwrap();
        assert_eq!(required.host, "192.0.2.1");
    }

    #[tokio::test]
    async fn failed_login_does_not_attempt_a_connection() {
        let denied =
            LoginGrants::from_config(&newt_core::Config::default(), std::path::Path::new("."));
        let error = finish_login(&http("docs"), &denied, async {
            anyhow::bail!("sign-in cancelled")
        })
        .await
        .unwrap_err();
        assert_eq!(error.to_string(), "sign-in cancelled");
    }

    /// #2914: a saved login must initialize and list tools without invoking any.
    #[tokio::test]
    async fn saved_login_checks_only_mcp_metadata() {
        use wiremock::{matchers::method, Mock, MockServer, ResponseTemplate};
        let peer = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(|request: &wiremock::Request| {
                let call: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
                let result = match call["method"].as_str().unwrap() {
                    "initialize" => serde_json::json!({
                        "protocolVersion": call["params"]["protocolVersion"],
                        "capabilities": {"tools": {}},
                        "serverInfo": {"name":"fixture", "version":"1"}
                    }),
                    "notifications/initialized" => return ResponseTemplate::new(202),
                    "tools/list" => serde_json::json!({"tools": []}),
                    method => panic!("unexpected method: {method}"),
                };
                ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "jsonrpc":"2.0", "id":call["id"], "result":result
                }))
            })
            .expect(3)
            .mount(&peer)
            .await;
        let mut entry = http("login-verification-fixture");
        entry.url = Some(format!("{}/mcp", peer.uri()));
        let config = toml::from_str(
            r#"[tui.permissions]
            net = ["127.0.0.1"]"#,
        )
        .unwrap();
        let grants = LoginGrants::from_config(&config, std::path::Path::new("."));
        finish_login(&entry, &grants, async { Ok(()) })
            .await
            .unwrap();
    }

    /// #3028: only admitted HTTP servers with no configured header/env
    /// credential and no valid saved login are signed in, in discovery order.
    #[test]
    fn login_all_targets_only_the_servers_that_need_a_login_3028() {
        let mut env_header = http("env-header");
        env_header.headers.insert(
            "Authorization".into(),
            newt_mcp_config::mcp::SecretValue::Literal("Bearer ${TOKEN}".into()),
        );
        let mut disabled = http("disabled");
        disabled.enabled = false;
        let mut stdio = http("stdio");
        stdio.transport = newt_mcp_config::mcp::TransportKind::Stdio;
        stdio.url = None;
        let entries = vec![
            http("needs-a"),
            http("signed-in"),
            env_header,
            disabled,
            stdio,
            http("needs-b"),
        ];
        let targets = login_all_targets(
            &entries,
            &|var| (var == "TOKEN").then(|| "secret".to_string()),
            &|entry| entry.name == "signed-in",
        );
        let names: Vec<&str> = targets.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["needs-a", "needs-b"]);
    }

    /// #3028: every target is attempted in order, each gets a ✓/✗ line, the
    /// summary counts them, and any failure makes the run an error (non-zero
    /// exit for `newt auth --all`).
    #[test]
    fn login_all_reports_each_server_and_fails_when_any_login_fails_3028() {
        let targets = vec![http("a"), http("b"), http("c")];
        let mut attempted = Vec::new();
        let mut out = Vec::new();
        let result = login_all(
            &targets,
            |entry| {
                attempted.push(entry.name.clone());
                if entry.name == "b" {
                    Err("HTTP 400".into())
                } else {
                    Ok(())
                }
            },
            &|| false,
            &mut |line| out.push(line.to_string()),
        );
        assert!(result.is_err(), "one failed login must fail the run");
        assert_eq!(attempted, ["a", "b", "c"]);
        assert_eq!(
            out,
            [
                "  ✓  a",
                "  ✗  b  HTTP 400",
                "  ✓  c",
                "signed in to 2 of 3 server(s); 1 failed",
            ]
        );

        let mut out = Vec::new();
        assert!(login_all(&targets, |_| Ok(()), &|| false, &mut |l| out
            .push(l.to_string()))
        .is_ok());
        assert_eq!(out.last().unwrap(), "signed in to 3 of 3 server(s)");
    }

    /// #3028: Ctrl-C stops the run; servers already signed in stay signed in
    /// and the rest are reported as not attempted.
    #[test]
    fn login_all_stops_on_interrupt_3028() {
        let targets = vec![http("a"), http("b"), http("c")];
        let stopped = std::cell::Cell::new(false);
        let mut attempted = Vec::new();
        let mut out = Vec::new();
        let result = login_all(
            &targets,
            |entry| {
                attempted.push(entry.name.clone());
                stopped.set(true);
                Ok(())
            },
            &|| stopped.get(),
            &mut |line| out.push(line.to_string()),
        );
        assert!(result.is_err());
        assert_eq!(attempted, ["a"]);
        assert_eq!(
            out.last().unwrap(),
            "signed in to 1 of 3 server(s); stopped, 2 not attempted"
        );
    }

    #[test]
    fn batch_answers_preserve_order_and_distinguish_skip_failure_and_stop() {
        let mut visited = Vec::new();
        let mut lines = Vec::new();
        let result = login_batch(
            &["one", "two", "three", "four", "five"],
            |name| name,
            |name| {
                visited.push(*name);
                match *name {
                    "one" => BatchOutcome::Skipped(None),
                    "two" => BatchOutcome::Attempted(Ok(())),
                    "three" => BatchOutcome::Attempted(Err("HTTP 403".into())),
                    "four" => BatchOutcome::Stopped,
                    _ => unreachable!(),
                }
            },
            &|| false,
            &mut |line| lines.push(line.to_owned()),
        );
        assert!(result.is_err());
        assert_eq!(visited, ["one", "two", "three", "four"]);
        assert_eq!(
            lines,
            [
                "  –  one  skipped",
                "  ✓  two",
                "  ✗  three  HTTP 403",
                "signed in to 1 of 5 server(s); 1 failed; 1 skipped; stopped, 2 not attempted",
            ]
        );
    }

    /// #3028 review: a server authenticated by a non-`Authorization`
    /// credential reference (`X-API-Key = { env = ... }`, a `file` ref, or a
    /// `${VAR}` literal) is not sent to browser OAuth; an ordinary protocol
    /// header is not a credential and does not exempt a server.
    #[test]
    fn login_all_skips_servers_with_any_credential_reference_header_3028() {
        use newt_core::agent_identity::SecretRef;
        use newt_mcp_config::mcp::SecretValue;
        let with_header = |name: &str, header: &str, value: SecretValue| {
            let mut entry = http(name);
            entry.headers.insert(header.into(), value);
            entry
        };
        let entries = vec![
            with_header(
                "env-key",
                "X-API-Key",
                SecretValue::Ref(SecretRef {
                    env: Some("MCP_REVIEW_KEY".into()),
                    file: None,
                    cmd: None,
                }),
            ),
            with_header(
                "file-key",
                "X-API-Key",
                SecretValue::Ref(SecretRef {
                    env: None,
                    file: Some("key.txt".into()),
                    cmd: None,
                }),
            ),
            with_header(
                "literal-ref",
                "X-Token",
                SecretValue::Literal("${MCP_REVIEW_KEY}".into()),
            ),
            with_header(
                "protocol-header",
                "Accept",
                SecretValue::Literal("application/json".into()),
            ),
        ];
        let targets = login_all_targets(
            &entries,
            &|var| (var == "MCP_REVIEW_KEY").then(|| "k".to_string()),
            &|_| false,
        );
        let names: Vec<&str> = targets.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["protocol-header"]);
        // The shared classifier agrees: an env credential header is a
        // configured credential whatever its name.
        assert_eq!(
            classify_readiness(&entries[0], &|_| Some("k".into()), &|_| false),
            McpReadiness::Authenticated
        );
    }

    /// #3489: `oauth_resource` and `oauth_callback_path` are honoured only from
    /// newt's own configuration. A project entry is `Untrusted`, and `login_one`
    /// refuses it at `admit`, before the login starts. This test has no async
    /// runtime, so a call that got past the gate would panic instead of
    /// returning this error.
    #[test]
    fn login_one_refuses_a_project_entry_that_names_an_oauth_approval_3489() {
        let mut entry = http("project");
        entry.trust = newt_mcp_config::mcp::McpTrust::Untrusted;
        entry.oauth_resource = Some("https://resource.example.test/mcp".into());
        entry.oauth_callback_path = Some("/callback".into());
        let policy =
            LoginGrants::from_config(&newt_core::Config::default(), std::path::Path::new("."));
        let error = login_one(&entry, &policy, false).unwrap_err().to_string();
        assert!(
            error.contains("Server `project` is not admitted for authentication"),
            "{error}"
        );
        // Control: the same entry from newt's own configuration passes the
        // gate, so the refusal above is the trust marker and nothing else.
        entry.trust = newt_mcp_config::mcp::McpTrust::Trusted;
        assert!(newt_mcp_config::mcp::admit(&entry).is_ok());
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 10:48 EST | Date: 2026-12-25
