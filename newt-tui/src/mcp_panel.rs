//! Inspect MCP connections and metadata through the shared modal panel driver.
//! Actions are intents returned to the session; drawing and navigation perform no I/O.

use crate::config_panel::{hint_line, render_panel, RowView};
use crate::list_cursor::ListCursor;
use crate::mcp::{Confinement, McpStatus};
use crate::mcp_manager::ActionKind;
use crate::panel::{Flow, Key, Screen};
use newt_core::mcp::{McpServerEntry, McpSource, TransportKind};
use newt_mcp_client::RemoteTool;

pub(crate) struct ServerView {
    pub entry: McpServerEntry,
    pub source: McpSource,
    pub status: Option<McpStatus>,
    pub auth: String,
    pub last_login: Option<String>,
    pub tools: Vec<RemoteTool>,
    pub muted: bool,
    pub conflict: Option<String>,
}

pub(crate) struct Action {
    pub server: String,
    pub kind: ActionKind,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Servers,
    Server,
    Tools,
    Tool,
}

pub(crate) struct McpPanel {
    servers: Vec<ServerView>,
    server: ListCursor,
    actions: ListCursor,
    tools: Vec<ListCursor>,
    page: Page,
    scroll: ListCursor,
    width: std::cell::Cell<usize>,
    sanitize_names: bool,
    action: Option<Action>,
    pub message: String,
    /// Discovery diagnostics, e.g. a malformed `mcp.toml`, shown above the
    /// list so an unloadable file never reads as one with no servers.
    pub notices: Vec<String>,
}

fn source_label(source: McpSource) -> &'static str {
    match source {
        McpSource::Configuration => "Newt configuration",
        McpSource::UserMcpFile => "Newt MCP file",
        McpSource::ClaudeUser => "Claude user (borrowed)",
        McpSource::ClaudeProject => "Project MCP (borrowed)",
    }
}

fn clean(text: &str) -> String {
    newt_core::tty::width::strip_ansi(text)
        .chars()
        .filter(|c| !c.is_control() || *c == '\n' || *c == '\t')
        .collect()
}

fn effect(tool: &RemoteTool) -> &'static str {
    match tool
        .annotations
        .as_ref()
        .and_then(|a| a.get("readOnlyHint"))
        .and_then(|v| v.as_bool())
    {
        Some(true) => "read hint",
        Some(false) => "write hint",
        None => "unknown",
    }
}

/// Show only the transport origin, never URL userinfo, path, query, or fragment.
fn endpoint(entry: &McpServerEntry) -> String {
    if entry.transport == TransportKind::Stdio {
        return entry
            .command
            .as_deref()
            .and_then(|command| std::path::Path::new(command).file_name())
            .map_or_else(
                || "stdio".into(),
                |name| format!("stdio · {}", name.to_string_lossy()),
            );
    }
    entry
        .url
        .as_deref()
        .and_then(|url| reqwest::Url::parse(url).ok())
        .and_then(|url| {
            url.host_str().map(|host| {
                format!(
                    "{}://{}{}",
                    url.scheme(),
                    host,
                    url.port()
                        .map_or_else(String::new, |port| format!(":{port}"))
                )
            })
        })
        .unwrap_or_else(|| "invalid endpoint".into())
}

fn connection(server: &ServerView) -> String {
    if server.conflict.is_some() {
        return "namespace conflict".into();
    }
    match &server.status {
        Some(McpStatus::Connected { tools, .. }) => format!(
            "connected · {tools} tools{}",
            if server.muted { " · muted" } else { "" }
        ),
        Some(McpStatus::Disabled) => "disabled".into(),
        Some(McpStatus::Rejected { .. }) => {
            format!("login required · {}", crate::mcp::LOGIN_REMEDIATION)
        }
        Some(McpStatus::Skipped {
            operator_stdio_detail,
            ..
        }) => operator_stdio_detail
            .clone()
            .unwrap_or_else(|| "disconnected · reconnect to diagnose".into()),
        None => "not connected".into(),
    }
}

