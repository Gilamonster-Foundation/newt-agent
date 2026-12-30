use super::*;
use futures_util::{stream, StreamExt};
use std::sync::atomic::{AtomicBool, Ordering};

/// Limit simultaneous handshakes so startup cannot launch a process per registration at once.
const MAX_STARTUP_CONNECTS: usize = 4;

#[derive(Clone, Copy, Debug)]
pub(crate) enum StartupCause {
    Connection,
    Cancelled { attempted: bool },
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
        && newt_mcp_config::mcp::admit(entry).is_ok()
        && !has_plaintext_authorization_header(entry)
}

fn startup_groups(
    entries: &[McpServerEntry],
    has_gate: bool,
) -> impl Iterator<Item = &[McpServerEntry]> {
    entries.chunk_by(move |a, b| !may_prompt(a, has_gate) && !may_prompt(b, has_gate))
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

type GrantPolicy = (newt_core::Caveats, Vec<String>);

struct Startup<'a, C> {
    connect: C,
    cancel: &'a AtomicBool,
    progress: &'a dyn Fn(&str, bool),
    record: &'a dyn Fn(&str, newt_core::flight_recorder::McpConnectRecord),
}

impl<T, C> Startup<'_, C>
where
    C: AsyncFn(
        &McpServerEntry,
        &mut GrantPolicy,
        &mut Option<&mut McpNetGrantPrompt<'_>>,
    ) -> anyhow::Result<T>,
{
    async fn attempt(
        &self,
        entry: &McpServerEntry,
        policy: &mut GrantPolicy,
        gate: &mut Option<&mut McpNetGrantPrompt<'_>>,
    ) -> Option<Result<T, McpStatus>> {
        if !entry.enabled || self.cancel.load(Ordering::Relaxed) {
            return None;
        }
        (self.progress)(&entry.name, true);
        let connect = (self.connect)(entry, policy, gate);
        let operation = crate::mcp_manager::until_cancelled(self.cancel, connect);
        let result = management::record_connect(entry, operation, self.record).await;
        (self.progress)(&entry.name, false);
        Some(result.map_err(|error| {
            tracing::warn!("MCP server `{}` skipped: {error:#}", entry.name);
            if self.cancel.load(Ordering::Relaxed) {
                StartupCause::Cancelled { attempted: true }.skipped("startup cancelled".into())
            } else {
                McpStatus::from_error(&error)
            }
        }))
    }

    async fn run(
        &self,
        entries: &[McpServerEntry],
        policy: &mut GrantPolicy,
        mut gate: Option<&mut McpNetGrantPrompt<'_>>,
        mut install: impl FnMut(T) -> McpStatus,
    ) -> Vec<(String, McpStatus)> {
        let mut statuses = Vec::with_capacity(entries.len());
        let has_gate = gate.is_some();
        // Even an in-scope HTTP URL can require a host grant after DNS. Drain
        // earlier work before such an entry and finish its decision before starting later work.
        for group in startup_groups(entries, has_gate) {
            let results = if may_prompt(&group[0], has_gate) {
                vec![self.attempt(&group[0], policy, &mut gate).await]
            } else {
                independent(group, self.cancel, async |entry| {
                    self.attempt(entry, &mut policy.clone(), &mut None).await
                })
                .await
            };
            let mut results = results.into_iter();
            for entry in group {
                let status = match results.next().flatten() {
                    None if !entry.enabled => McpStatus::Disabled,
                    None => StartupCause::Cancelled { attempted: false }
                        .skipped("startup cancelled".into()),
                    Some(Err(status)) => status,
                    Some(Ok(connected)) => install(connected),
                };
                statuses.push((entry.name.clone(), status));
            }
        }
        statuses
    }
}

