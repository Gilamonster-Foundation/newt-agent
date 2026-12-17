use super::*;
use futures_util::{stream, StreamExt};
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};

/// Limit simultaneous handshakes so startup cannot launch a process per registration at once.
const MAX_STARTUP_CONNECTS: usize = 4;

#[derive(Clone, Copy, Debug)]
pub(crate) enum StartupCause {
    Connection,
    Cancelled,
    Namespace,
    HostGrant,
    Timeout,
}

impl StartupCause {
    pub(super) fn from_error(error: &anyhow::Error) -> Self {
        if error.is::<newt_mcp_client::HttpNetGrantRequired>() {
            Self::HostGrant
        } else if error.is::<tokio::time::error::Elapsed>()
            || error
                .downcast_ref::<reqwest::Error>()
                .is_some_and(|e| e.is_timeout())
            || error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::TimedOut)
        {
            Self::Timeout
        } else {
            Self::Connection
        }
    }

    pub(super) fn skipped(self, reason: String) -> McpStatus {
        McpStatus::Skipped {
            reason,
            cause: self,
            operator_stdio_detail: None,
            http_status: None,
        }
    }
}

fn may_prompt(entry: &McpServerEntry, has_gate: bool) -> bool {
    has_gate
        && entry.transport == TransportKind::Http
        && newt_core::mcp::admit(entry).is_ok()
        && !has_plaintext_authorization_header(entry)
}

fn startup_groups(
    entries: &[McpServerEntry],
    has_gate: bool,
) -> impl Iterator<Item = &[McpServerEntry]> {
    entries.chunk_by(move |a, b| !may_prompt(a, has_gate) && !may_prompt(b, has_gate))
}

async fn startup_io<T>(
    entry: &McpServerEntry,
    cancel: &AtomicBool,
    operation: impl Future<Output = anyhow::Result<T>>,
) -> anyhow::Result<T> {
    crate::mcp_manager::until_cancelled(cancel, async {
        tokio::time::timeout(newt_mcp_client::resolve_timeout(entry), operation).await?
    })
    .await
}

/// Poll independent handshakes as slots free up, then install results in discovery order.
async fn independent<T>(
    entries: &[McpServerEntry],
    cancel: &AtomicBool,
    start: impl AsyncFn(&McpServerEntry) -> T,
) -> Vec<T> {
    let mut completed = stream::iter(startup_mcp_entries(entries, Some(cancel)).enumerate())
        .map(|(index, entry)| {
            let attempt = start(entry);
            async move { (index, attempt.await) }
        })
        .buffer_unordered(MAX_STARTUP_CONNECTS)
        .collect::<Vec<_>>()
        .await;
    completed.sort_unstable_by_key(|(index, _)| *index);
    completed.into_iter().map(|(_, result)| result).collect()
}

impl Mcp {
    pub(crate) fn discover(
        workspace: &str,
        cfg_servers: &[McpServerEntry],
        sanitize: bool,
    ) -> Vec<McpServerEntry> {
        let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
        let mcp_toml = newt_core::Config::user_config_dir().map(|d| d.join("mcp.toml"));
        let entries = newt_core::mcp::discover_with_namespace_mode(
            cfg_servers,
            mcp_toml.as_deref(),
            home.as_deref(),
            std::path::Path::new(workspace),
            sanitize,
        );
        for warning in newt_core::mcp::missing_auth_warnings(&entries, &saved_oauth_usable) {
            tracing::warn!("{warning}");
        }
        entries
    }

