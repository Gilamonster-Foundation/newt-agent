//! In-session browser login uses the live MCP manager and the operator's existing grants.

use crate::auth_command::{login_batch, BatchOutcome};
use crate::chat::InputSurface;
use crate::mcp::Mcp;
use crate::mcp_auth_panel::{batch_answer, pick, resource_approval, BatchAnswer, Pick};
use crate::mcp_auth_state::{classify, RowState};
use crate::mcp_manager::{discovery, failure_message, perform, ActionKind, Context};
use crate::mcp_token::ResourceMismatch;
use crate::permissions::{PromptChoice, PromptPermissionGate};
use newt_core::interaction_surface::SurfaceInteraction;
use newt_core::mcp::{
    DiscoveredMcpServer, McpDiscoveryReport, McpServerEntry, McpTrust, TransportKind,
};
use newt_core::tty::PromptWindow;
use newt_core::Config;
use std::collections::BTreeMap;
use std::sync::atomic::Ordering;

#[derive(Debug)]
pub(crate) struct ConfigFailure(&'static str);

impl std::fmt::Display for ConfigFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for ConfigFailure {}

pub(crate) fn current_report(workspace: &str) -> anyhow::Result<McpDiscoveryReport> {
    let cfg = crate::migration_notices::read(Config::resolve_runtime_unpublished)
        .map_err(|_| ConfigFailure("Could not read the effective MCP configuration."))?;
    Ok(discovery(&cfg, workspace))
}

fn still_selected(
    report: &McpDiscoveryReport,
    selected: &DiscoveredMcpServer,
) -> anyhow::Result<()> {
    if report
        .servers
        .iter()
        .any(|current| current.source == selected.source && current.entry == selected.entry)
    {
        Ok(())
    } else {
        Err(ConfigFailure("MCP configuration changed. Select the server again.").into())
    }
}

fn row_state(mcp: &Mcp, entry: &McpServerEntry) -> RowState {
    let saved = entry
        .url
        .as_ref()
        .filter(|_| {
            entry.trust == McpTrust::Trusted
                && entry.transport == TransportKind::Http
                && !crate::mcp::has_configured_authorization_header(entry)
                && !crate::mcp::has_credential_reference_header(entry)
        })
        .and_then(|url| crate::mcp_token::auth_status(&[(entry.name.clone(), url.clone())]).pop());
    classify(
        entry,
        saved.as_ref().map(|s| &s.state),
        mcp.status_for_entry(entry),
    )
}

pub(crate) fn login_failure(entry: &McpServerEntry, error: &anyhow::Error) -> String {
    if let Some(mismatch) = error.downcast_ref::<ResourceMismatch>() {
        let host = entry
            .url
            .as_deref()
            .and_then(|url| reqwest::Url::parse(url).ok())
            .and_then(|url| url.host_str().map(str::to_owned))
            .unwrap_or_else(|| "unknown host".into());
        let reason = if mismatch.approvable_resource().is_none() {
            "the advertised identifier cannot be approved"
        } else if mismatch.encoded_slash {
            "an encoded slash (%2F) and a path separator (/) are distinct"
        } else {
            "the advertised identifier differs from the expected resource"
        };
        format!(
            "{host} · advertised resource {} · refused because {reason}",
            mismatch.advertised
        )
    } else {
        failure_message(error)
    }
}

pub(crate) fn login<F>(
    selected: &mut DiscoveredMcpServer,
    mcp: &mut Mcp,
    surface: &mut dyn InputSurface,
    gate: &mut PromptPermissionGate<'_, F>,
    context: &Context<'_>,
) -> anyhow::Result<usize>
where
    F: FnMut(&PromptWindow, &SurfaceInteraction) -> PromptChoice,
{
    let error = match login_once(selected, mcp, surface, gate, context) {
        Ok(count) => return Ok(count),
        Err(error) => error,
    };
    let Some(resource) = error
        .downcast_ref::<ResourceMismatch>()
        .and_then(ResourceMismatch::approvable_resource)
    else {
        return Err(error);
    };
    if context.cancel.load(Ordering::Relaxed) {
        return Err(error);
    }
    still_selected(&current_report(context.workspace)?, selected)?;
    let Ok(owner) = Config::mcp_server_edit_path(&selected.entry.name, false, |_| {
        "approve this resource in its owning file".into()
    }) else {
        return Err(error);
    };
    let title = format!(
        "{} · {}\nConfirm the server-supplied identifier with the gateway owner. \
         Approval saves it on this entry and retries. The token goes only to the configured endpoint.",
        selected.entry.name.escape_debug(),
        login_failure(&selected.entry, &error)
    );
    match resource_approval(&title, |menu| surface.present_interaction(menu)) {
        Some(true) if !context.cancel.load(Ordering::Relaxed) => {}
        None => {
            context.cancel.store(true, Ordering::Relaxed);
            if let Some(exit) = gate.exit {
                exit.store(true, Ordering::Relaxed);
            }
            return Err(error);
        }
        _ => return Err(error),
    }
    still_selected(&current_report(context.workspace)?, selected)?;
    Config::approve_mcp_oauth_resource(&owner, &selected.entry, resource).map_err(|_| {
        ConfigFailure("Could not save approval for the selected entry. Reopen authentication.")
    })?;
    selected.entry.oauth_resource = Some(resource.to_owned());
    login_once(selected, mcp, surface, gate, context)
}

fn login_once<F>(
    selected: &DiscoveredMcpServer,
    mcp: &mut Mcp,
    surface: &mut dyn InputSurface,
    gate: &mut PromptPermissionGate<'_, F>,
    context: &Context<'_>,
) -> anyhow::Result<usize>
where
    F: FnMut(&PromptWindow, &SurfaceInteraction) -> PromptChoice,
{
    still_selected(&current_report(context.workspace)?, selected)?;
    let mut entry = selected.entry.clone();
    let owner = if entry.enabled {
        None
    } else {
        // The operator selected sign-in and enable. Remember the
        // editable owner now and defer its atomic change until OAuth has succeeded.
        let path = Config::mcp_server_edit_path(&entry.name, false, |_| {
            "enable this entry in its owning file".into()
        })
        .map_err(|_| ConfigFailure("Cannot enable this server in its owning configuration."))?;
        entry.enabled = true;
        Some(path)
    };
    perform(
        mcp,
        surface,
        gate,
        context,
        &entry,
        ActionKind::Login,
        || {
            still_selected(&current_report(context.workspace)?, selected)?;
            if let Some(path) = owner {
                Config::enable_mcp_server_after_login(&path, &selected.entry)
                .map_err(|_| ConfigFailure("Login saved. Could not enable the selected entry in its owning configuration."))?;
            }
            Ok(())
        },
    )?
}

pub(crate) fn run<F>(
    mcp: &mut Mcp,
    surface: &mut dyn InputSurface,
    gate: &mut PromptPermissionGate<'_, F>,
    context: Context<'_>,
) -> anyhow::Result<()>
where
    F: FnMut(&PromptWindow, &SurfaceInteraction) -> PromptChoice,
{
    let (color, verbose, exit) = (gate.color, gate.verbose, gate.exit);
    let mut print = |line: &str| crate::print_newt(line, color, verbose);
    let mut outcomes = BTreeMap::<String, (DiscoveredMcpServer, String)>::new();
    loop {
        let report = current_report(context.workspace)?;
        if !report.diagnostics.is_empty() {
            print("An MCP configuration file could not be loaded. Its servers are missing from this list.");
        }
        let mut rows: Vec<_> = report
            .servers
            .iter()
            .map(|server| {
                let entry = &server.entry;
                let last = outcomes.get(&entry.name).and_then(|(previous, message)| {
                    let mut previous_entry = previous.entry.clone();
                    previous_entry.enabled = entry.enabled;
                    (previous.source == server.source && previous_entry == *entry)
                        .then(|| message.clone())
                });
                (entry.name.clone(), row_state(mcp, entry), last)
            })
            .collect();
        rows.extend(
            report
                .conflicts
                .iter()
                .map(|conflict| (conflict.name.clone(), RowState::shadowed(), None)),
        );
        let pick = pick(&rows, |menu| surface.present_interaction(menu));
        context.cancel.store(false, Ordering::Relaxed);
        let mut attempt = |server: &DiscoveredMcpServer, surface: &mut dyn InputSurface| {
            let mut selected = server.clone();
            let result = login(&mut selected, mcp, surface, gate, &context)
                .map_err(|error| login_failure(&selected.entry, &error));
            let message = match &result {
                Ok(count) if mcp.is_muted(&server.entry.name) => {
                    format!("Signed in · {count} tools connected · muted this session")
                }
                Ok(count) => format!("Signed in · {count} tools connected"),
                Err(reason) => reason.clone(),
            };
            outcomes.insert(selected.entry.name.clone(), (selected, message.clone()));
            result.map(|_| message)
        };
        match pick {
            Pick::Server(i) => {
                let message = attempt(&report.servers[i], surface).unwrap_or_else(|reason| reason);
                print(&message);
            }
            Pick::All => {
                let targets: Vec<_> = report
                    .servers
                    .iter()
                    .zip(&rows)
                    .filter(|(_, (_, state, _))| state.needs_login())
                    .map(|(server, _)| server)
                    .collect();
                let _ = login_batch(
                    &targets,
                    |server| &server.entry.name,
                    |server| match batch_answer(&server.entry.name, server.entry.enabled, |menu| {
                        surface.present_interaction(menu)
                    }) {
                        BatchAnswer::Login => {
                            BatchOutcome::Attempted(attempt(server, surface).map(|_| ()))
                        }
                        BatchAnswer::Skip => BatchOutcome::Skipped,
                        BatchAnswer::Stop => BatchOutcome::Stopped,
                        BatchAnswer::Exit => {
                            if let Some(exit) = exit {
                                exit.store(true, Ordering::Relaxed);
                            }
                            BatchOutcome::Stopped
                        }
                    },
                    &|| {
                        context.cancel.load(Ordering::Relaxed)
                            || exit.is_some_and(|exit| exit.load(Ordering::Relaxed))
                    },
                    &mut print,
                );
            }
            Pick::Close => return Ok(()),
            Pick::Exit => {
                if let Some(exit) = exit {
                    exit.store(true, Ordering::Relaxed);
                }
                return Ok(());
            }
        }
        if exit.is_some_and(|exit| exit.load(Ordering::Relaxed)) {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use newt_core::mcp::McpSource;

    #[test]
    fn changed_endpoint_or_owner_invalidates_the_selection() {
        let selected = DiscoveredMcpServer {
            entry: crate::auth_command::test_http_entry("docs"),
            source: McpSource::Configuration,
        };
        let mut report = McpDiscoveryReport::default();
        assert!(still_selected(&report, &selected).is_err());
        report.servers.push(selected.clone());
        assert!(still_selected(&report, &selected).is_ok());
        report.servers[0].source = McpSource::UserMcpFile;
        assert!(still_selected(&report, &selected).is_err());
        report.servers[0].source = selected.source;
        report.servers[0].entry.url = None;
        assert!(still_selected(&report, &selected).is_err());
    }
}

// Model: GPT-6 | Harness: Codex | Operator: S Hartsock | Time: 18:28 EST | Date: 2026-12-08
