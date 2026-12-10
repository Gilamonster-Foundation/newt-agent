//! In-session browser login uses the live MCP manager and the operator's existing grants.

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

pub(crate) fn still_selected(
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
    if let Some(label) = mcp.pending_login_label(&entry.name) {
        return RowState::pending(label);
    }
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

fn login<F>(
    selected: &mut DiscoveredMcpServer,
    mcp: &mut Mcp,
    surface: &mut dyn InputSurface,
    gate: &mut PromptPermissionGate<'_, F>,
    context: &Context<'_>,
) -> anyhow::Result<Option<usize>>
where
    F: FnMut(&PromptWindow, &SurfaceInteraction) -> PromptChoice,
{
    let error = match login_once(selected, mcp, surface, gate, context) {
        Ok(outcome) => return Ok(outcome),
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
) -> anyhow::Result<Option<usize>>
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
    let selected = selected.clone();
    let workspace = context.workspace.to_owned();
    perform(
        mcp,
        surface,
        gate,
        context,
        &entry,
        ActionKind::Login,
        move || {
            still_selected(&current_report(&workspace)?, &selected)?;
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
    let print = |line: &str| crate::print_newt(line, color, verbose);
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
                (
                    entry.name.clone(),
                    row_state(mcp, entry),
                    last.or_else(|| mcp.picker_outcome(server)),
                )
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
        match pick {
            Pick::Server(i) => {
                let mut server = report.servers[i].clone();
                let message = match login(&mut server, mcp, surface, gate, &context) {
                    Ok(None) => {
                        print(&crate::mcp_manager::pending_message(&server.entry.name));
                        return Ok(());
                    }
                    Ok(Some(count)) if mcp.is_muted(&server.entry.name) => {
                        format!("Signed in · {count} tools connected · muted this session")
                    }
                    Ok(Some(count)) => format!("Signed in · {count} tools connected"),
                    Err(error) => login_failure(&server.entry, &error),
                };
                print(&message);
                outcomes.insert(server.entry.name.clone(), (server, message));
            }
            Pick::All => {
                let targets = report
                    .servers
                    .into_iter()
                    .zip(&rows)
                    .filter(|(_, (_, state, _))| state.needs_login())
                    .map(|(server, _)| server)
                    .collect();
                if !mcp.queue_auth_batch(targets, true) {
                    print("An MCP sign-in batch is already running.");
                }
                return Ok(());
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

pub(crate) fn advance_auth_batch<F>(
    mcp: &mut Mcp,
    surface: &mut dyn InputSurface,
    gate: &mut PromptPermissionGate<'_, F>,
    context: &Context<'_>,
) -> anyhow::Result<()>
where
    F: FnMut(&PromptWindow, &SurfaceInteraction) -> PromptChoice,
{
    while let Some((mut server, ask_each)) = mcp.next_auth_target() {
        let name = &server.entry.name;
        if ask_each {
            match batch_answer(name, server.entry.enabled, |menu| {
                surface.present_interaction(menu)
            }) {
                BatchAnswer::Skip => {
                    mcp.record_batch_step(&crate::auth_command::BatchOutcome::Skipped);
                    crate::print_newt(
                        &format!("{} · skipped", name.escape_debug()),
                        gate.color,
                        gate.verbose,
                    );
                    continue;
                }
                BatchAnswer::Stop => {
                    mcp.record_batch_step(&crate::auth_command::BatchOutcome::Stopped);
                    if let Some(summary) = mcp.stop_auth_batch() {
                        crate::print_newt(&summary, gate.color, gate.verbose);
                    }
                    break;
                }
                BatchAnswer::Exit => {
                    mcp.record_batch_step(&crate::auth_command::BatchOutcome::Stopped);
                    if let Some(summary) = mcp.stop_auth_batch() {
                        crate::print_newt(&summary, gate.color, gate.verbose);
                    }
                    if let Some(exit) = gate.exit {
                        exit.store(true, Ordering::Relaxed);
                    }
                    break;
                }
                BatchAnswer::Login => {}
            }
        }
        context.cancel.store(false, Ordering::Relaxed);
        let result = login(&mut server, mcp, surface, gate, context);
        let name = &server.entry.name;
        match result {
            Ok(None) => {
                mcp.wait_for_batch_login(name);
                crate::print_newt(
                    &crate::mcp_manager::pending_message(name),
                    gate.color,
                    gate.verbose,
                );
                break;
            }
            Ok(Some(count)) => {
                mcp.record_batch_step(&crate::auth_command::BatchOutcome::Attempted(Ok(())));
                crate::print_newt(
                    &format!("{} · {count} tools connected", name.escape_debug()),
                    gate.color,
                    gate.verbose,
                );
            }
            Err(error) => {
                let reason = login_failure(&server.entry, &error);
                mcp.record_batch_step(&crate::auth_command::BatchOutcome::Attempted(Err(
                    reason.clone()
                )));
                crate::print_newt(
                    &format!("{} · {reason}", name.escape_debug()),
                    gate.color,
                    gate.verbose,
                );
                if context.cancel.load(Ordering::Relaxed)
                    || gate.exit.is_some_and(|exit| exit.load(Ordering::Relaxed))
                {
                    mcp.record_batch_step(&crate::auth_command::BatchOutcome::Stopped);
                    if let Some(summary) = mcp.stop_auth_batch() {
                        crate::print_newt(&summary, gate.color, gate.verbose);
                    }
                    break;
                }
            }
        }
    }
    if let Some(summary) = mcp.completed_batch_summary() {
        crate::print_newt(&summary, gate.color, gate.verbose);
    }
    Ok(())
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

// Model: gpt-6.2-astra | Harness: Codex | Operator: S Hartsock | Time: 20:10 EST | Date: 2026-12-09