    pub(crate) async fn connect(
        entries: Vec<McpServerEntry>,
        sanitize: bool,
        allow_insecure_hosts: &[String],
        authority: McpLaunchAuthority<'_>,
        explicit_net_hosts: &[String],
        (mut grant_net, cancel): (Option<&mut McpNetGrantPrompt<'_>>, &AtomicBool),
        progress: impl Fn(&str, bool),
    ) -> Self {
        let mut servers = Vec::new();
        let mut prefixes = std::collections::BTreeSet::new();
        let mut statuses = Vec::with_capacity(entries.len());
        let mut policy = (authority.caveats.clone(), explicit_net_hosts.to_vec());
        let has_gate = grant_net.is_some();
        let attempt =
            async |entry: &McpServerEntry,
                   policy: &mut (newt_core::Caveats, Vec<String>),
                   prompt: &mut Option<&mut McpNetGrantPrompt<'_>>| {
                if !entry.enabled || cancel.load(Ordering::Relaxed) {
                    return None;
                }
                progress(&entry.name, true);
                let connect = connect_entry(
                    entry,
                    authority.caveats,
                    policy,
                    allow_insecure_hosts,
                    prompt,
                    authority.protection.as_deref(),
                );
                let operation = startup_io(entry, cancel, authority.fs_bindings.scope(connect));
                let result = management::record_connect(entry, operation, |name, record| {
                    newt_core::flight_recorder::log_mcp_connect(name, record, authority.session);
                })
                .await;
                if let Err(error) = &result {
                    tracing::warn!("MCP server `{}` skipped: {error:#}", entry.name);
                }
                progress(&entry.name, false);
                (result.is_ok() || !cancel.load(Ordering::Relaxed)).then_some(result)
            };
        // Even an in-scope HTTP URL can require a host grant after DNS. Drain
        // earlier work before such an entry and finish its decision before starting later work.
        for group in startup_groups(&entries, has_gate) {
            let results = if may_prompt(&group[0], has_gate) {
                vec![attempt(&group[0], &mut policy, &mut grant_net).await]
            } else {
                independent(group, cancel, async |entry| {
                    attempt(entry, &mut policy.clone(), &mut None).await
                })
                .await
            };
            let mut results = results.into_iter();
            for entry in group {
                let status = match results.next().flatten() {
                    None if !entry.enabled => McpStatus::Disabled,
                    None => StartupCause::Cancelled.skipped("startup cancelled".into()),
                    Some(Err(error)) => McpStatus::from_error(&error),
                    Some(Ok(connected)) => {
                        let prefix = server_prefix(&connected.live.name, sanitize);
                        if prefixes.insert(prefix.clone()) {
                            let status = McpStatus::Connected {
                                tools: connected.live.tools.len(),
                                confinement: Confinement::from_sandbox(connected.live.sandbox_kind),
                                net: NetGate::from_posture(connected.live.net_posture),
                            };
                            servers.push(connected);
                            status
                        } else {
                            let reason =
                                format!("emitted namespace `{prefix}` is already connected");
                            tracing::warn!("MCP server `{}` skipped: {reason}", entry.name);
                            StartupCause::Namespace.skipped(reason)
                        }
                    }
                };
                statuses.push((entry.name.clone(), status));
            }
        }
        synchronize_http_reconnect_policy(&mut servers, &policy);
        let mut mcp = Self::from_launch(
            statuses,
            servers,
            authority.protection,
            sanitize,
            authority.grant_required,
            entries,
        );
        mcp.fs_bindings = authority.fs_bindings.clone();
        mcp
    }

    pub(crate) fn summary(&self) -> Option<String> {
        if self.statuses.is_empty() {
            return None;
        }
        let mut connected = 0;
        let mut muted = 0;
        let mut ready = None;
        let mut skipped = 0;
        let mut failed = 0;
        let mut reasons = std::collections::BTreeMap::new();
        for (name, status) in &self.statuses {
            let entry = self.status_entries.get(name);
            let (count, action) = match status {
                McpStatus::Connected { tools, .. } => {
                    connected += 1;
                    muted += usize::from(self.is_muted(name));
                    ready = Some((name, tools));
                    continue;
                }
                McpStatus::Disabled => (&mut skipped, "disabled — review settings in /mcp"),
                McpStatus::Skipped {
                    cause: StartupCause::Cancelled,
                    ..
                } => (&mut skipped, "cancelled — reconnect in /mcp"),
                McpStatus::Skipped {
                    cause: StartupCause::Namespace,
                    ..
                } => (&mut skipped, "name conflict — rename a registration"),
                _ if entry.is_some_and(|e| newt_core::mcp::admit(e).is_err()) => (
                    &mut skipped,
                    "unapproved — review the import instructions in /mcp",
                ),
                McpStatus::Rejected { .. }
                    if entry.is_some_and(|e| {
                        has_configured_authorization_header(e) || has_credential_reference_header(e)
                    }) =>
                {
                    (
                        &mut failed,
                        "credentials rejected — check the configured header",
                    )
                }
                McpStatus::Rejected { .. } => {
                    (&mut failed, "sign-in required — run /mcp login-all")
                }
                McpStatus::Skipped {
                    cause: StartupCause::Timeout,
                    ..
                } => (
                    &mut failed,
                    "timed out — check the server and reconnect in /mcp",
                ),
                McpStatus::Skipped {
                    cause: StartupCause::HostGrant,
                    ..
                } => (
                    &mut skipped,
                    "missing network grant — review the host in /mcp",
                ),
                _ if entry.is_some_and(|e| e.transport == TransportKind::Stdio) => {
                    (&mut failed, "stdio — check the command and runtime in /mcp")
                }
                _ if entry.is_some_and(|e| e.transport == TransportKind::Sse) => {
                    (&mut skipped, "legacy SSE — configure an HTTP transport")
                }
                _ => (&mut failed, "connection error — check the endpoint in /mcp"),
            };
            *count += 1;
            *reasons.entry(action).or_insert(0) += 1;
        }
        let mut line = format!("{connected} connected, {skipped} skipped, {failed} failed");
        if let (1, Some((name, tools))) = (connected, ready) {
            let access = if muted == 1 { ", model access off" } else { "" };
            let name = name.escape_debug();
            line.push_str(&format!(": {name} ({tools}{access})"));
        } else if muted > 0 {
            line.push_str(&format!(" ({muted} with model access off)"));
        }
        for (action, n) in reasons {
            line.push_str(&format!("\n  {n} {action}"));
        }
        Some(line)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth_command::test_http_entry;
    use std::cell::{Cell, RefCell};
    use std::time::Duration;

    #[tokio::test]
    async fn startup_cancel_accounts_for_queued_and_disabled_servers() {
        let mut disabled = test_http_entry("off");
        disabled.enabled = false;
        let mcp = Mcp::connect(
            vec![test_http_entry("queued"), disabled],
            true,
            &[],
            McpLaunchAuthority {
                fs_bindings: &Default::default(),
                caveats: &newt_core::Caveats::top(),
                protection: None,
                session: None,
                grant_required: false,
            },
            &[],
            (None, &AtomicBool::new(true)),
            |_, _| panic!("no connector should start"),
        )
        .await;
        let summary = mcp.summary().unwrap();
        for expected in [
            "0 connected, 2 skipped, 0 failed",
            "1 cancelled",
            "1 disabled",
        ] {
            assert!(summary.contains(expected), "{summary}");
        }
    }

    #[test]
    fn startup_groups_drain_before_each_possible_prompt() {
        let mut stdio = test_http_entry("stdio");
        stdio.transport = TransportKind::Stdio;
        let http = test_http_entry("prompt");
        let entries = [stdio.clone(), stdio.clone(), http.clone(), http, stdio];
        let sizes = |gate| {
            startup_groups(&entries, gate)
                .map(<[_]>::len)
                .collect::<Vec<_>>()
        };
        assert_eq!(sizes(true), [2, 1, 1, 1]);
        assert_eq!(sizes(false), [5]);
    }

    #[tokio::test(start_paused = true)]
    async fn startup_io_uses_one_configured_deadline_for_the_whole_handshake() {
        let mut entry = test_http_entry("slow");
        entry.request_timeout_secs = Some(2);
        let start = tokio::time::Instant::now();
        let result = startup_io(&entry, &AtomicBool::new(false), async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            std::future::pending::<anyhow::Result<()>>().await
        })
        .await;
        assert!(result.unwrap_err().is::<tokio::time::error::Elapsed>());
        assert_eq!(start.elapsed(), newt_mcp_client::resolve_timeout(&entry));
    }

