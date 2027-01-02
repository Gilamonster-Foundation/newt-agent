//! Direct Agent Mesh docking for the active terminal conversation.

use super::Session;
use crate::transcript_pager::escaped_line;
use anyhow::{bail, ensure, Context, Result};
use newt_core::{dock_registry::pubkey_words, ocap_policy::hex_encode, Config};
use newt_identity::{
    dock::{self, DockClient, DockRole, DockSessionInfo, DockTranscript},
    DockError, NewtDockService, PeerEndpoint,
};
use std::path::Path;

pub(super) struct ActiveDock {
    pub(super) conversation: String,
    link: Link,
}

enum Link {
    Server(NewtDockService),
    Client {
        bus: DockClient,
        peer: PeerEndpoint,
        remote: String,
    },
}

fn split(input: &str) -> (&str, &str) {
    input
        .split_once(char::is_whitespace)
        .map_or((input, ""), |(verb, args)| (verb, args.trim_start()))
}

fn select(sessions: &[DockSessionInfo], choice: Option<&str>) -> Result<String> {
    match (sessions, choice) {
        ([], _) => bail!("the server offers no sessions"),
        ([only], None) => Ok(only.id.clone()),
        (_, Some(id)) if sessions.iter().any(|s| s.id == id) => Ok(id.into()),
        _ => {
            for session in sessions {
                println!(
                    "  {}  {}",
                    escaped_line(&session.id),
                    escaped_line(&session.title)
                );
            }
            bail!("choose a listed session with /dock client <key>@<ip>:<port> <id>")
        }
    }
}

fn show_key(role: &str, key: &[u8; 32]) {
    println!("  {role} key: {}", hex_encode(key));
    println!("  {role} words: {}", pubkey_words(key).join(" "));
}

fn show_server(server: &NewtDockService) {
    let port = server.local_port();
    let key = server.agent_pubkey();
    println!("Agent Mesh server · current session only · UDP {port}");
    show_key("server", &key);
    let mut ips = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter(|a| !a.is_loopback())
        .map(|a| a.ip())
        .filter(|ip| {
            !ip.is_unspecified()
                && !matches!(ip, std::net::IpAddr::V6(ip) if ip.is_unicast_link_local())
        })
        .collect::<Vec<_>>();
    ips.sort_unstable();
    ips.dedup();
    if ips.is_empty() {
        println!(
            "  No network address found. Use this machine's reachable IP and UDP port {port}."
        );
    }
    for ip in ips {
        println!(
            "  {}@{}",
            hex_encode(&key),
            std::net::SocketAddr::new(ip, port)
        );
    }
    println!("  Paste a reachable address into Add agent on Android or use /dock client <address> in {title}.", title = newt_core::build_info::agent_title());
    println!("  In a second shell on this host, run `newt dock approve --pubkey <client-key> --label <name>`.");
    println!("  Compare all six words. Add --scope mirror-inject to allow prompts. /dock stop ends sharing.");
    println!("  An approval stays valid for this machine's later shares until `newt dock revoke`.");
}

fn show_transcript(transcript: &DockTranscript, all: bool) {
    let total = transcript.turns.len();
    let start = if all { 0 } else { total.saturating_sub(5) };
    println!(
        "Remote · {} · {total} turns",
        escaped_line(&transcript.title)
    );
    if start != 0 {
        println!("  Showing the last five turns. Use /dock view all for the full transcript.");
    }
    for turn in &transcript.turns[start..] {
        for (speaker, message) in [
            ("user", &turn.user),
            (
                newt_core::build_info::agent_title().as_str(),
                &turn.assistant,
            ),
        ] {
            for line in message.lines() {
                println!("  remote {speaker} > {}", escaped_line(line));
            }
        }
    }
}

