//! The MCP panel's action boundary: terminal leases end before login or networking.

use crate::chat::InputSurface;
use crate::mcp::Mcp;
#[cfg(feature = "rich-tui")]
use crate::mcp::McpStatus;
#[cfg(feature = "rich-tui")]
use crate::mcp_panel::{McpPanel, ServerView};
use crate::permissions::{PromptChoice, PromptPermissionGate};
use newt_core::interaction_surface::SurfaceInteraction;
use newt_core::tty::PromptWindow;
use newt_mcp_config::mcp::{McpServerEntry, TransportKind};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ActionKind {
    Login,
    #[cfg_attr(not(feature = "rich-tui"), allow(dead_code))]
    ShowLoginLink,
    Reconnect,
    #[cfg(feature = "rich-tui")]
    Test,
    #[cfg(feature = "rich-tui")]
    Mute,
    #[cfg(feature = "rich-tui")]
    Unmute,
    #[cfg(feature = "rich-tui")]
    Add,
    #[cfg(feature = "rich-tui")]
    Remove,
}

pub(crate) struct Context<'a> {
    pub cfg: &'a newt_core::Config,
    pub workspace: &'a str,
    pub runtime: &'a tokio::runtime::Handle,
    pub cancel: Arc<AtomicBool>,
    pub terminal_owns_turn: bool,
    #[cfg(feature = "rich-tui")]
    pub surface_is_rich: bool,
}

pub(crate) fn discovery(
    cfg: &newt_core::Config,
    workspace: &str,
) -> newt_mcp_config::mcp::McpDiscoveryReport {
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    let file = newt_core::Config::user_config_dir().map(|dir| dir.join("mcp.toml"));
    newt_mcp_config::mcp::discover_report_with_namespace_mode(
        &cfg.mcp_servers,
        file.as_deref(),
        home.as_deref(),
        std::path::Path::new(workspace),
        cfg.tui
            .as_ref()
            .is_none_or(|tui| tui.sanitize_mcp_server_names),
    )
}

#[cfg(feature = "rich-tui")]
fn authentication(entry: &McpServerEntry) -> String {
    if newt_mcp_config::mcp::admit(entry).is_err() {
        return "not inspected; configuration not admitted".into();
    }
    if entry.transport == TransportKind::Stdio {
        return "server-managed; connection does not verify service login".into();
    }
    if crate::mcp::has_plaintext_authorization_header(entry) {
        return "unsafe plaintext Authorization; use a credential reference".into();
    }
    if crate::mcp::has_configured_authorization_header(entry) {
        return "configured credential reference (not verified)".into();
    }
    let Some(url) = entry.url.as_ref() else {
        return "no endpoint".into();
    };
    let status = crate::mcp_token::auth_status(&[(entry.name.clone(), url.clone())]);
    use crate::mcp_token::AuthState;
    match status.first().map(|status| &status.state) {
        Some(AuthState::Valid) => "saved login valid; server acceptance checked on connection",
        Some(AuthState::Expired) => "saved login expired",
        Some(AuthState::NeedsMigration) => "fresh login required",
        _ => "no saved OAuth login (server may allow anonymous access)",
    }
    .into()
}

#[cfg(feature = "rich-tui")]
fn views(mcp: &Mcp, report: &newt_mcp_config::mcp::McpDiscoveryReport) -> Vec<ServerView> {
    let mut views = report
        .servers
        .iter()
        .map(|server| ServerView {
            entry: server.entry.clone(),
            source: server.source,
            status: mcp
                .statuses
                .iter()
                .find(|(name, _)| name == &server.entry.name)
                .map(|(_, status)| status.clone()),
            auth: mcp
                .pending_login_label(&server.entry.name)
                .unwrap_or_else(|| authentication(&server.entry)),
            tools: mcp.server_tools(&server.entry.name),
            muted: mcp.is_muted(&server.entry.name),
            conflict: None,
        })
        .collect::<Vec<_>>();
    for conflict in &report.conflicts {
        // The hidden row never acquires a connection or auth state. Its winner
        // supplies no executable authority: the panel refuses every action.
        if let Some(winner) = report
            .servers
            .iter()
            .find(|server| server.entry.name == conflict.winner)
        {
            let mut entry = winner.entry.clone();
            entry.name = conflict.name.clone();
            entry.command = None;
            entry.url = None;
            entry.login_argv.clear();
            entry.enabled = false;
            views.push(ServerView {
                entry,
                source: conflict.source,
                status: Some(McpStatus::Disabled),
                auth: "not inspected; shadowed configuration".into(),
                tools: vec![],
                muted: false,
                conflict: Some(conflict.winner.clone()),
            });
        }
    }
    views
}