impl McpPanel {
    pub(crate) fn new(mut servers: Vec<ServerView>, sanitize_names: bool) -> Self {
        servers.sort_by_key(|server| server.source);
        let tools = servers
            .iter()
            .map(|server| ListCursor::new(server.tools.len(), 16, 0))
            .collect();
        Self {
            server: ListCursor::new(servers.len(), 16, 0),
            servers,
            tools,
            actions: ListCursor::new(5, 16, 0),
            page: Page::Servers,
            scroll: ListCursor::new(0, 16, 0),
            width: std::cell::Cell::new(76),
            sanitize_names,
            action: None,
            message: String::new(),
            notices: Vec::new(),
        }
    }

    pub(crate) fn take_action(&mut self) -> Option<Action> {
        self.action.take()
    }

    pub(crate) fn focus_server(&mut self, name: &str) -> bool {
        let Some(index) = self
            .servers
            .iter()
            .position(|server| server.entry.name == name)
        else {
            return false;
        };
        self.server = ListCursor::new(self.servers.len(), 16, index);
        true
    }

    /// Rows on a server's page: Tools, then the actions its state allows.
    fn action_count(&self) -> usize {
        match self.servers.get(self.server.at()) {
            Some(server) if server.entry.enabled => 5,
            _ => 2,
        }
    }

    pub(crate) fn refresh(&mut self, servers: Vec<ServerView>) {
        let actions = self.action_count();
        let selected = self
            .servers
            .get(self.server.at())
            .map(|server| (server.entry.name.clone(), server.source));
        let old_tools = self
            .tools
            .iter()
            .map(|cursor| cursor.at())
            .collect::<Vec<_>>();
        self.servers = servers;
        self.servers.sort_by_key(|server| server.source);
        let at = selected
            .and_then(|(name, source)| {
                self.servers
                    .iter()
                    .position(|server| server.entry.name == name && server.source == source)
            })
            .unwrap_or(0);
        self.server = ListCursor::new(self.servers.len(), 16, at);
        self.tools = self
            .servers
            .iter()
            .enumerate()
            .map(|(i, server)| {
                ListCursor::new(
                    server.tools.len(),
                    16,
                    old_tools.get(i).copied().unwrap_or(0),
                )
            })
            .collect();
        // Enable and Disable swap the action list under the cursor.
        if self.action_count() != actions {
            self.actions = ListCursor::new(self.action_count(), 16, 0);
        }
    }

    fn request(&mut self, kind: ActionKind) -> Flow {
        let Some(server) = self.servers.get(self.server.at()) else {
            return Flow::Stay;
        };
        if server.conflict.is_some() {
            return Flow::Stay;
        }
        self.action = Some(Action {
            server: server.entry.name.clone(),
            kind,
        });
        Flow::Close(true)
    }