impl Session<'_> {
    pub(super) fn dock_status(&self) {
        match self.tools.dock.as_ref().map(|d| &d.link) {
            None => println!("Agent Mesh idle · /dock server [port] or /dock client [key@ip:port]"),
            Some(Link::Server(server)) => show_server(server),
            Some(Link::Client { peer, remote, .. }) => {
                println!(
                    "Agent Mesh client · {} · {}",
                    peer.addr,
                    escaped_line(remote)
                );
                println!("  /dock view [all] · /dock send <prompt> · /dock stop · ordinary input stays local");
            }
        }
    }

    pub(super) fn stop_dock(&mut self) {
        if let Some(active) = self.tools.dock.take() {
            let shared = matches!(active.link, Link::Server(_));
            let closed = match active.link {
                Link::Server(server) => self.env.rt.block_on(server.close()),
                Link::Client { bus, .. } => self.env.rt.block_on(bus.close()),
            };
            if let Err(error) = closed {
                println!(
                    "Agent Mesh close failed: {}",
                    escaped_line(&error.to_string())
                );
            }
            if shared {
                self.drop_shared_prompts(&active.conversation);
            }
            crate::event_receipt::dock_switched("stop");
        }
    }

    /// Whether this terminal is sharing the active conversation right now.
    pub(super) fn shares_active_session(&self) -> bool {
        self.tools.dock.as_ref().is_some_and(|dock| {
            matches!(dock.link, Link::Server(_))
                && dock.conversation == self.history.active_conversation_id
        })
    }

    fn drop_shared_prompts(&self, conversation: &str) {
        let Some(store) = self.history.conversation_store.as_ref() else {
            return;
        };
        match store.reject_shared_prompts(conversation) {
            Ok(0) => {}
            Ok(n) => println!("Agent Mesh dropped {n} queued remote prompt(s)"),
            // They still cannot run: `read_prompt` checks the share again.
            Err(error) => println!(
                "Agent Mesh could not clear queued prompts: {}",
                escaped_line(&error.to_string())
            ),
        }
    }

    fn share_session(&self, root: std::path::PathBuf, args: &str) -> Result<Link> {
        let port = if args.is_empty() {
            0
        } else {
            args.parse::<u16>().context("usage: /dock server [port]")?
        };
        ensure!(
            !self.history.ephemeral_session,
            "sharing requires a saved session"
        );
        let store = self
            .history
            .conversation_store
            .as_ref()
            .context("conversation storage is unavailable")?;
        let id = &self.history.active_conversation_id;
        let (user, agent) = dock::session_identity(&root, DockRole::Host, id)?;
        let persona = self
            .context
            .active_persona
            .as_ref()
            .map(|p| p.name.as_str());
        store.ensure_claimed(id, "Shared session", persona)?;
        // A share that ended in a crash never ran `stop_dock`.
        self.drop_shared_prompts(id);
        let wake = self.tools.mcp.login_waker();
        let server = self.env.rt.block_on(NewtDockService::bind_session(
            &user,
            agent,
            root,
            port,
            id.clone(),
            move || wake.fire(),
        ))?;
        Ok(Link::Server(server))
    }

    pub(super) fn mesh_command(&mut self, command: &str) -> Result<()> {
        let (verb, args) = split(command);
        if verb == "stop" && args.is_empty() {
            self.stop_dock();
            println!("Agent Mesh stopped");
            return Ok(());
        }
        let root = Config::user_config_dir().context("no config directory")?;
        ensure!(
            !dock::disabled(&root),
            "docking disabled, use /dock enable first"
        );
        match verb {
            "server" | "client" => {
                ensure!(
                    self.tools.dock.is_none(),
                    "already active, use /dock status or /dock stop first"
                );
                let id = &self.history.active_conversation_id;
                let link = if verb == "server" {
                    self.share_session(root, args)?
                } else {
                    let Some(client) = self.env.rt.block_on(connect(&root, id, args))? else {
                        return Ok(());
                    };
                    client
                };
                self.tools.dock = Some(Box::new(ActiveDock {
                    conversation: id.clone(),
                    link,
                }));
                crate::event_receipt::dock_switched(verb);
                self.dock_status();
            }
            "view" | "send" => {
                let Some(Link::Client { bus, peer, remote }) =
                    self.tools.dock.as_ref().map(|d| &d.link)
                else {
                    bail!("first connect using /dock client <key>@<ip>:<port>");
                };
                let scope = dock::server_scope(&root, peer)?;
                if verb == "view" {
                    ensure!(matches!(args, "" | "all"), "usage: /dock view [all]");
                    let transcript = self.env.rt.block_on(bus.transcript(*peer, remote))?;
                    show_transcript(&transcript, args == "all");
                } else {
                    ensure!(!args.is_empty(), "usage: /dock send <prompt>");
                    ensure!(
                        scope.allows_inject(),
                        "local approval is read-only, sending requires mirror-inject on both ends"
                    );
                    self.env
                        .rt
                        .block_on(bus.inject(*peer, remote, args))
                        .map_err(|error| match error {
                            DockError::Refused(_) | DockError::NotFound => {
                                anyhow::Error::from(error)
                            }
                            _ => anyhow::Error::from(error)
                                .context("delivery unconfirmed, check /dock view before resending"),
                        })?;
                    crate::event_receipt::dock_switched("send");
                    println!("Prompt queued remotely. Use /dock view to refresh.");
                }
            }
            _ => bail!(
                "try /dock server [port] | client [key@ip:port [id]] | view [all] | \
                 send <prompt> | stop | status | disable | enable"
            ),
        }
        Ok(())
    }
}

