//! In-session browser login uses the live MCP manager and the operator's existing grants.

use crate::auth_command::{login_batch, BatchOutcome};
use crate::chat::InputSurface;
use crate::mcp::Mcp;
use crate::mcp_auth_panel::{batch_answer, pick, resource_approval, BatchAnswer, Pick};
#[cfg(feature = "rich-tui")]
use crate::mcp_auth_panel::{confirm_removal, server_action, ModelAccess, ServerAction};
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
#[cfg(feature = "rich-tui")]
use std::path::PathBuf;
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
    kind: ActionKind,
) -> anyhow::Result<usize>
where
    F: FnMut(&PromptWindow, &SurfaceInteraction) -> PromptChoice,
{
    let error = match login_once(selected, mcp, surface, gate, context, kind) {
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
    login_once(selected, mcp, surface, gate, context, kind)
}

fn login_once<F>(
    selected: &DiscoveredMcpServer,
    mcp: &mut Mcp,
    surface: &mut dyn InputSurface,
    gate: &mut PromptPermissionGate<'_, F>,
    context: &Context<'_>,
    kind: ActionKind,
) -> anyhow::Result<usize>
where
    F: FnMut(&PromptWindow, &SurfaceInteraction) -> PromptChoice,
{
    still_selected(&current_report(context.workspace)?, selected)?;
    let mut entry = selected.entry.clone();
    entry.enabled = true;
    perform(mcp, surface, gate, context, &entry, kind, || {
        still_selected(&current_report(context.workspace)?, selected)
    })?
}

#[cfg(feature = "rich-tui")]
fn model_access(mcp: &Mcp, entry: &McpServerEntry) -> Option<ModelAccess> {
    (entry.trust == McpTrust::Trusted && entry.transport != TransportKind::Sse).then(|| {
        if !mcp.model_access_on(entry) {
            ModelAccess::Off
        } else if entry.model_access {
            ModelAccess::Always
        } else {
            ModelAccess::Session
        }
    })
}

#[cfg(feature = "rich-tui")]
fn set_model_access(
    selected: &DiscoveredMcpServer,
    workspace: &str,
    mcp: &mut Mcp,
    access: ModelAccess,
) -> anyhow::Result<()> {
    still_selected(&current_report(workspace)?, selected)?;
    anyhow::ensure!(
        model_access(mcp, &selected.entry).is_some(),
        "Model access requires a trusted registration."
    );
    let mut entry = selected.entry.clone();
    let always = access == ModelAccess::Always;
    if entry.model_access != always || (always && !entry.enabled) {
        let owner = Config::mcp_server_edit_path(&entry.name, false, |_| {
            "set model access in the registration's owning file".into()
        })?;
        Config::set_mcp_model_access(&owner, &entry, always)
            .map_err(|_| ConfigFailure("Could not save model access in the owning file."))?;
        entry.model_access = always;
        entry.enabled |= always;
    }
    mcp.set_model_access(&entry, access != ModelAccess::Off);
    Ok(())
}

#[cfg(feature = "rich-tui")]
fn source_path(
    source: newt_core::mcp::McpSource,
    name: &str,
    workspace: &str,
    shadow_of_same_name: bool,
) -> anyhow::Result<PathBuf> {
    use newt_core::mcp::McpSource;
    let path = match source {
        McpSource::Configuration if shadow_of_same_name => Config::mcp_server_shadow_path(name)?,
        McpSource::Configuration => Config::mcp_server_owner_path(name)?,
        McpSource::UserMcpFile => Config::user_config_dir().map(|dir| dir.join("mcp.toml")),
        McpSource::ClaudeUser => {
            std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".claude.json"))
        }
        McpSource::ClaudeProject => Some(PathBuf::from(workspace).join(".mcp.json")),
    };
    path.ok_or_else(|| {
        ConfigFailure("Could not determine the file that owns this registration.").into()
    })
}

#[cfg(feature = "rich-tui")]
fn next_definition(
    report: &McpDiscoveryReport,
    selected: &DiscoveredMcpServer,
    workspace: &str,
) -> anyhow::Result<Option<(String, PathBuf)>> {
    report
        .conflicts
        .iter()
        .find(|conflict| conflict.winner == selected.entry.name)
        .map(|conflict| {
            let path = source_path(
                conflict.source,
                &conflict.name,
                workspace,
                selected.source == conflict.source && selected.entry.name == conflict.name,
            )?;
            Ok((conflict.name.clone(), path))
        })
        .transpose()
}