impl Mcp {
    pub(crate) fn discover(
        workspace: &str,
        cfg_servers: &[McpServerEntry],
        sanitize: bool,
    ) -> Vec<McpServerEntry> {
        let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
        let mcp_toml = newt_core::Config::user_config_dir().map(|d| d.join("mcp.toml"));
        let entries = newt_mcp_config::mcp::discover_with_namespace_mode(
            cfg_servers,
            mcp_toml.as_deref(),
            home.as_deref(),
            std::path::Path::new(workspace),
            sanitize,
        );
        for warning in newt_mcp_config::mcp::missing_auth_warnings(&entries, &saved_oauth_usable) {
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
        (grant_net, cancel): (Option<&mut McpNetGrantPrompt<'_>>, &AtomicBool),
        progress: impl Fn(&str, bool),
    ) -> Self {
        let mut servers = Vec::new();
        let mut prefixes = std::collections::BTreeSet::new();
        let mut policy = (authority.caveats.clone(), explicit_net_hosts.to_vec());
        let startup = Startup {
            cancel,
            progress: &progress,
            record: &|name, record| {
                newt_core::flight_recorder::log_mcp_connect(name, record, authority.session);
            },
            connect: async |entry: &McpServerEntry,
                            policy: &mut GrantPolicy,
                            gate: &mut Option<&mut McpNetGrantPrompt<'_>>| {
                authority
                    .fs_bindings
                    .scope(connect_entry(
                        entry,
                        authority.caveats,
                        policy,
                        allow_insecure_hosts,
                        gate,
                        authority.protection.as_deref(),
                    ))
                    .await
            },
        };
        let statuses = startup
            .run(&entries, &mut policy, grant_net, |connected| {
                let prefix = server_prefix(&connected.live.name, sanitize);
                if !prefixes.insert(prefix.clone()) {
                    let reason = format!("emitted namespace `{prefix}` is already connected");
                    tracing::warn!("MCP server `{}` skipped: {reason}", connected.live.name);
                    return StartupCause::Namespace.skipped(reason);
                }
                let status = McpStatus::Connected {
                    tools: connected.live.tools.len(),
                    confinement: Confinement::from_sandbox(connected.live.sandbox_kind),
                    net: NetGate::from_posture(connected.live.net_posture),
                };
                servers.push(connected);
                status
            })
            .await;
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
        if self.statuses.iter().all(|(_, status)| {
            matches!(
                status,
                McpStatus::Disabled
                    | McpStatus::Skipped {
                        cause: StartupCause::Cancelled { attempted: false },
                        ..
                    }
            )
        }) {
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
                    cause: StartupCause::Cancelled { .. },
                    ..
                } => (&mut skipped, "cancelled — reconnect in /mcp"),
                McpStatus::Skipped {
                    cause: StartupCause::Namespace,
                    ..
                } => (&mut skipped, "name conflict — rename a registration"),
                _ if entry.is_some_and(|e| newt_mcp_config::mcp::admit(e).is_err()) => (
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

    async fn mock_startup(
        entries: Vec<McpServerEntry>,
        cancel: &AtomicBool,
        gate: Option<&mut McpNetGrantPrompt<'_>>,
        connect: impl AsyncFn(
            &McpServerEntry,
            &mut GrantPolicy,
            &mut Option<&mut McpNetGrantPrompt<'_>>,
        ) -> anyhow::Result<()>,
    ) -> Mcp {
        let mut policy = (
            newt_core::Caveats {
                net: newt_core::Scope::none(),
                ..newt_core::Caveats::top()
            },
            Vec::new(),
        );
        let statuses = Startup {
            connect,
            cancel,
            progress: &|_, _| {},
            record: &|_, _| {},
        }
        .run(&entries, &mut policy, gate, |()| McpStatus::Connected {
            tools: 0,
            confinement: Confinement::Remote,
            net: NetGate::Advisory,
        })
        .await;
        Mcp::from_launch(statuses, Vec::new(), None, true, false, entries)
    }

    // Exercise the production permission retry with a typed refusal and a fake handshake.
    async fn needs_grant(
        entry: &McpServerEntry,
        policy: &mut GrantPolicy,
        gate: &mut Option<&mut McpNetGrantPrompt<'_>>,
    ) -> anyhow::Result<()> {
        let (_, host) = parse_scheme_host(entry.url.as_deref());
        let denial = newt_mcp_client::HttpNetGrantRequired {
            host,
            private: true,
        };
        retry_http_net_grant_once(
            Err(denial.into()),
            &entry.name,
            policy,
            gate,
            |_, _| async {
                tokio::time::sleep(Duration::from_millis(1)).await;
                Ok(ReconnectableServer {
                    live: (),
                    http: None,
                })
            },
        )
        .await
        .map(|server| server.live)
    }

    fn stdio(name: &str) -> McpServerEntry {
        let mut entry = test_http_entry(name);
        entry.transport = TransportKind::Stdio;
        entry
    }

    #[tokio::test(start_paused = true)]
    async fn startup_allow_after_a_long_prompt_still_connects() {
        let mut entry = test_http_entry("prompt");
        entry.request_timeout_secs = Some(2);
        let runtime = tokio::runtime::Handle::current();
        let answered = Cell::new(false);
        let mut allow = |request: &newt_policy::PermissionRequest| {
            // The real gate blocks its caller. Drive the paused clock while that
            // caller is still inside the gate, before the retry gets a poll.
            std::thread::scope(|s| {
                s.spawn(|| runtime.block_on(tokio::time::advance(Duration::from_secs(60))));
            });
            answered.set(true);
            Some((
                newt_core::Caveats::top(),
                vec![request.target.clone()],
                false,
            ))
        };
        let mcp = mock_startup(
            vec![entry],
            &AtomicBool::new(false),
            Some(&mut allow),
            needs_grant,
        )
        .await;
        assert!(answered.get());
        assert!(
            matches!(mcp.statuses.as_slice(), [(_, McpStatus::Connected { .. })]),
            "Allow must leave time for the handshake: {:?}",
            mcp.statuses
        );
    }

    #[tokio::test(start_paused = true)]
    async fn startup_exit_at_a_prompt_stops_later_connectors() {
        let cancel = AtomicBool::new(false);
        let mut exit = |_: &newt_policy::PermissionRequest| {
            cancel.store(true, Ordering::Relaxed);
            None
        };
        let called = RefCell::new(Vec::new());
        let mcp = mock_startup(
            vec![
                stdio("first"),
                test_http_entry("prompt"),
                stdio("later"),
                test_http_entry("last"),
            ],
            &cancel,
            Some(&mut exit),
            async |entry, policy, gate| {
                called.borrow_mut().push(entry.name.clone());
                if entry.transport == TransportKind::Http {
                    needs_grant(entry, policy, gate).await?;
                }
                Ok(())
            },
        )
        .await;
        assert!(cancel.load(Ordering::Relaxed));
        assert_eq!(*called.borrow(), ["first", "prompt"]);
        assert!(mcp
            .summary()
            .unwrap()
            .contains("1 connected, 3 skipped, 0 failed"));
    }

    #[tokio::test(start_paused = true)]
    async fn startup_independent_entry_gets_only_a_remembered_prompt_grant() {
        for remembered in [true, false] {
            let http = test_http_entry("prompt");
            let (_, host) = parse_scheme_host(http.url.as_deref());
            let mut allow = |request: &newt_policy::PermissionRequest| {
                let caveats = newt_core::Caveats {
                    net: newt_core::Scope::only([request.target.clone()]),
                    ..newt_core::Caveats::top()
                };
                Some((caveats, vec![request.target.clone()], remembered))
            };
            let mcp = mock_startup(
                vec![http, stdio("next")],
                &AtomicBool::new(false),
                Some(&mut allow),
                async |entry, policy, gate| {
                    if entry.transport == TransportKind::Http {
                        return needs_grant(entry, policy, gate).await;
                    }
                    assert!(gate.is_none());
                    assert_eq!(
                        newt_mcp_client::net_scope_permits_http_host(&policy.0.net, &host),
                        remembered
                    );
                    assert_eq!(policy.1.contains(&host), remembered);
                    Ok(())
                },
            )
            .await;
            assert_eq!(
                mcp.summary().as_deref(),
                Some("2 connected, 0 skipped, 0 failed")
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn startup_midflight_cancel_drops_connectors_and_counts_the_queue() {
        let cancel = AtomicBool::new(false);
        let senders = RefCell::new(Vec::new());
        let count = MAX_STARTUP_CONNECTS + 1;
        let mut run = std::pin::pin!(mock_startup(
            (0..count).map(|i| stdio(&format!("server-{i}"))).collect(),
            &cancel,
            None,
            async |_, _, _| {
                let (tx, rx) = tokio::sync::oneshot::channel::<()>();
                senders.borrow_mut().push(tx);
                rx.await
                    .expect("mock connector should be dropped while waiting");
                Ok(())
            },
        ));
        assert!(futures_util::poll!(run.as_mut()).is_pending());
        assert_eq!(senders.borrow().len(), MAX_STARTUP_CONNECTS);
        cancel.store(true, Ordering::Relaxed);
        let mcp = tokio::time::timeout(newt_core::test_guard::HANG_GUARD, run)
            .await
            .expect("cancel must release the pending handshakes");
        let senders = senders.borrow();
        assert_eq!(senders.len(), MAX_STARTUP_CONNECTS);
        assert!(senders.iter().all(|tx| tx.is_closed()));
        let summary = mcp.summary().unwrap();
        assert!(
            summary.contains(&format!("0 connected, {count} skipped, 0 failed")),
            "{summary}"
        );
        assert!(summary.contains(&format!("{count} cancelled")), "{summary}");
    }

    #[test]
    fn startup_without_enabled_servers_is_quiet() {
        let mut mcp = Mcp::empty();
        assert!(mcp.summary().is_none());
        mcp.statuses.push(("off".into(), McpStatus::Disabled));
        assert!(mcp.summary().is_none());
        mcp.statuses.push((
            "failed".into(),
            McpStatus::skipped("connection failed".into()),
        ));
        assert!(mcp
            .summary()
            .unwrap()
            .contains("0 connected, 1 skipped, 1 failed"));
    }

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
        assert!(matches!(
            mcp.statuses.as_slice(),
            [
                (
                    _,
                    McpStatus::Skipped {
                        cause: StartupCause::Cancelled { attempted: false },
                        ..
                    }
                ),
                (_, McpStatus::Disabled)
            ]
        ));
        assert!(mcp.summary().is_none());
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
                    entry.trust = newt_mcp_config::mcp::McpTrust::Untrusted;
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