/// What the panel and a bulk-login row say about a failed operation. A failed
/// login names the phase it stood in (#3448): fifteen different failures used
/// to read as one sentence, and an operator could not tell a missing network
/// approval from a refused code from a server that would not reconnect.
pub(crate) fn failure_message(error: &anyhow::Error) -> String {
    if error
        .downcast_ref::<crate::mcp_token::ResourceMismatch>()
        .is_some()
    {
        return "protected resource mismatch".into();
    }
    if let Some(changed) = error.downcast_ref::<crate::mcp_auth::ConfigFailure>() {
        return changed.to_string();
    }
    let phase = error.downcast_ref::<crate::mcp_token::LoginPhase>();
    match (phase, failure_reason(error)) {
        (_, Some(reason)) if reason == CANCELLED => reason,
        (Some(phase), Some(reason)) => format!("{phase}: {reason}"),
        (Some(phase), None) => format!(
            "{phase}: not classified · `newt auth <server>` in a shell shows the full error"
        ),
        (None, Some(reason)) => reason,
        (None, None) => {
            "Operation failed. Check server configuration, authentication, and OCAP grants.".into()
        }
    }
}

const CANCELLED: &str = "Cancelled";

fn no_callback_received(error: &anyhow::Error) -> bool {
    use crate::mcp_token::LoginPhase;
    error.downcast_ref::<LoginPhase>() == Some(&LoginPhase::Callback)
        && error
            .chain()
            .any(|cause| cause.to_string() == "timed out waiting for OAuth callback")
}

fn skip_after_login_failure(error: &anyhow::Error) -> bool {
    use crate::mcp_token::{
        AuthorizationRejected, ResourceMismatch, StaticClientNeedsIssuerParameter,
        TokenExchangeRefused,
    };
    error.is::<AuthorizationRejected>()
        || error.is::<ResourceMismatch>()
        || error.is::<StaticClientNeedsIssuerParameter>()
        || error.is::<TokenExchangeRefused>()
        || error.is::<newt_mcp_client::HttpNetGrantRequired>()
        || no_callback_received(error)
}

/// The safe, specific reason for a failure, when one is known.
fn failure_reason(error: &anyhow::Error) -> Option<String> {
    // No arbitrary transport body, credential-bearing URL, or child stderr is
    // copied into the panel. Typed protocol/network errors remain actionable.
    // A host-grant cause wins over the 401 it explains: an approval, not a
    // login, recovers a refresh blocked by the net grant.
    if let Some(credential) = error.downcast_ref::<crate::mcp_token::CredentialInBrowserUrl>() {
        return Some(credential.to_string());
    }
    if let Some(bind) = error.downcast_ref::<crate::mcp_token::CallbackBindFailed>() {
        return Some(bind.to_string());
    }
    if let Some(refused) = error.downcast_ref::<crate::mcp_token::AuthorizationRejected>() {
        return Some(refused.to_string());
    }
    if let Some(required) = error.downcast_ref::<newt_mcp_client::HttpNetGrantRequired>() {
        return Some(format!(
            "OCAP network approval needed for {}",
            required.host
        ));
    }
    if error
        .downcast_ref::<crate::mcp_token::StaticClientNeedsIssuerParameter>()
        .is_some()
    {
        // A protocol capability of the issuer: no local grant supplies it.
        return Some(
            "the issuer does not send the RFC 9207 `iss` parameter that a pre-registered \
             client on the shared callback needs · use a client registered with its own \
             callback, or an issuer that supports it"
                .into(),
        );
    }
    if let Some(refused) = error.downcast_ref::<crate::mcp_token::TokenExchangeRefused>() {
        return Some(format!(
            "the token endpoint refused the code: HTTP {}{}",
            refused.status.as_u16(),
            refused
                .code
                .as_ref()
                .map(|code| format!(" · OAuth error `{code}`"))
                .unwrap_or_default()
        ));
    }
    if let Some(status) = newt_mcp_client::http_error_status(error) {
        return Some(format!(
            "HTTP {status}{}",
            if status == 401 {
                format!(
                    " · login required or credential rejected · {}",
                    crate::mcp::LOGIN_REMEDIATION
                )
            } else {
                " · connection failed".into()
            }
        ));
    }
    // A dead refresh grant: the token endpoint answered `invalid_grant`.
    if error
        .downcast_ref::<crate::mcp_token::OAuthGrantRejected>()
        .is_some()
    {
        return Some(format!(
            "Saved login was rejected (invalid_grant) · {}",
            crate::mcp::LOGIN_REMEDIATION
        ));
    }
    if let (Some(_), Some(io)) = (
        error.downcast_ref::<crate::mcp_token::LoginPhase>(),
        error
            .chain()
            .find_map(|cause| cause.downcast_ref::<std::io::Error>()),
    ) {
        return Some(format!("I/O error: {}", io.kind()));
    }
    if no_callback_received(error) {
        return Some("no callback received. The browser may have shown a provider error such as redirect not allowed.".into());
    }
    let reason = format!("{error:#}");
    let known = if reason.contains("cancelled") {
        CANCELLED
    } else if error
        .chain()
        .any(|cause| cause.to_string() == "timed out waiting for OAuth callback")
    {
        "No browser callback arrived before the sign-in deadline. {Agent} cannot see a redirect rejection displayed only in your browser."
    } else if reason.contains("already pending") {
        "A browser sign-in is already pending for this server."
    } else if crate::mcp::closed_during_initialize(&reason) {
        "Server exited during initialization; check its runtime and filesystem grants."
    } else if reason.contains("disabled") {
        "Server is disabled in configuration."
    } else if reason.contains("not admitted") || reason.contains("untrusted") {
        "Configuration is not admitted; review and import it before connecting."
    } else if reason.contains("Authorization reference") {
        "Login is managed by the configured Authorization reference."
    } else if reason.contains("disconnected") {
        "Server is disconnected; choose Reconnect first."
    } else {
        return None;
    };
    Some(newt_core::build_info::name_the_agent(known))
}