#[cfg(feature = "rich-tui")]
fn remove_registration(
    report: &McpDiscoveryReport,
    selected: &DiscoveredMcpServer,
    workspace: &str,
    mcp: &mut Mcp,
    surface: &mut dyn InputSurface,
    exit: Option<&std::sync::atomic::AtomicBool>,
) -> anyhow::Result<bool> {
    let name = &selected.entry.name;
    let owner = source_path(selected.source, name, workspace, false)?;
    anyhow::ensure!(
        selected.entry.trust == McpTrust::Trusted,
        "Registration is managed by {}. Remove it at that source to change what Newt discovers.",
        owner.display().to_string().escape_debug()
    );
    let editable = Config::mcp_server_edit_path(name, false, |_| {
        "remove it at that source to change what Newt discovers".into()
    })?;
    anyhow::ensure!(
        editable == owner,
        "The registration owner changed. Reopen the picker."
    );
    let label = owner.display().to_string().escape_debug().to_string();
    let snapshot = std::fs::read_to_string(&owner)
        .map_err(|_| anyhow::anyhow!("Could not read the registration file {label}."))?;
    anyhow::ensure!(
        !std::fs::metadata(&owner)?.permissions().readonly(),
        "The registration file {label} is read-only."
    );
    let survivor = next_definition(report, selected, workspace)?;
    let mut body = format!(
        "Remove {} from {label}?\nSaved sign-in and other definitions are kept.",
        name.escape_debug()
    );
    if let Some((name, path)) = &survivor {
        body.push_str(&format!(
            "\n{} in {} will become visible.",
            name.escape_debug(),
            path.display().to_string().escape_debug()
        ));
    }
    match confirm_removal(&body, |menu| surface.present_interaction(menu)) {
        Some(true) => {}
        None => {
            if let Some(exit) = exit {
                exit.store(true, Ordering::Relaxed);
            }
            return Ok(false);
        }
        Some(false) => return Ok(false),
    }
    let current = current_report(workspace)?;
    still_selected(&current, selected)?;
    anyhow::ensure!(
        next_definition(&current, selected, workspace)? == survivor,
        "The definitions behind this registration changed. Reopen the picker."
    );
    Config::remove_mcp_registration(&owner, &selected.entry, &snapshot).map_err(|_| {
        ConfigFailure(
            "Could not remove the registration. Check its owning file and reopen the picker.",
        )
    })?;
    mcp.forget_registration(name);
    Ok(true)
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
        #[cfg(feature = "rich-tui")]
        let manage = context.surface_is_rich;
        #[cfg(not(feature = "rich-tui"))]
        let manage = false;
        let rows: Vec<_> = report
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
                #[cfg(feature = "rich-tui")]
                let last = if let Some(access) = manage.then(|| model_access(mcp, entry)).flatten()
                {
                    let mut text = format!("Model access {}", access.label());
                    if let Some(last) = last {
                        text.push_str(" · ");
                        text.push_str(&last);
                    }
                    Some(text)
                } else {
                    last
                };
                (entry.name.clone(), row_state(mcp, entry), last)
            })
            .collect();
        let pick = pick(&rows, &report.conflicts, manage, |menu| {
            surface.present_interaction(menu)
        });
        context.cancel.store(false, Ordering::Relaxed);
        let remembered_failures: BTreeMap<_, _> = report
            .servers
            .iter()
            .filter_map(|server| {
                mcp.batch_skip_reason(&server.entry)
                    .map(|reason| (server.entry.name.as_str(), reason.to_owned()))
            })
            .collect();
        #[cfg(feature = "rich-tui")]
        let selected_access = match pick {
            Pick::Server(i) if manage => model_access(mcp, &report.servers[i].entry),
            _ => None,
        };
        let mut attempt = |server: &DiscoveredMcpServer, surface: &mut dyn InputSurface, kind| {
            let mut selected = server.clone();
            let result = login(&mut selected, mcp, surface, gate, &context, kind)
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
                let kind = ActionKind::Login;
                #[cfg(feature = "rich-tui")]
                let mut kind = kind;
                #[cfg(feature = "rich-tui")]
                if manage {
                    let selected = &report.servers[i];
                    match server_action(
                        &selected.entry.name,
                        rows[i].1.can_login(),
                        selected_access,
                        |menu| surface.present_interaction(menu),
                    ) {
                        ServerAction::SignIn => {}
                        ServerAction::ShowLoginLink => kind = ActionKind::ShowLoginLink,
                        ServerAction::Back => continue,
                        ServerAction::Exit => {
                            if let Some(exit) = exit {
                                exit.store(true, Ordering::Relaxed);
                            }
                            return Ok(());
                        }
                        ServerAction::Access(access) => {
                            if let Err(error) =
                                set_model_access(selected, context.workspace, mcp, access)
                            {
                                print(&error.to_string());
                            }
                            continue;
                        }
                        ServerAction::Remove => {
                            match remove_registration(
                                &report,
                                selected,
                                context.workspace,
                                mcp,
                                surface,
                                exit,
                            ) {
                                Ok(true) => {
                                    outcomes.remove(&selected.entry.name);
                                    print(&format!(
                                        "Removed {}.",
                                        selected.entry.name.escape_debug()
                                    ));
                                }
                                Ok(false) => {}
                                Err(error) => print(&error.to_string()),
                            }
                            if exit.is_some_and(|exit| exit.load(Ordering::Relaxed)) {
                                return Ok(());
                            }
                            continue;
                        }
                    }
                }
                let message =
                    attempt(&report.servers[i], surface, kind).unwrap_or_else(|reason| reason);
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
                    |server| {
                        if let Some(reason) = remembered_failures.get(server.entry.name.as_str()) {
                            return BatchOutcome::Skipped(Some(reason.clone()));
                        }
                        match batch_answer(&server.entry.name, |menu| {
                            surface.present_interaction(menu)
                        }) {
                            BatchAnswer::Login => BatchOutcome::Attempted(
                                attempt(server, surface, ActionKind::Login).map(|_| ()),
                            ),
                            BatchAnswer::Skip => BatchOutcome::Skipped(None),
                            BatchAnswer::Stop => BatchOutcome::Stopped,
                            BatchAnswer::Exit => {
                                if let Some(exit) = exit {
                                    exit.store(true, Ordering::Relaxed);
                                }
                                BatchOutcome::Stopped
                            }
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
