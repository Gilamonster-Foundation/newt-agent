//! Working directory, MCP, memory and member commands.
use super::*;

impl Session<'_> {
    pub(super) fn general(&mut self, command: Command<'_>, operator: bool) -> CommandResult {
        let task = command.task;
        #[cfg(not(feature = "flock"))]
        let _ = operator;
        // `/cd [dir]` — move the session working dir (shown in the
        // prompt), confined below the start dir; bare `/cd` returns to
        // the root. Handled here, not in `dispatch_slash`, because it
        // mutates `session_cwd`. This is the ONE navigation command:
        // #1096 retired the bare `cd`/`pwd`/`ls`/`rm`/… verbs, so bare
        // text is now a message to the model (like Claude Code) and
        // `!` runs the shell explicitly (`!pwd`, `!ls`, `!rm x`).
        if let Some(arg) = cd_command(task) {
            run_cd(
                arg,
                &mut self.env.session_cwd,
                self.env.workspace,
                self.ui.color,
                self.ui.verbose,
            );
            println!();
            return Ok(Some(Step::Prompt));
        }
        // `/mcp` — MCP management surface (#1149 + session mute):
        // status table, session on/off (instant catalog filter), and
        // durable enable/disable (config writeback). Handled here
        // because it needs the live `mcp` instance.
        {
            let w = command.body;
            let (c, rest) = w
                .split_once(char::is_whitespace)
                .map_or((w, ""), |(a, b)| (a, b.trim()));
            let (c, rest) = if c == "auth" && rest.is_empty() {
                ("mcp", "auth")
            } else {
                (c, rest)
            };
            if c == "mcp" {
                let (verb, name) = rest
                    .split_once(char::is_whitespace)
                    .map_or((rest, ""), |(a, b)| (a, b.trim()));
                match (verb, name) {
            ("", _) => {
                #[cfg(feature = "rich-tui")]
                if std::io::IsTerminal::is_terminal(&std::io::stdout()) {
                    if manage_mcp!(self,crate::mcp_manager::run) { return Ok(Some(Step::Exit(Exit::Immediate))); }
                    self.ui.surface.save_history();
                    return Ok(Some(Step::Prompt));
                }
                // #2009 PR10a2: one rendering, in
                // `McpState::status_lines`, so the verb
                // and the cockpit's MCP view cannot
                // disagree about whether a server is muted.
                let mut lines = self.tools.mcp
                    .status_lines(|n| {
                        newt_core::Config::mcp_toggle_refusal(n, true)
                    })
                    .into_iter();
                if let Some(first) = lines.next() {
                    print_newt(&first, self.ui.color, self.ui.verbose);
                }
                for line in lines {
                    println!("{line}");
                }
                if !self.tools.mcp.statuses.is_empty() {
                    print_newt(
                        "usage: /mcp [on|off|enable|disable|auth|login-all|cancel|cancel-batch] [name]",
                        self.ui.color,
                        self.ui.verbose,
                    );
                }
            }
            // Session-scoped mute — tools leave the catalog
            // immediately; connection stays for instant /mcp on.
            ("off", "") => {
                let muted = self.tools.mcp.mute_all();
                if muted.is_empty() {
                    print_newt("no connected MCP servers to mute", self.ui.color, self.ui.verbose);
                } else {
                    print_newt(
                        &format!(
                            "muted {} — tools removed from this session (still connected; /mcp on to restore)",
                            muted.join(", ")
                        ),
                        self.ui.color,
                        self.ui.verbose,
                    );
                }
            }
            ("off", n) if !n.is_empty() => {
                if self.tools.mcp.mute(n) {
                    print_newt(
                        &format!(
                            "{n} muted — tools removed from this session (still connected; /mcp on {n})"
                        ),
                        self.ui.color,
                        self.ui.verbose,
                    );
                } else {
                    print_newt(
                        &format!(
                            "no connected MCP server `{n}` — try /mcp for status"
                        ),
                        self.ui.color,
                        self.ui.verbose,
                    );
                }
            }
            ("on", "") => {
                let unmuted = self.tools.mcp.unmute_all();
                if unmuted.is_empty() {
                    print_newt(
                        "no servers were muted by /mcp off — /mcp on <name> gives one model access",
                        self.ui.color,
                        self.ui.verbose,
                    );
                } else {
                    print_newt(
                        &format!(
                            "unmuted {} — tools restored this session",
                            unmuted.join(", ")
                        ),
                        self.ui.color,
                        self.ui.verbose,
                    );
                }
            }
            ("on", n) if !n.is_empty() => {
                if self.tools.mcp.unmute(n) {
                    print_newt(
                        &format!("{n} unmuted — tools restored this session"),
                        self.ui.color,
                        self.ui.verbose,
                    );
                } else {
                    print_newt(
                        &crate::mcp::Mcp::not_connected(
                            n,
                            newt_core::Config::mcp_toggle_refusal(n, true),
                        ),
                        self.ui.color,
                        self.ui.verbose,
                    );
                }
            }
            ("enable", n) | ("disable", n) if !n.is_empty() => {
                let on = verb == "enable";
                if !on {
                    self.tools.mcp.cancel_login(n);
                }
                match newt_core::Config::set_mcp_server_enabled(n, on) {
                    Ok(path) if on => print_newt(
                        &format!(
                            "{n} enabled in {} — choose Reconnect in /settings → MCP, or `/mcp on {n}` if already connected.",
                            path.display()
                        ),
                        self.ui.color,
                        self.ui.verbose,
                    ),
                    Ok(path) => {
                        // Drop the live server immediately (#1149):
                        // its tools vanish from the surface now.
                        self.tools.mcp.drop_server(n);
                        for st in &mut self.tools.mcp.statuses {
                            if st.0 == n {
                                st.1 = crate::mcp::McpStatus::Disabled;
                            }
                        }
                        print_newt(
                            &format!("{n} disabled in {} — tools removed from this session", path.display()),
                            self.ui.color,
                            self.ui.verbose,
                        );
                    }
                    Err(e) => print_newt(&format!("mcp {verb}: {e}"), self.ui.color, self.ui.verbose),
                }
            }
            // #3028: sign in to every server that needs it.
            ("cancel-batch", "") => {
                let summary = self.tools.mcp.stop_auth_batch().unwrap_or_else(|| "No MCP sign-in batch is running.".into());
                print_newt(&summary, self.ui.color, self.ui.verbose);
            }
            ("cancel", n) if !n.is_empty() => {
                let message = if self.tools.mcp.cancel_login(n) {
                    format!("Cancelling sign-in for {n}.")
                } else {
                    format!("No pending sign-in for {n}.")
                };
                print_newt(&message, self.ui.color, self.ui.verbose);
            }
            ("login-all", "") => {
                #[cfg(feature = "rich-tui")]
                {
                    if manage_mcp!(self,crate::mcp_manager::login_all) { return Ok(Some(Step::Exit(Exit::Immediate))); }
                }
                #[cfg(not(feature = "rich-tui"))]
                print_newt(
                    "run `newt auth --all` in a shell to sign in, then relaunch",
                    self.ui.color,
                    self.ui.verbose,
                );
            }
            ("auth", "") => if manage_mcp!(self,crate::mcp_auth::run) { return Ok(Some(Step::Exit(Exit::Immediate))); }
            ("auth", n) if !n.is_empty() => print_newt(
                &format!("run `newt auth {n}` in a shell to (re)authenticate, then relaunch"),
                self.ui.color,
                self.ui.verbose,
            ),
            _ => print_newt(
                "usage: /mcp [on|off|enable|disable|auth|login-all|cancel|cancel-batch] [name]\n  on/off = this session (instant); enable/disable = config (durable)",
                self.ui.color,
                self.ui.verbose,
            ),
        }
                println!();
                return Ok(Some(Step::Prompt));
            }
        }
        // Commands that need direct access to `memory` are handled here
        // before delegating to the generic slash dispatcher.
        if command.body.starts_with("memory") {
            let usage = self.memory.manager.usage();
            if usage.is_empty() {
                print_newt(
                    "No memory usage data available.",
                    self.ui.color,
                    self.ui.verbose,
                );
            } else {
                print_newt("Context window usage:", self.ui.color, self.ui.verbose);
                for (label, cur, max) in &usage {
                    let pct = if *max > 0 { cur * 100 / max } else { 0 };
                    println!("  {label}: {cur}/{max}  ({pct}%)");
                }
            }
            // Anti-thrash visibility (Step 18.6, #247): read-only
            // surfacing of the session compression counters.
            print_newt("Compression:", self.ui.color, self.ui.verbose);
            println!(
                "{}",
                memory_compress_section(&self.memory.compress_state.counters())
            );
            println!();
            return Ok(Some(Step::Prompt));
        }
        // 13e: `/asks` and `/answer` (verified flock asks; the signer
        // is a separate process). Operator-only, behind `flock`.
        #[cfg(feature = "flock")]
        {
            // lines shown before a blocking send go out at once
            let mut printed = false;
            let mut show = |line: &str| {
                if printed {
                    println!("{line}");
                } else {
                    print_newt(line, self.ui.color, self.ui.verbose);
                    printed = true;
                }
                let _ = std::io::Write::flush(&mut std::io::stdout());
            };
            if let Some(lines) =
                crate::flock_ui::command(operator, task, crate::flock_ui::installed(), &mut show)
            {
                let mut it = lines.into_iter();
                if !printed {
                    if let Some(first) = it.next() {
                        print_newt(&first, self.ui.color, self.ui.verbose);
                    }
                }
                for line in it {
                    println!("{line}");
                }
                println!();
                return Ok(Some(Step::Prompt));
            }
        }

        Ok(None)
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:06 EST | Date: 2026-12-27