#[cfg(feature = "rich-tui")]
fn confirm_login(
    surface: &mut dyn InputSurface,
    entry: &McpServerEntry,
) -> newt_policy::HumanQuestionOutcome {
    let argv = entry.operator_login_argv().unwrap_or_default();
    let definition = newt_core::interaction_form::confirm(
        format!("Run the configured login for `{}`?\nProgram and literal arguments: {argv:?}", entry.name),
        "This is an operator host command. The MCP connection will be recreated only after successful login.",
        "Run login", "Cancel");
    surface.present_interaction(&SurfaceInteraction::blocking(definition))
}

/// The single exit for an operation outcome (#3013): the panel footer shows it
/// until the next page change, and `emit` commits it to scrollback so a
/// finished operation is distinguishable from a hung one once the panel closes.
/// Every outcome goes through here; nothing sets `panel.message` directly.
#[cfg(feature = "rich-tui")]
fn outcome(panel: &mut McpPanel, message: String, emit: &mut dyn FnMut(&str)) {
    emit(&message);
    panel.message = message;
}

#[cfg(feature = "rich-tui")]
pub(crate) fn run<F>(
    mcp: &mut Mcp,
    surface: &mut dyn InputSurface,
    gate: &mut PromptPermissionGate<'_, F>,
    context: Context<'_>,
) -> anyhow::Result<()>
where
    F: FnMut(&PromptWindow, &SurfaceInteraction) -> PromptChoice,
{
    let report = crate::mcp_auth::current_report(context.workspace)?;
    let mut panel = McpPanel::new(
        views(mcp, &report),
        context
            .cfg
            .tui
            .as_ref()
            .is_none_or(|tui| tui.sanitize_mcp_server_names),
    );
    panel.notices = report.diagnostics;
    let (color, verbose) = (gate.color, gate.verbose);
    let mut commit = |text: &str| crate::print_newt(text, color, verbose);
    loop {
        let window = surface.open_panel(crate::session_worker::PanelMode::Transcript(24));
        crate::panel::drive(&mut panel, 24, window.as_ref())?;
        drop(window);
        let Some(action) = panel.take_action() else {
            return Ok(());
        };
        let report = crate::mcp_auth::current_report(context.workspace)?;
        if action.kind == ActionKind::Add {
            let result = crate::mcp_auth::add_registration(context.workspace, surface, gate.exit);
            let message = match result {
                Ok(true) => "Server added · select it to sign in or reconnect".into(),
                Ok(false) => "Add cancelled".into(),
                Err(error) => error.to_string(),
            };
            outcome(&mut panel, message, &mut commit);
            let report = crate::mcp_auth::current_report(context.workspace)?;
            panel.refresh(views(mcp, &report));
            panel.notices = report.diagnostics;
            if gate.exit.is_some_and(|exit| exit.load(Ordering::Relaxed)) {
                return Ok(());
            }
            continue;
        }
        let Some(server) = report
            .servers
            .iter()
            .find(|server| server.entry.name == action.server)
        else {
            outcome(
                &mut panel,
                "Server configuration changed; reopen MCP settings.".into(),
                &mut commit,
            );
            continue;
        };
        let entry = &server.entry;
        if action.kind == ActionKind::Remove {
            let result = crate::mcp_auth::remove_registration(
                &report,
                server,
                context.workspace,
                mcp,
                surface,
                gate.exit,
            );
            let message = match result {
                Ok(true) => "Registration removed · saved sign-in kept".into(),
                Ok(false) => "Removal cancelled".into(),
                Err(error) => error.to_string(),
            };
            outcome(&mut panel, message, &mut commit);
            let report = crate::mcp_auth::current_report(context.workspace)?;
            panel.refresh(views(mcp, &report));
            panel.notices = report.diagnostics;
            if gate.exit.is_some_and(|exit| exit.load(Ordering::Relaxed)) {
                return Ok(());
            }
            continue;
        }
        if matches!(action.kind, ActionKind::Mute | ActionKind::Unmute) {
            let access = if action.kind == ActionKind::Mute {
                crate::mcp_auth_panel::ModelAccess::Off
            } else {
                crate::mcp_auth_panel::ModelAccess::Always
            };
            let message =
                match crate::mcp_auth::set_model_access(server, context.workspace, mcp, access) {
                    Ok(()) => format!(
                        "{} · model access {} · saved for future sessions",
                        entry.name,
                        access.label()
                    ),
                    Err(error) => error.to_string(),
                };
            outcome(&mut panel, message, &mut commit);
            let report = crate::mcp_auth::current_report(context.workspace)?;
            panel.refresh(views(mcp, &report));
            panel.notices = report.diagnostics;
            continue;
        }
        context.cancel.store(false, Ordering::Relaxed);
        if action.kind == ActionKind::Login && entry.transport == TransportKind::Stdio {
            let Some(argv) = entry.operator_login_argv() else {
                outcome(
                    &mut panel,
                    "No trusted login_argv configured. Log in using the server's CLI, then Reconnect.".into(),
                    &mut commit,
                );
                continue;
            };
            match confirm_login(surface, entry) {
                newt_policy::HumanQuestionOutcome::Answer(answer)
                    if answer == "yes" || answer.eq_ignore_ascii_case("y") => {}
                newt_policy::HumanQuestionOutcome::ExitRequested => {
                    if let Some(exit) = gate.exit {
                        exit.store(true, Ordering::Relaxed);
                    }
                    return Ok(());
                }
                _ => {
                    outcome(&mut panel, "Login cancelled".into(), &mut commit);
                    continue;
                }
            }
            match surface.run_login_argv(argv, gate.color, gate.verbose) {
                Ok(true) => {}
                Ok(false) => {
                    outcome(
                        &mut panel,
                        "Login failed or was interrupted; connection unchanged.".into(),
                        &mut commit,
                    );
                    continue;
                }
                Err(_) => {
                    outcome(
                        &mut panel,
                        "Could not run the configured login; connection unchanged.".into(),
                        &mut commit,
                    );
                    continue;
                }
            }
        }
        let result = perform(mcp, surface, gate, &context, entry, action.kind, || Ok(()))?;
        let message = match result {
            Ok(Some(count)) => format!("Success · {count} tools available"),
            Ok(None) => {
                commit(&pending_message(&entry.name));
                return Ok(());
            }
            Err(error) => failure_message(&error),
        };
        outcome(&mut panel, message, &mut commit);
        let report = crate::mcp_auth::current_report(context.workspace)?;
        panel.refresh(views(mcp, &report));
        panel.notices = report.diagnostics;
        if gate.exit.is_some_and(|exit| exit.load(Ordering::Relaxed)) {
            return Ok(());
        }
    }
}