async fn connect(root: &Path, id: &str, args: &str) -> Result<Option<Link>> {
    let (user, agent) = dock::session_identity(root, DockRole::Hub, id)?;
    show_key("client", &agent.public_bytes());
    let mut args = args.split_whitespace();
    let Some(endpoint) = args.next() else {
        println!("  In a second shell on each machine, run `newt dock approve --pubkey <peer-key> --label <name>` and compare all six words.");
        println!("  Use --scope mirror-inject on both ends to send. Then /dock client <server-key>@<ip>:<port>.");
        return Ok(None);
    };
    let choice = args.next();
    ensure!(
        args.next().is_none(),
        "usage: /dock client <key>@<ip>:<port> [id]"
    );
    let peer = dock::parse_endpoint(endpoint)?;
    show_key("server", &peer.agent_pubkey);
    dock::server_scope(root, &peer)?;
    let bus = DockClient::bind(&user, agent, 0, root).await?;
    let result: Result<String> = async {
        let sessions = bus.list_sessions(peer).await?;
        let remote = select(&sessions, choice)?;
        dock::server_scope(root, &peer)?;
        show_transcript(&bus.transcript(peer, &remote).await?, false);
        Ok(remote)
    }
    .await;
    match result {
        Ok(remote) => Ok(Some(Link::Client { bus, peer, remote })),
        Err(error) => {
            let _ = bus.close().await;
            Err(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_multi_session_host_requires_an_exact_choice() {
        let session = |id: &str| DockSessionInfo {
            id: id.into(),
            title: "Shared".into(),
            workspace: String::new(),
            turns: 0,
            live: true,
        };
        assert!(select(&[], None).is_err());
        let sessions = [session("a-one"), session("a-two")];
        assert_eq!(select(&sessions[..1], None).unwrap(), "a-one");
        assert!(select(&sessions, None).is_err());
        assert!(select(&sessions, Some("a")).is_err());
        assert_eq!(select(&sessions, Some("a-two")).unwrap(), "a-two");
    }

    #[test]
    fn prompts_keep_interior_spacing_and_are_never_implicit() {
        assert_eq!(
            split("send  first   line\nsecond"),
            ("send", "first   line\nsecond")
        );
        assert_eq!(split("view"), ("view", ""));
        assert_eq!(split("send  "), ("send", ""));
        assert_eq!(split("please help"), ("please", "help"));
    }

    #[test]
    fn remote_output_cannot_control_the_local_terminal() {
        let line = crate::transcript_pager::escaped_line("ok\x1b[2J\n\r\x07");
        assert!(line.starts_with("ok"));
        assert!(!line.chars().any(char::is_control));
    }
}