    #[test]
    fn startup_summary_accounts_for_the_mixed_22_registrations() {
        let mut mcp = Mcp::empty();
        for i in 0..22 {
            let mut entry = test_http_entry(&format!("entry-{i}"));
            let status = match i {
                0 => McpStatus::Connected {
                    tools: 24,
                    confinement: Confinement::Remote,
                    net: NetGate::Advisory,
                },
                1 => {
                    entry.trust = newt_core::mcp::McpTrust::Untrusted;
                    McpStatus::skipped("not approved".into())
                }
                2 | 3 => {
                    entry.transport = TransportKind::Stdio;
                    McpStatus::skipped("initialize EOF".into())
                }
                4 => {
                    McpStatus::from_error(&anyhow::Error::new(crate::mcp_token::OAuthGrantRejected))
                }
                _ => McpStatus::from_error(&anyhow::Error::new(
                    newt_mcp_client::HttpStatusError::new(401, "", ""),
                )),
            };
            mcp.statuses.push((entry.name.clone(), status));
            mcp.track_entry(entry);
        }
        let summary = mcp.summary().unwrap();
        for expected in [
            "1 connected, 1 skipped, 20 failed",
            "18 sign-in required — run /mcp login-all",
            "1 unapproved",
            "2 stdio",
        ] {
            assert!(summary.contains(expected), "{summary}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn startup_independent_connector_finishes_while_first_is_slow() {
        let mut entries = (0..MAX_STARTUP_CONNECTS + 2)
            .map(|i| test_http_entry(&format!("server-{i}")))
            .collect::<Vec<_>>();
        entries[0].name = "slow".into();
        let finished = RefCell::new(Vec::new());
        let active = Cell::new(0);
        let peak = Cell::new(0);
        let ordered = independent(&entries, &AtomicBool::new(false), async |entry| {
            active.set(active.get() + 1);
            peak.set(peak.get().max(active.get()));
            tokio::time::sleep(Duration::from_secs(if entry.name == "slow" {
                5
            } else {
                1
            }))
            .await;
            finished.borrow_mut().push(entry.name.clone());
            active.set(active.get() - 1);
            entry.name.clone()
        })
        .await;
        assert_eq!(peak.get(), MAX_STARTUP_CONNECTS);
        assert_eq!(finished.borrow().last().map(String::as_str), Some("slow"));
        assert!(ordered.iter().eq(entries.iter().map(|e| &e.name)));
    }
}