/// Race cancellable protocol I/O against the terminal owner's existing flag.
/// OAuth's listener is joined by its own flow before this wraps its reconnect.
pub(crate) async fn until_cancelled<T>(
    cancel: &AtomicBool,
    operation: impl std::future::Future<Output = anyhow::Result<T>>,
) -> anyhow::Result<T> {
    let result = tokio::select! {
        biased;
        () = async {
            while !cancel.load(Ordering::Relaxed) {
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            }
        } => anyhow::bail!("MCP operation cancelled"),
        result = operation => result,
    };
    anyhow::ensure!(!cancel.load(Ordering::Relaxed), "MCP operation cancelled");
    result
}

/// One Login / Reconnect / Test against `entry`, under the same caveats, net
/// grants and Ctrl-C watch whichever surface asked (the panel, or
/// `/mcp login-all`). The outer error is the gate's; the inner is the
/// operation's.
pub(crate) fn perform<F>(
    mcp: &mut Mcp,
    surface: &mut dyn InputSurface,
    gate: &mut PromptPermissionGate<'_, F>,
    context: &Context<'_>,
    entry: &McpServerEntry,
    kind: ActionKind,
    after_login: impl FnOnce() -> anyhow::Result<()> + Send + 'static,
) -> anyhow::Result<anyhow::Result<Option<usize>>>
where
    F: FnMut(&PromptWindow, &SurfaceInteraction) -> PromptChoice,
{
    let caveats = gate.current_caveats()?;
    let mut hosts = context
        .cfg
        .tui
        .as_ref()
        .map_or_else(Vec::new, |tui| tui.permissions.net.clone());
    hosts.extend(gate.retained_net_hosts());
    hosts.sort();
    hosts.dedup();
    let insecure = context
        .cfg
        .tui
        .as_ref()
        .map_or(&[][..], |tui| tui.mcp_allow_insecure_hosts.as_slice());
    surface.turn_started(context.cancel.clone());
    crate::print_newt(
        "MCP operation running · Ctrl-C cancels",
        gate.color,
        gate.verbose,
    );
    let mut grant_net = |request: &newt_policy::PermissionRequest| gate.ask_mcp_net_grant(request);
    let result = crate::with_interrupt_watch(!context.terminal_owns_turn, &context.cancel, || {
        tokio::task::block_in_place(|| {
            context.runtime.block_on(async {
                if matches!(kind, ActionKind::Login | ActionKind::ShowLoginLink)
                    && entry.transport == TransportKind::Http
                {
                    let selected = crate::mcp_auth::current_report(context.workspace)?
                        .servers
                        .into_iter()
                        .find(|s| s.entry.name == entry.name)
                        .ok_or_else(|| anyhow::anyhow!("MCP configuration changed"))?;
                    let mut login_entry = selected.clone();
                    login_entry.entry.enabled = entry.enabled;
                    anyhow::ensure!(login_entry.entry == *entry, "MCP configuration changed");
                    let workspace = context.workspace.to_owned();
                    let outcome = mcp
                        .login_http(
                            &login_entry,
                            (caveats, hosts),
                            Some(&mut grant_net),
                            (context.cancel.clone(), kind == ActionKind::ShowLoginLink),
                            move || {
                                crate::mcp_auth::still_selected(
                                    &crate::mcp_auth::current_report(&workspace)?,
                                    &selected,
                                )?;
                                after_login()
                            },
                        )
                        .await;
                    mcp.record_login(
                        &login_entry,
                        match &outcome {
                            Ok(_) => "browser sign-in pending".to_string(),
                            Err(error) => failure_message(error),
                        },
                        outcome.as_ref().err().is_some_and(skip_after_login_failure),
                    );
                    outcome.map(|()| None)
                } else {
                    let result = until_cancelled(&context.cancel, async {
                        #[cfg(feature = "rich-tui")]
                        if kind == ActionKind::Test {
                            return mcp.test_connection(&entry.name).await;
                        }
                        mcp.reconnect(entry, &caveats, &hosts, insecure, Some(&mut grant_net))
                            .await
                    })
                    .await;
                    if context.cancel.load(Ordering::Relaxed) {
                        mcp.cancel_connection(&entry.name);
                        return Err(anyhow::anyhow!("MCP operation cancelled"));
                    }
                    result.map(Some)
                }
            })
        })
    });
    surface.turn_ended();
    Ok(result)
}

