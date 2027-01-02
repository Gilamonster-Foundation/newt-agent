//! In-session browser login uses the live MCP manager and the operator's existing grants.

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
use newt_core::tty::PromptWindow;
use newt_core::Config;
use newt_mcp_config::mcp::{
    DiscoveredMcpServer, McpDiscoveryReport, McpServerEntry, McpTrust, TransportKind,
};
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
    kind: ActionKind,
) -> anyhow::Result<Option<usize>>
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
) -> anyhow::Result<Option<usize>>
where
    F: FnMut(&PromptWindow, &SurfaceInteraction) -> PromptChoice,
{
    still_selected(&current_report(context.workspace)?, selected)?;
    let mut entry = selected.entry.clone();
    entry.enabled = true;
    let selected = selected.clone();
    let workspace = context.workspace.to_owned();
    perform(mcp, surface, gate, context, &entry, kind, move || {
        still_selected(&current_report(&workspace)?, &selected)
    })?
}

#[cfg(feature = "rich-tui")]
fn model_access(mcp: &Mcp, entry: &McpServerEntry) -> Option<ModelAccess> {
    (entry.trust == McpTrust::Trusted
        && !entry.suppress_import
        && entry.transport != TransportKind::Sse)
        .then(|| {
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
pub(crate) fn set_model_access(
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
    source: newt_mcp_config::mcp::McpSource,
    name: &str,
    workspace: &str,
    shadow_of_same_name: bool,
) -> anyhow::Result<PathBuf> {
    use newt_mcp_config::mcp::McpSource;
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
pub(crate) fn add_registration(
    workspace: &str,
    surface: &mut dyn InputSurface,
    exit: Option<&std::sync::atomic::AtomicBool>,
) -> anyhow::Result<bool> {
    let mut ask = |interaction: &SurfaceInteraction| {
        let answer = surface.present_interaction(interaction);
        if answer == newt_policy::HumanQuestionOutcome::ExitRequested {
            if let Some(exit) = exit {
                exit.store(true, Ordering::Relaxed);
            }
        }
        answer
    };
    let Some(entry) = crate::mcp_auth_panel::registration_form(&mut ask)? else {
        return Ok(false);
    };
    let report = current_report(workspace)?;
    anyhow::ensure!(
        !report.servers.iter().any(|s| s.entry.name == entry.name),
        "A server with that name is already registered."
    );
    let path = Config::user_config_dir()
        .ok_or_else(|| {
            anyhow::anyhow!(
                "Cannot locate the {title} configuration directory.",
                title = newt_core::build_info::agent_title()
            )
        })?
        .join("mcp.toml");
    let snapshot = Config::read_optional_mcp_file(&path)?;
    let target = if entry.transport == TransportKind::Http {
        entry.url.as_deref().unwrap_or_default().to_owned()
    } else {
        format!(
            "{} {:?}",
            entry.command.as_deref().unwrap_or_default(),
            entry.args
        )
    };
    let oauth = entry
        .oauth_client_id
        .as_ref()
        .map_or_else(String::new, |id| {
            format!(
                "\nOAuth client ID: {} · callback port: {}",
                id.escape_debug(),
                entry
                    .oauth_callback_port
                    .map_or_else(|| "automatic".into(), |port| port.to_string())
            )
        });
    let body = format!("Add {}?\n{target}{oauth}\nSave in {}. Model access starts Off; sign in or reconnect, then use Space to enable it.", entry.name.escape_debug(), path.display());
    if crate::mcp_auth_panel::confirm_action(&body, ("n", "Cancel"), ("y", "Add server"), &mut ask)
        != Some(true)
    {
        return Ok(false);
    }
    anyhow::ensure!(
        !current_report(workspace)?
            .servers
            .iter()
            .any(|s| s.entry.name == entry.name),
        "A server with that name was registered while the form was open."
    );
    Config::add_mcp_registration(&path, &entry, snapshot.as_deref())?;
    Ok(true)
}

#[cfg(feature = "rich-tui")]
pub(crate) fn remove_registration(
    report: &McpDiscoveryReport,
    selected: &DiscoveredMcpServer,
    workspace: &str,
    mcp: &mut Mcp,
    surface: &mut dyn InputSurface,
    exit: Option<&std::sync::atomic::AtomicBool>,
) -> anyhow::Result<bool> {
    let name = &selected.entry.name;
    let owner = source_path(selected.source, name, workspace, false)?;
    let owner_label = owner.display().to_string().escape_debug().to_string();
    let borrowed = matches!(
        selected.source,
        newt_mcp_config::mcp::McpSource::ClaudeUser
            | newt_mcp_config::mcp::McpSource::ClaudeProject
    );
    let restore = selected.entry.suppress_import;
    let target = if borrowed {
        Config::mcp_import_suppression_path()?
    } else {
        anyhow::ensure!(selected.entry.trust == McpTrust::Trusted,
            "Registration is managed by {owner_label}. Remove it at that source to change what {title} discovers.", title = newt_core::build_info::agent_title());
        let editable = Config::mcp_server_edit_path(name, false, |_| {
            format!(
                "remove it at that source to change what {title} discovers",
                title = newt_core::build_info::agent_title()
            )
        })?;
        anyhow::ensure!(
            editable == owner,
            "The registration owner changed. Reopen the picker."
        );
        editable
    };
    let label = target.display().to_string().escape_debug().to_string();
    let snapshot = Config::read_optional_mcp_file(&target)?;
    if snapshot.is_some() {
        anyhow::ensure!(
            !std::fs::metadata(&target)?.permissions().readonly(),
            "The registration file {label} is read-only."
        );
    }
    let survivor = next_definition(report, selected, workspace)?;
    let mut body = if borrowed {
        format!("Suppress {} in {title}?\nThe foreign configuration {owner_label} is preserved. A disabled tombstone is written to {label}. Saved sign-in is kept.", name.escape_debug(), title = newt_core::build_info::agent_title())
    } else if restore {
        format!("Restore import of {}?\nRemove the suppression from {label}. Saved sign-in and foreign configuration are kept.", name.escape_debug())
    } else {
        format!(
            "Remove {} from {label}?\nSaved sign-in and other definitions are kept.",
            name.escape_debug()
        )
    };
    if let Some((name, path)) = survivor.as_ref().filter(|_| !borrowed) {
        body.push_str(&format!(
            "\n{} in {} will become visible.",
            name.escape_debug(),
            path.display().to_string().escape_debug()
        ));
    }
    match confirm_removal(&body, restore, |menu| surface.present_interaction(menu)) {
        Some(true) => {}
        None => {
            if let Some(exit) = exit {
                exit.store(true, Ordering::Relaxed);
            }
            return Ok(false);
        }
        Some(false) => return Ok(false),
    }
    let recheck = || -> anyhow::Result<()> {
        let current = current_report(workspace)?;
        still_selected(&current, selected)?;
        anyhow::ensure!(
            next_definition(&current, selected, workspace)? == survivor,
            "The definitions behind this registration changed. Reopen the picker."
        );
        Ok(())
    };
    mcp.cancel_login(name);
    if borrowed {
        Config::suppress_mcp_import(&target, selected, snapshot.as_deref(), recheck)?;
    } else {
        recheck()?;
        Config::remove_mcp_registration(
            &target,
            &selected.entry,
            snapshot
                .as_deref()
                .ok_or_else(|| anyhow::anyhow!("Registration disappeared."))?,
        )
        .map_err(|_| {
            ConfigFailure(
                "Could not remove the registration. Check its owning file and reopen the picker.",
            )
        })?;
    }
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
    let print = |line: &str| crate::print_newt(line, color, verbose);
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
                let last = last.or_else(|| mcp.picker_outcome(server));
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
                        mcp.pending_authorization_link(selected).is_some(),
                        model_access(mcp, &selected.entry),
                        !selected.entry.enabled,
                        selected.entry.suppress_import,
                        |menu| surface.present_interaction(menu),
                    ) {
                        ServerAction::SignIn => {}
                        ServerAction::ShowLoginLink
                            if mcp.has_pending_login(&selected.entry.name) =>
                        {
                            still_selected(&current_report(context.workspace)?, selected)?;
                            if let Some(link) = mcp.pending_authorization_link(selected) {
                                println!("{link}");
                            } else {
                                print("The sign-in link is no longer available.");
                            }
                            continue;
                        }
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
                                        "{} {}.",
                                        if selected.entry.suppress_import {
                                            "Restored import of"
                                        } else if selected.entry.trust == McpTrust::Untrusted {
                                            "Suppressed"
                                        } else {
                                            "Removed"
                                        },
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
                let mut server = report.servers[i].clone();
                let message = match login(&mut server, mcp, surface, gate, &context, kind) {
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
                if !mcp.queue_auth_batch(targets) {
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
    while let Some(mut server) = mcp.next_auth_target() {
        let name = &server.entry.name;
        if let Some(reason) = mcp.batch_skip_reason(&server).map(str::to_owned) {
            mcp.record_batch_step(
                name,
                &crate::auth_command::BatchOutcome::Skipped(Some(reason)),
            );
            continue;
        }
        match batch_answer(name, |menu| surface.present_interaction(menu)) {
            BatchAnswer::Skip => {
                mcp.record_batch_step(name, &crate::auth_command::BatchOutcome::Skipped(None));
                crate::print_newt(
                    &format!("{} · skipped", name.escape_debug()),
                    gate.color,
                    gate.verbose,
                );
                continue;
            }
            BatchAnswer::Stop => {
                mcp.record_batch_step(name, &crate::auth_command::BatchOutcome::Stopped);
                if let Some(summary) = mcp.stop_auth_batch() {
                    crate::print_newt(&summary, gate.color, gate.verbose);
                }
                break;
            }
            BatchAnswer::Exit => {
                mcp.record_batch_step(name, &crate::auth_command::BatchOutcome::Stopped);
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
        context.cancel.store(false, Ordering::Relaxed);
        let result = login(&mut server, mcp, surface, gate, context, ActionKind::Login);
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
                mcp.record_batch_step(name, &crate::auth_command::BatchOutcome::Attempted(Ok(())));
                crate::print_newt(
                    &format!("{} · {count} tools connected", name.escape_debug()),
                    gate.color,
                    gate.verbose,
                );
            }
            Err(error) => {
                let reason = login_failure(&server.entry, &error);
                mcp.record_batch_step(
                    name,
                    &crate::auth_command::BatchOutcome::Attempted(Err(reason.clone())),
                );
                crate::print_newt(
                    &format!("{} · {reason}", name.escape_debug()),
                    gate.color,
                    gate.verbose,
                );
                if context.cancel.load(Ordering::Relaxed)
                    || gate.exit.is_some_and(|exit| exit.load(Ordering::Relaxed))
                {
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
    use newt_mcp_config::mcp::McpSource;

    #[cfg(feature = "rich-tui")]
    #[test]
    fn rich_model_access_upgrades_enabled_registrations_to_off() {
        let legacy = "[[mcp_servers]]\nname='fixture'\ncommand='fixture'\nenabled=true\n";
        for (grant, expected) in [
            ("", ModelAccess::Off),
            ("model_access=true", ModelAccess::Always),
        ] {
            let entry =
                newt_mcp_config::mcp::parse_newt_mcp_toml(&format!("{legacy}{grant}")).remove(0);
            let mut mcp = Mcp::empty();
            mcp.track_entry(entry.clone());
            assert_eq!(model_access(&mcp, &entry), Some(expected));
            mcp.set_model_access(&entry, true);
            let mut next = Mcp::empty();
            next.track_entry(entry.clone());
            assert_eq!(model_access(&next, &entry), Some(expected));
        }
    }

    /// A grant for this session shows as Session, not Always, until it is
    /// saved, and withdrawing it shows Off again.
    #[cfg(feature = "rich-tui")]
    #[test]
    fn a_session_grant_shows_as_session_and_a_withdrawn_one_as_off() {
        let text = "[[mcp_servers]]\nname='fixture'\ncommand='fixture'\n";
        let entry = newt_mcp_config::mcp::parse_newt_mcp_toml(text).remove(0);
        let mut mcp = Mcp::empty();
        mcp.track_entry(entry.clone());
        assert_eq!(model_access(&mcp, &entry), Some(ModelAccess::Off));
        mcp.set_model_access(&entry, true);
        assert_eq!(model_access(&mcp, &entry), Some(ModelAccess::Session));
        mcp.set_model_access(&entry, false);
        assert_eq!(model_access(&mcp, &entry), Some(ModelAccess::Off));
    }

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