    fn tool_lines(&self) -> Vec<String> {
        let Some(server) = self.servers.get(self.server.at()) else {
            return vec![];
        };
        let Some(tool) = server.tools.get(self.tools[self.server.at()].at()) else {
            return vec!["No advertised tools".into()];
        };
        let prefix = newt_core::mcp::runtime_server_prefix(&server.entry.name, self.sanitize_names);
        let mut lines = vec![
            format!("Name: {}", tool.name),
            format!("Full name: {prefix}__{}", tool.name),
            format!("Effect: {} (server metadata, not permission)", effect(tool)),
            format!("Description: {}", tool.description),
            "Parameters:".into(),
        ];
        let required = tool.input_schema.get("required").and_then(|v| v.as_array());
        if let Some(properties) = tool
            .input_schema
            .get("properties")
            .and_then(|v| v.as_object())
        {
            for (name, schema) in properties {
                let ty = schema.get("type").map_or_else(
                    || "unspecified".into(),
                    |v| v.as_str().map_or_else(|| v.to_string(), str::to_owned),
                );
                let required =
                    required.is_some_and(|fields| fields.iter().any(|v| v.as_str() == Some(name)));
                lines.push(format!(
                    "{name}: {ty} · {}",
                    if required { "required" } else { "optional" }
                ));
                if let Some(description) = schema.get("description").and_then(|v| v.as_str()) {
                    lines.push(description.into());
                }
            }
        }
        lines.push(format!("Full schema: {}", tool.input_schema));
        lines
            .into_iter()
            .flat_map(|line| {
                clean(&line)
                    .lines()
                    .flat_map(|line| newt_core::tty::wrap_line(line, self.width.get()))
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    fn rows(&self) -> Vec<RowView> {
        let row = |value: String, selected| RowView {
            label: "",
            value: clean(&value),
            provenance: String::new(),
            selected,
            editable: false,
        };
        let notices = self.notices.iter().map(|notice| row(notice.clone(), false));
        let Some(server) = self.servers.get(self.server.at()) else {
            return notices
                .chain([row("No MCP servers discovered".into(), false)])
                .collect();
        };
        match self.page {
            Page::Servers => {
                let mut rows: Vec<_> = notices.collect();
                let mut source = None;
                for (i, server) in self.servers.iter().enumerate() {
                    if source != Some(server.source) {
                        rows.push(row(source_label(server.source).into(), false));
                        source = Some(server.source);
                    }
                    rows.push(row(
                        format!("{} · {}", server.entry.name, connection(server)),
                        i == self.server.at(),
                    ));
                }
                rows
            }
            Page::Server => {
                let ocap = match &server.status {
                    Some(McpStatus::Connected {
                        confinement, net, ..
                    }) => format!(
                        "{}{}",
                        match confinement {
                            Confinement::Confined(kind) => format!("confined ({kind})"),
                            Confinement::Advisory => "advisory".into(),
                            Confinement::Remote => "remote server".into(),
                        },
                        net.note()
                    ),
                    _ => {
                        if newt_core::mcp::admit(&server.entry).is_err() {
                            "configuration not admitted".into()
                        } else {
                            "not established; reconnect checks live grants".into()
                        }
                    }
                };
                let mut rows = vec![
                    row(format!("Server: {}", server.entry.name), false),
                    row(format!("Source: {}", source_label(server.source)), false),
                    row(format!("Connection: {}", connection(server)), false),
                    row(format!("Authentication: {}", server.auth), false),
                    row(format!("OCAP: {ocap}"), false),
                    row(format!("Endpoint: {}", endpoint(&server.entry)), false),
                ];
                if let Some(last_login) = &server.last_login {
                    rows.push(row(format!("Last login: {last_login}"), false));
                }
                if let Some(winner) = &server.conflict {
                    rows.push(row(
                        format!(
                            "Namespace conflict: {winner} wins; edit configuration to resolve."
                        ),
                        false,
                    ));
                } else {
                    let labels: &[&str] = if server.entry.enabled {
                        &[
                            "Tools — inspect metadata",
                            "Login",
                            "Reconnect — fresh connection",
                            "Test — list tools only",
                            "Disable in configuration",
                        ]
                    } else {
                        &["Tools — inspect metadata", "Enable in configuration"]
                    };
                    for (i, label) in labels.iter().enumerate() {
                        rows.push(row((*label).into(), self.actions.at() == i));
                    }
                }
                rows
            }
            Page::Tools => {
                let mut rows = vec![row(
                    format!(
                        "{} · effect hints are server metadata, not permission",
                        server.entry.name
                    ),
                    false,
                )];
                if server.tools.is_empty() {
                    rows.push(row(
                        "No advertised tools; reconnect or test the server.".into(),
                        false,
                    ));
                }
                rows.extend(server.tools.iter().enumerate().map(|(i, tool)| {
                    row(
                        format!("{} · {}", tool.name, effect(tool)),
                        i == self.tools[self.server.at()].at(),
                    )
                }));
                rows
            }
            Page::Tool => self
                .tool_lines()
                .into_iter()
                .enumerate()
                .map(|(i, line)| row(line, i == self.scroll.at()))
                .collect(),
        }
    }
}

impl Screen for McpPanel {
    fn draw(&self, frame: &mut ratatui::Frame) {
        self.width
            .set(usize::from(frame.area().width.saturating_sub(7)).max(1));
        render_panel(
            frame,
            match self.page {
                Page::Servers => "MCP servers",
                Page::Server => "MCP server",
                Page::Tools => "MCP tools",
                Page::Tool => "MCP tool details",
            },
            &self.rows(),
            if self.page == Page::Server && !self.message.is_empty() {
                crate::config_panel::status_line(&format!("Esc back · {}", clean(&self.message)))
            } else {
                hint_line("↑↓ navigate · Enter select · Esc back")
            },
            0,
            0,
        );
    }
    fn key(&mut self, key: Key) -> Flow {
        if matches!(key, Key::Esc | Key::Ctrl('c')) {
            self.page = match self.page {
                Page::Tool => Page::Tools,
                Page::Tools => Page::Server,
                Page::Server => Page::Servers,
                Page::Servers => return Flow::Close(false),
            };
            return Flow::Stay;
        }
        if self.servers.is_empty() {
            return Flow::Stay;
        }
        if key == Key::Enter {
            self.page = match self.page {
                Page::Servers => {
                    self.message.clear();
                    self.actions = ListCursor::new(self.action_count(), 16, 0);
                    Page::Server
                }
                Page::Server => {
                    if self.servers[self.server.at()].conflict.is_some() {
                        return Flow::Stay;
                    }
                    match (
                        self.servers[self.server.at()].entry.enabled,
                        self.actions.at(),
                    ) {
                        (_, 0) => Page::Tools,
                        (true, 1) => return self.request(ActionKind::Login),
                        (true, 2) => return self.request(ActionKind::Reconnect),
                        (true, 3) => return self.request(ActionKind::Test),
                        (true, 4) => return self.request(ActionKind::Disable),
                        (false, 1) => return self.request(ActionKind::Enable),
                        _ => return Flow::Stay,
                    }
                }
                Page::Tools => {
                    self.scroll = ListCursor::new(self.tool_lines().len(), 16, 0);
                    Page::Tool
                }
                Page::Tool => Page::Tool,
            };
        }
        let delta = match key {
            Key::Up | Key::Char('k') => -1,
            Key::Down | Key::Char('j') => 1,
            Key::Ctrl('u') => -15,
            Key::Ctrl('d') => 15,
            _ => 0,
        };
        match self.page {
            Page::Servers => self.server.step(delta),
            Page::Server => self.actions.step(delta),
            Page::Tools => self.tools[self.server.at()].step(delta),
            Page::Tool => {
                self.scroll = ListCursor::new(self.tool_lines().len(), 16, self.scroll.at());
                self.scroll.step(delta);
            }
        }
        Flow::Stay
    }
}

/// One-run choice of which configured HTTP MCP servers should start OAuth.
pub(crate) struct StartupLoginChecklist {
    servers: Vec<McpServerEntry>,
    reasons: Vec<String>,
    selected: Vec<bool>,
    cursor: ListCursor,
    confirmed: bool,
}

impl StartupLoginChecklist {
    pub(crate) fn new(servers: Vec<(McpServerEntry, String)>) -> Self {
        let (servers, reasons): (Vec<_>, Vec<_>) = servers.into_iter().unzip();
        let selected = vec![false; servers.len()];
        let cursor = ListCursor::new(servers.len(), 16, 0);
        Self {
            servers,
            reasons,
            selected,
            cursor,
            confirmed: false,
        }
    }

    pub(crate) fn selected_names(&self) -> Option<Vec<String>> {
        self.confirmed.then(|| {
            self.servers
                .iter()
                .zip(&self.selected)
                .filter(|(_, selected)| **selected)
                .map(|(server, _)| server.name.clone())
                .collect()
        })
    }

    fn rows(&self) -> Vec<RowView> {
        let mut rows = vec![RowView {
            label: "",
            value: "Choose which MCP servers to authenticate before chat starts".into(),
            provenance: String::new(),
            selected: false,
            editable: false,
        }];
        rows.extend(self.servers.iter().enumerate().map(|(i, server)| RowView {
            label: "",
            value: format!(
                "{} {} · {}",
                if self.selected[i] { "☑" } else { "☐" },
                clean(&server.name),
                self.reasons[i]
            ),
            provenance: String::new(),
            selected: self.cursor.at() == i,
            editable: false,
        }));
        rows
    }
}

impl Screen for StartupLoginChecklist {
    fn draw(&self, frame: &mut ratatui::Frame) {
        render_panel(
            frame,
            "MCP login at startup",
            &self.rows(),
            hint_line("↑↓ move · Space/Enter toggle · A all · L log in selected · Esc skip"),
            0,
            0,
        );
    }

    fn key(&mut self, key: Key) -> Flow {
        match key {
            Key::Esc | Key::Ctrl('c') => return Flow::Close(false),
            Key::Char('a' | 'A') => {
                let next = !self.selected.iter().all(|selected| *selected);
                self.selected.fill(next);
                return Flow::Stay;
            }
            Key::Char('l' | 'L') => {
                self.confirmed = true;
                return Flow::Close(true);
            }
            Key::Char(' ') | Key::Enter => {
                if let Some(selected) = self.selected.get_mut(self.cursor.at()) {
                    *selected = !*selected;
                }
                return Flow::Stay;
            }
            Key::Up | Key::Char('k') => self.cursor.step(-1),
            Key::Down | Key::Char('j') => self.cursor.step(1),
            _ => {}
        }
        Flow::Stay
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::{Confinement, McpStatus, NetGate};
    use crate::panel::{Flow, Key, Screen};
    use newt_core::mcp::{McpServerEntry, McpSource};
    use newt_mcp_client::RemoteTool;
    use serde_json::json;

    fn server(name: &str) -> ServerView {
        let entry: McpServerEntry = toml::from_str(&format!(
            "name = '{name}'\ntype = 'http'\nurl = 'https://private-user:private-pass@example.test/mcp?access_token=private-token#private-fragment'\n"
        )).unwrap();
        ServerView {
            entry,
            source: McpSource::Configuration,
            status: Some(McpStatus::Connected {
                tools: 2,
                confinement: Confinement::Remote,
                net: NetGate::Gated(1),
            }),
            auth: "saved login valid".into(),
            last_login: None,
            tools: vec![
                RemoteTool {
                    name: "lookup".into(),
                    description: "Find a document".into(),
                    input_schema: json!({"type":"object", "properties":{"query":{"type":"string"},"limit":{"type":"integer"}}, "required":["query"]}),
                    meta: None,
                    annotations: Some(json!({"readOnlyHint":true})),
                },
                RemoteTool {
                    name: "unknown_operation".into(),
                    description: "No effect metadata provided".into(),
                    input_schema: json!({"type":"object"}),
                    meta: None,
                    annotations: None,
                },
            ],
            muted: false,
            conflict: None,
        }
    }

    fn render(panel: &McpPanel, width: u16, height: u16) -> String {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| panel.draw(frame)).unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .chunks(usize::from(width))
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn management_navigation_preserves_selection_and_never_executes_inspection() {
        let mut panel = McpPanel::new(vec![server("first"), server("second")], true);
        assert_eq!(panel.key(Key::Down), Flow::Stay);
        panel.key(Key::Enter);
        assert!(render(&panel, 90, 25).contains("second"));
        panel.key(Key::Enter); // Tools is the first detail row.
        panel.key(Key::Down);
        panel.key(Key::Enter);
        let text = render(&panel, 90, 25);
        assert!(text.contains("second__unknown_operation"), "{text}");
        assert!(
            text.contains("unknown") && text.contains("metadata"),
            "{text}"
        );
        assert!(panel.take_action().is_none());
        assert_eq!(panel.key(Key::Esc), Flow::Stay); // tool → tools
        panel.key(Key::Enter);
        assert!(render(&panel, 90, 25).contains("second__unknown_operation"));
        panel.key(Key::Esc);
        assert_eq!(panel.key(Key::Esc), Flow::Stay); // tools → server
        assert_eq!(panel.key(Key::Esc), Flow::Stay); // server → list
        panel.key(Key::Enter);
        assert!(render(&panel, 90, 25).contains("second"));
        panel.key(Key::Esc);
        assert_eq!(panel.key(Key::Esc), Flow::Close(false));
        assert!(panel.take_action().is_none());
    }

    #[test]
    fn management_panel_shows_the_stdio_exit_and_last_diagnostic() {
        let mut fixture = server("fixture");
        fixture.entry.transport = newt_core::mcp::TransportKind::Stdio;
        fixture.entry.url = None;
        fixture.status = Some(McpStatus::Skipped {
            reason: "server closed during initialize".into(),
            operator_stdio_detail: Some("exit status 2 · stderr: configuration missing".into()),
            http_status: None,
        });
        let panel = McpPanel::new(vec![fixture], false);
        let text = render(&panel, 100, 27);
        assert!(
            text.contains("fixture")
                && text.contains("exit status 2 · stderr: configuration missing")
        );
    }

    #[test]
    fn startup_login_checklist_returns_only_servers_chosen_for_this_run() {
        let mut checklist = StartupLoginChecklist::new(vec![
            (
                crate::auth_command::test_http_entry("calendar"),
                "fresh login".into(),
            ),
            (
                crate::auth_command::test_http_entry("documents"),
                "fresh login".into(),
            ),
        ]);
        assert_eq!(checklist.selected_names(), None);
        checklist.key(Key::Char(' '));
        checklist.key(Key::Down);
        checklist.key(Key::Enter);
        assert_eq!(checklist.key(Key::Char('l')), Flow::Close(true));
        assert_eq!(
            checklist.selected_names(),
            Some(vec!["calendar".into(), "documents".into()])
        );
    }

    #[test]
    fn startup_login_checklist_escape_skips_and_select_all_can_be_cleared() {
        let mut checklist = StartupLoginChecklist::new(vec![
            (
                crate::auth_command::test_http_entry("calendar"),
                "fresh login".into(),
            ),
            (
                crate::auth_command::test_http_entry("documents"),
                "fresh login".into(),
            ),
        ]);
        checklist.key(Key::Char('a'));
        checklist.key(Key::Char('a'));
        checklist.key(Key::Char('l'));
        assert_eq!(checklist.selected_names(), Some(Vec::new()));

        let mut cancelled = StartupLoginChecklist::new(vec![(
            crate::auth_command::test_http_entry("calendar"),
            "fresh login".into(),
        )]);
        assert_eq!(cancelled.key(Key::Esc), Flow::Close(false));
        assert_eq!(cancelled.selected_names(), None);
    }

    #[test]
    fn login_command_can_focus_a_server_in_the_existing_manager() {
        let mut panel = McpPanel::new(vec![server("first"), server("second")], true);
        assert!(panel.focus_server("second"));
        assert_eq!(panel.server.at(), 1);
        assert!(!panel.focus_server("missing"));
        assert_eq!(panel.server.at(), 1);
    }

    #[test]
    fn manager_offers_durable_enable_and_disable_actions() {
        let mut enabled = McpPanel::new(vec![server("calendar")], true);
        enabled.key(Key::Enter);
        for _ in 0..4 {
            enabled.key(Key::Down);
        }
        assert_eq!(enabled.key(Key::Enter), Flow::Close(true));
        assert_eq!(enabled.take_action().unwrap().kind, ActionKind::Disable);

        let mut disabled_server = server("calendar");
        disabled_server.entry.enabled = false;
        disabled_server.status = Some(McpStatus::Disabled);
        let mut disabled = McpPanel::new(vec![disabled_server], true);
        disabled.key(Key::Enter);
        assert_eq!(disabled.key(Key::Down), Flow::Stay);
        assert_eq!(disabled.key(Key::Enter), Flow::Close(true));
        assert_eq!(disabled.take_action().unwrap().kind, ActionKind::Enable);
    }

    /// After Disable the cursor stayed on row 4 of a two-row list: nothing
    /// was highlighted and Enter did nothing (review of #3595).
    #[test]
    fn a_toggle_puts_the_cursor_back_on_a_row_that_exists() {
        let mut panel = McpPanel::new(vec![server("calendar")], true);
        panel.key(Key::Enter);
        for _ in 0..4 {
            panel.key(Key::Down);
        }
        assert_eq!(panel.key(Key::Enter), Flow::Close(true));
        let mut disabled = server("calendar");
        disabled.entry.enabled = false;
        panel.refresh(vec![disabled]);
        assert_eq!(panel.actions.at(), 0);
        panel.key(Key::Down);
        assert_eq!(panel.key(Key::Enter), Flow::Close(true));
        assert_eq!(panel.take_action().unwrap().kind, ActionKind::Enable);
    }

    #[test]
    fn management_details_redact_endpoints_and_explain_tool_parameters() {
        let mut panel = McpPanel::new(vec![server("documents")], true);
        panel.key(Key::Enter);
        let text = render(&panel, 100, 27);
        assert!(text.contains("example.test"), "{text}");
        for secret in [
            "private-user",
            "private-pass",
            "private-token",
            "private-fragment",
        ] {
            assert!(
                !text.contains(secret),
                "endpoint credentials escaped redaction"
            );
        }
        assert!(
            text.contains("Connection") && text.contains("Authentication") && text.contains("OCAP"),
            "{text}"
        );
        panel.key(Key::Enter);
        panel.key(Key::Enter);
        let text = render(&panel, 100, 27);
        for expected in [
            "documents__lookup",
            "Find a document",
            "query",
            "required",
            "string",
            "limit",
            "integer",
            "metadata",
        ] {
            assert!(text.contains(expected), "missing {expected}: {text}");
        }
        assert!(panel.take_action().is_none());
    }

    #[test]
    fn management_conflicts_have_no_login_reconnect_or_test_actions() {
        let mut shadowed = server("shadowed");
        shadowed.source = McpSource::ClaudeProject;
        shadowed.conflict = Some("higher-precedence server".into());
        let mut panel = McpPanel::new(vec![shadowed], true);
        panel.key(Key::Enter);
        let text = render(&panel, 100, 27);
        assert!(
            text.contains("conflict") && text.contains("higher-precedence server"),
            "{text}"
        );
        for key in [Key::Char('l'), Key::Char('r'), Key::Char('t'), Key::Enter] {
            panel.key(key);
            assert!(panel.take_action().is_none());
        }
    }

    #[test]
    fn management_action_result_stays_visible_in_a_small_terminal() {
        let mut panel = McpPanel::new(vec![server("documents")], true);
        panel.key(Key::Enter);
        panel.message = "Reconnect failed".into();
        let text = render(&panel, 40, 12);
        assert!(
            text.contains("Reconnect failed") && text.contains("Esc"),
            "{text}"
        );
    }

    #[test]
    fn management_panel_fits_small_terminal_and_keeps_back_hint() {
        let panel = McpPanel::new(vec![server("documents")], true);
        for (width, height) in [(80, 17), (40, 12)] {
            let text = render(&panel, width, height);
            assert!(
                text.contains("MCP") && text.contains("documents") && text.contains("Esc"),
                "{text}"
            );
        }
    }

    /// #3028 review: a server skipped because its credential was rejected
    /// says how to recover instead of "reconnect to diagnose".
    #[test]
    fn an_auth_rejected_server_points_at_login_and_login_all_3028() {
        let mut rejected = server("stale");
        rejected.status = Some(McpStatus::from_error(&anyhow::Error::new(
            newt_mcp_client::HttpStatusError::new(401, "Unauthorized", ""),
        )));
        assert!(connection(&rejected).contains("/mcp login-all"));
        let mut timeout = server("slow");
        timeout.status = Some(McpStatus::from_error(&anyhow::anyhow!(
            "connect timeout reaching https://idp.example.test/oauth/authorize"
        )));
        assert_eq!(connection(&timeout), "disconnected · reconnect to diagnose");
    }

    /// #2915 review: a malformed `mcp.toml` is named on the server list, both
    /// when it leaves nothing discovered and above the servers that remain.
    #[test]
    fn discovery_notices_show_on_the_server_list() {
        let notice = "mcp.toml: invalid MCP TOML syntax; its MCP servers were not loaded";
        let mut empty = McpPanel::new(Vec::new(), true);
        empty.notices = vec![notice.into()];
        let text = render(&empty, 100, 12);
        assert!(text.contains("invalid MCP TOML syntax"), "{text}");
        assert!(text.contains("No MCP servers discovered"), "{text}");

        let mut listed = McpPanel::new(vec![server("documents")], true);
        listed.notices = vec![notice.into()];
        let text = render(&listed, 100, 12);
        // Both must be found: `None < Some(_)` would pass with no notice.
        let notice = text.find("invalid MCP TOML syntax").expect(&text);
        assert!(notice < text.find("documents").expect(&text), "{text}");
    }
}

// Model: not exposed by harness | Harness: Codex | Operator: S Hartsock | Time: 10:38 EST | Date: 2026-12-07