pub(crate) fn pending_message(name: &str) -> String {
    format!("Waiting for {name} to sign in. Chat is ready. {title} cannot see errors displayed only in the browser. Use `/mcp cancel {name}` to cancel this sign-in.", title = newt_core::build_info::agent_title())
}

pub(crate) fn finish_logins<F>(
    mcp: &mut Mcp,
    surface: &mut dyn InputSurface,
    gate: &mut PromptPermissionGate<'_, F>,
    context: Context<'_>,
) -> anyhow::Result<()>
where
    F: FnMut(&PromptWindow, &SurfaceInteraction) -> PromptChoice,
{
    for (server, result) in mcp.take_finished_logins() {
        let entry = &server.entry;
        context.cancel.store(false, Ordering::Relaxed);
        let skip = result.as_ref().err().is_some_and(skip_after_login_failure);
        let outcome = match result {
            Err(error) => Err(failure_message(&error)),
            Ok(()) => match perform(
                mcp,
                surface,
                gate,
                &context,
                entry,
                ActionKind::Reconnect,
                || Ok(()),
            ) {
                Ok(Ok(Some(count))) => {
                    let muted = if mcp.is_muted(&entry.name) {
                        " · muted this session"
                    } else {
                        ""
                    };
                    Ok(format!("Signed in · {count} tools connected{muted}"))
                }
                Ok(Ok(None)) => unreachable!("reconnect has no browser phase"),
                Ok(Err(error)) | Err(error) => Err(format!(
                    "Signed in · reconnect: {}",
                    failure_message(&error)
                )),
            },
        };
        mcp.record_batch_login_result(
            &entry.name,
            outcome.as_ref().map(|_| ()).map_err(Clone::clone),
        );
        let message = outcome.unwrap_or_else(|error| error);
        mcp.record_login(&server, message.clone(), skip);
        crate::print_newt(
            &format!("{} · {message}", entry.name.escape_debug()),
            gate.color,
            gate.verbose,
        );
    }
    crate::mcp_auth::advance_auth_batch(mcp, surface, gate, &context)
}

#[cfg(feature = "rich-tui")]
pub(crate) fn login_all<F>(
    mcp: &mut Mcp,
    _surface: &mut dyn InputSurface,
    gate: &mut PromptPermissionGate<'_, F>,
    context: Context<'_>,
) -> anyhow::Result<()>
where
    F: FnMut(&PromptWindow, &SurfaceInteraction) -> PromptChoice,
{
    let report = crate::mcp_auth::current_report(context.workspace)?;
    let entries: Vec<_> = report
        .servers
        .iter()
        .map(|server| server.entry.clone())
        .collect();
    let targets = crate::auth_command::login_all_targets(
        &entries,
        &|var| std::env::var(var).ok(),
        &crate::mcp::saved_oauth_valid,
    );
    let selected: Vec<_> = report
        .servers
        .into_iter()
        .filter(|s| targets.contains(&s.entry))
        .collect();
    let count = selected.len();
    let message = if count == 0 {
        "No MCP servers need sign-in.".into()
    } else if mcp.queue_auth_batch(selected) {
        format!("Queued {count} servers for sign-in. Use `/mcp cancel-batch` to stop the batch.")
    } else {
        "An MCP sign-in batch is already running.".into()
    };
    crate::print_newt(&message, gate.color, gate.verbose);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_callback_deadline_explains_a_possible_unseen_browser_error() {
        let error = anyhow::anyhow!("timed out waiting for OAuth callback")
            .context(crate::mcp_token::LoginPhase::Callback);
        assert_eq!(
            failure_message(&error),
            "browser authorization: no callback received. The browser may have shown a provider error such as redirect not allowed."
        );
        assert!(skip_after_login_failure(&error));
        let cancelled =
            anyhow::anyhow!("MCP login cancelled").context(crate::mcp_token::LoginPhase::Callback);
        assert!(!skip_after_login_failure(&cancelled));
    }

    #[tokio::test]
    async fn management_ready_operation_cannot_report_success_after_cancel() {
        let cancel = AtomicBool::new(false);
        let result = until_cancelled(&cancel, async {
            cancel.store(true, Ordering::Relaxed);
            Ok(7usize)
        })
        .await;
        assert_eq!(result.unwrap_err().to_string(), "MCP operation cancelled");
    }

    #[tokio::test]
    async fn management_cancel_drops_the_inflight_connection_operation() {
        struct Pending(Arc<AtomicBool>);
        impl Drop for Pending {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Relaxed);
            }
        }
        let dropped = Arc::new(AtomicBool::new(false));
        let pending = Pending(dropped.clone());
        let cancel = Arc::new(AtomicBool::new(false));
        let signal = cancel.clone();
        let worker = tokio::spawn(async move {
            until_cancelled(&signal, async move {
                let _pending = pending;
                std::future::pending::<anyhow::Result<usize>>().await
            })
            .await
        });
        tokio::task::yield_now().await;
        cancel.store(true, Ordering::Relaxed);
        // The worker noticing the flag (through its 25 ms poll) is the event;
        // the shared guard only names a hang. A 1 s budget expired under load
        // before the task was even scheduled.
        let error = tokio::time::timeout(newt_core::test_guard::HANG_GUARD, worker)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err();
        assert_eq!(error.to_string(), "MCP operation cancelled");
        assert!(dropped.load(Ordering::Relaxed));
    }

    #[test]
    #[cfg(feature = "rich-tui")]
    fn an_outcome_is_committed_to_scrollback_as_well_as_the_panel() {
        let mut panel = McpPanel::new(Vec::new(), true);
        let mut committed = Vec::new();
        outcome(
            &mut panel,
            "Success · 3 tools available".into(),
            &mut |text| committed.push(text.to_string()),
        );
        assert_eq!(panel.message, "Success · 3 tools available");
        assert_eq!(committed, ["Success · 3 tools available"]);
    }

    /// #3013: an outcome that only sets `panel.message` is invisible once the
    /// panel closes. The helper above is the one place allowed to do it.
    #[test]
    fn no_outcome_bypasses_the_commit_helper() {
        let src = include_str!("mcp_manager.rs");
        let production = src.split("#[cfg(test)]").next().unwrap();
        let direct = production.matches("panel.message =").count();
        assert_eq!(direct, 1, "only `outcome` may assign panel.message");
    }

    /// #3028: a 401 on connect/Reconnect, or an OAuth `invalid_grant` (a dead
    /// refresh token), tells the operator how to sign in again.
    #[test]
    fn a_rejected_credential_points_at_login_and_login_all_3028() {
        let unauthorized = anyhow::Error::new(newt_mcp_client::HttpStatusError::new(
            401,
            "Unauthorized",
            "",
        ));
        assert_eq!(
            failure_message(&unauthorized),
            "HTTP 401 · login required or credential rejected · choose Login, or run /mcp login-all"
        );
        let invalid_grant = anyhow::Error::new(crate::mcp_token::OAuthGrantRejected)
            .context("token refresh failed");
        assert_eq!(
            failure_message(&invalid_grant),
            "Saved login was rejected (invalid_grant) · choose Login, or run /mcp login-all"
        );
    }

    /// #3448: one bulk login with five different failures and a success. Each
    /// row names its phase and a reason an operator can act on, a network
    /// approval is not a rejected credential, a cancel is neither, a login
    /// that was saved but would not reconnect says so, and the totals hold.
    #[test]
    fn each_failed_login_row_names_its_phase_and_reason_3448() {
        use crate::mcp_token::LoginPhase;
        let failures: Vec<(&str, anyhow::Error)> = vec![
            (
                "wiki",
                anyhow::Error::new(crate::mcp_token::StaticClientNeedsIssuerParameter {
                    issuer: "https://issuer.example.test".into(),
                })
                .context(LoginPhase::Discovery),
            ),
            (
                "tickets",
                anyhow::Error::new(newt_mcp_client::HttpNetGrantRequired {
                    host: "auth.example.test".into(),
                    private: false,
                })
                .context(LoginPhase::Discovery),
            ),
            (
                "mail",
                anyhow::Error::new(crate::mcp_token::TokenExchangeRefused {
                    status: reqwest::StatusCode::BAD_REQUEST,
                    code: Some("invalid_grant".into()),
                })
                .context(LoginPhase::TokenExchange),
            ),
            (
                "metrics",
                anyhow::Error::new(newt_mcp_client::HttpStatusError::new(
                    401,
                    "Unauthorized",
                    "",
                ))
                .context(LoginPhase::Reconnect),
            ),
            (
                "paging",
                anyhow::anyhow!("secret-bearing detail https://auth.example.test/?code=abc")
                    .context(LoginPhase::Callback),
            ),
            (
                "calendar",
                anyhow::anyhow!("MCP login cancelled").context(LoginPhase::Callback),
            ),
        ];
        let mut targets: Vec<McpServerEntry> = failures
            .iter()
            .map(|(name, _)| crate::auth_command::test_http_entry(name))
            .collect();
        targets.insert(2, crate::auth_command::test_http_entry("drive"));
        let mut lines = Vec::new();
        let outcome = crate::auth_command::login_all(
            &targets,
            |entry| match failures.iter().find(|(name, _)| *name == entry.name) {
                Some((_, error)) => Err(failure_message(error)),
                None => Ok(()),
            },
            &|| false,
            &mut |line| lines.push(line.to_string()),
        );
        assert!(outcome.is_err());
        assert_eq!(
            lines,
            [
                "  ✗  wiki  discovery and client registration: the issuer does not send the RFC \
                 9207 `iss` parameter that a pre-registered client on the shared callback needs \
                 · use a client registered with its own callback, or an issuer that supports it",
                "  ✗  tickets  discovery and client registration: OCAP network approval needed \
                 for auth.example.test",
                "  ✓  drive",
                "  ✗  mail  token exchange: the token endpoint refused the code: HTTP 400 · \
                 OAuth error `invalid_grant`",
                "  ✗  metrics  login saved, reconnect: HTTP 401 · login required or credential \
                 rejected · choose Login, or run /mcp login-all",
                // An unknown cause shows no part of its text.
                "  ✗  paging  browser authorization: not classified · `newt auth <server>` in a \
                 shell shows the full error",
                "  ✗  calendar  Cancelled",
                "signed in to 1 of 7 server(s); 6 failed",
            ]
        );
    }

    #[test]
    fn browser_url_refusal_reports_the_typed_cause_without_the_url() {
        use crate::mcp_token::{CredentialInBrowserUrl, LoginPhase};
        let error = anyhow::Error::new(CredentialInBrowserUrl)
            .context("private URL and query")
            .context(LoginPhase::Callback);
        assert_eq!(
            failure_message(&error),
            format!("browser authorization: {CredentialInBrowserUrl}")
        );
    }

    #[test]
    fn callback_bind_failure_names_the_port_and_os_cause_without_error_text() {
        use crate::mcp_token::{CallbackBindFailed, LoginPhase};
        use std::io::{Error, ErrorKind};

        for kind in [ErrorKind::AddrInUse, ErrorKind::PermissionDenied] {
            let os_error = Error::new(kind, "private callback details");
            let error = anyhow::Error::new(os_error)
                .context(CallbackBindFailed::new(8123, kind))
                .context(LoginPhase::Callback);
            assert_eq!(failure_message(&error), format!(
                "browser authorization: could not bind the loopback callback listener (port 8123): {kind}"
            ));
        }
    }

    #[test]
    fn oauth_storage_failure_shows_only_the_typed_io_cause() {
        use std::io::{Error, ErrorKind};
        let error = anyhow::Error::new(Error::new(
            ErrorKind::PermissionDenied,
            "private credential path under untrusted",
        ))
        .context("private context")
        .context(crate::mcp_token::LoginPhase::Save);
        assert_eq!(
            failure_message(&error),
            format!(
                "saving the login: I/O error: {}",
                ErrorKind::PermissionDenied
            )
        );
    }

    /// #3447: the transport quotes the method name, and the panel's check for
    /// a server that exited during `initialize` never matched it.
    #[test]
    fn a_server_that_exits_during_initialize_is_named_3447() {
        let eof = anyhow::anyhow!("server closed the connection during `initialize`")
            .context("MCP server `example-stdio`");
        assert_eq!(
            failure_message(&eof),
            "Server exited during initialization; check its runtime and filesystem grants."
        );
    }

    /// #2914 part (a): a 401 whose refresh was blocked because the token host
    /// is outside the net grant is fixed by an approval, not a login. The
    /// typed host-grant cause wins over the 401 it explains, in the panel
    /// message and in the status that decides "login required".
    #[test]
    fn a_host_grant_cause_wins_over_the_401_it_explains_2914() {
        let blocked_refresh = crate::mcp_token::RefreshRefusal::NetGrantRequired(
            newt_mcp_client::HttpNetGrantRequired {
                host: "auth.example.test".into(),
                private: false,
            },
        )
        .explain(anyhow::Error::new(newt_mcp_client::HttpStatusError::new(
            401,
            "Unauthorized",
            "",
        )));
        assert_eq!(
            failure_message(&blocked_refresh),
            "OCAP network approval needed for auth.example.test"
        );
        assert!(
            !matches!(
                crate::mcp::McpStatus::from_error(&blocked_refresh),
                crate::mcp::McpStatus::Rejected { .. }
            ),
            "a login does not recover a host denial"
        );
    }
}

// Model: gpt-6.2-astra | Harness: Codex | Operator: S Hartsock | Time: 20:10 EST | Date: 2026-12-09
