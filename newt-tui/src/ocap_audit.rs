//! `/ocap audit`: list what this session has been allowed (session allows,
//! grants saved with `/permissions save` and the durable approvals in force
//! from `approve.toml`) and take back the ones
//! the operator picks. The model and the removal live here; `ocap_audit_panel`
//! only draws and returns the picked row, and chat confirms.

use crate::permissions::PermissionPromptState;
use newt_core::ocap_store::{CapabilityClass, PolicyFile};
use newt_policy::DenialKind;

/// One removable approval.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AuditRow {
    /// A "Session allow": lives only in this process.
    Session { kind: DenialKind, target: String },
    /// A grant `/permissions save` stored for this workspace. `active` says it
    /// is in force in this session.
    Saved {
        kind: DenialKind,
        target: String,
        active: bool,
    },
    /// An approval from `approve.toml`. `index` is its position in the
    /// reviewed text, or `None` for an entry still live in this session that
    /// the file no longer holds (`unread`: the file could not be read, so it
    /// may still hold it). `active` says a verified live entry matches.
    Durable {
        class: CapabilityClass,
        index: Option<usize>,
        target: String,
        write: bool,
        sig: Option<String>,
        active: bool,
        unread: bool,
        /// A verified path was absent when the operator was shown this row.
        missing: bool,
        /// In force only because the last reload carried it over: that reload
        /// did not verify the entry (a snapshot; nothing re-checks it here).
        unverified: bool,
    },
}

/// What the session is running and cannot narrow: a stdio MCP server or a
/// `/flock` member holds the authority it was started with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Holders {
    mcp_stdio: bool,
    flock: bool,
}

pub(crate) fn holders(mcp_stdio: bool, flock_members: bool) -> Option<Holders> {
    (mcp_stdio || flock_members).then_some(Holders {
        mcp_stdio,
        flock: flock_members,
    })
}

impl Holders {
    /// What keeps a row's authority. A net row names the member only: its
    /// standing text already covers MCP servers.
    fn text(self, net: bool) -> Option<String> {
        let (who, how) = match (self.mcp_stdio && !net, self.flock) {
            (false, false) => return None,
            (true, false) => ("a running stdio MCP server keeps", "Reconnect in /mcp"),
            (false, true) => (
                "a running /flock member keeps",
                "stop it with /flock stop <name>",
            ),
            (true, true) => (
                "a running stdio MCP server and /flock member keep",
                "Reconnect in /mcp or stop it with /flock stop <name>",
            ),
        };
        Some(format!(
            "{who} the authority it started with ({how} to drop it)"
        ))
    }
}

const NET_STANDING: &str = "MCP servers already connected keep this host until restarted";

impl AuditRow {
    #[cfg(any(feature = "rich-tui", all(test, unix)))]
    pub(crate) fn missing_write(&self) -> bool {
        matches!(
            self,
            Self::Durable {
                missing: true,
                write: true,
                ..
            }
        )
    }

    pub(crate) fn label(&self) -> String {
        match self {
            Self::Session { kind, target } => format!("session  {:<8} {target}", kind.as_str()),
            Self::Saved { kind, target, .. } => format!("saved    {:<8} {target}", kind.as_str()),
            Self::Durable {
                class,
                target,
                write,
                ..
            } => {
                let kind = match class {
                    CapabilityClass::Exec => "exec",
                    CapabilityClass::Fs if *write => "fs rw",
                    CapabilityClass::Fs => "fs ro",
                    CapabilityClass::Net => "net",
                };
                format!("durable  {kind:<8} {target}")
            }
        }
    }

    fn is_net(&self) -> bool {
        matches!(
            self,
            Self::Session {
                kind: DenialKind::Net,
                ..
            } | Self::Saved {
                kind: DenialKind::Net,
                ..
            } | Self::Durable {
                class: CapabilityClass::Net,
                ..
            }
        )
    }

    /// What stays in force after a removal, said on the row and on the result
    /// line: a net row always names the MCP servers; any row names the running
    /// children that hold its authority.
    fn keeps(&self, holders: Option<&Holders>) -> Option<String> {
        let held = holders.and_then(|h| h.text(self.is_net()));
        match (self.is_net(), held) {
            (true, Some(held)) => Some(format!("{NET_STANDING}; {held}")),
            (true, None) => Some(NET_STANDING.to_owned()),
            (false, held) => held,
        }
    }

    /// What removal cannot take back, said plainly on the row.
    pub(crate) fn note(&self, holders: Option<&Holders>) -> String {
        let mut note = match self {
            Self::Durable { index: Some(_), .. } if cfg!(windows) => {
                return "durable removal is report-only on Windows".into()
            }
            Self::Durable {
                index: None,
                unread: true,
                ..
            } => "approve.toml could not be read; removing it narrows this session only; ".into(),
            Self::Durable { index: None, .. } => {
                "not in approve.toml any more; removing it narrows this session only; ".into()
            }
            Self::Durable {
                unverified: true, ..
            } => "kept from before the last reload, which did not verify it; ".into(),
            Self::Durable { active: false, .. } | Self::Saved { active: false, .. } => {
                "inactive: grants nothing in this session; ".into()
            }
            Self::Durable { missing: true, .. } => {
                "Saved path missing. Keep this approval if the drive is offline. ".into()
            }
            _ => String::new(),
        };
        if !self.is_net() {
            note.push_str(if matches!(self, Self::Durable { missing: true, .. }) {
                "Removal takes effect immediately."
            } else {
                "removed at once"
            });
        }
        if let Some(keeps) = self.keeps(holders) {
            if !self.is_net() {
                note.push_str("; ");
            }
            note.push_str(&keeps);
        }
        note
    }

    /// The grants this row stands for.
    #[cfg(any(test, feature = "rich-tui"))]
    fn grants(&self) -> Vec<(DenialKind, String)> {
        match self {
            Self::Session { kind, target } | Self::Saved { kind, target, .. } => {
                vec![(*kind, target.clone())]
            }
            Self::Durable {
                class,
                target,
                write,
                ..
            } => crate::permissions::revoke_kinds(*class, *write)
                .iter()
                .map(|k| (*k, target.clone()))
                .collect(),
        }
    }
}

/// Session allows first, then saved grants, then every durable approval: the entries of the
/// reviewed `approve.toml` text, each matched against the live policy, then
/// live entries the file no longer holds.
pub(crate) fn rows(
    state: &PermissionPromptState,
    approve_text: &str,
) -> Result<Vec<AuditRow>, String> {
    let mut rows: Vec<AuditRow> = state
        .session_allows()
        .into_iter()
        .map(|(kind, target)| AuditRow::Session { kind, target })
        .collect();
    rows.extend(state.saved_grants.iter().map(|grant| AuditRow::Saved {
        kind: grant.0,
        target: grant.1.clone(),
        active: state.durable_grants.contains(grant),
    }));
    let file = PolicyFile::parse(approve_text)?;
    let mut live = state.live_approvals();
    // Paired on the signature too: an unsigned or stale-key twin of a verified
    // entry is not the entry in force.
    let carried = &state.carried_approvals;
    let mut durable = |class, index, target: &str, write, sig: &Option<String>| {
        let key = (class, target.to_owned(), write, sig.clone());
        let unverified = carried.contains(&key);
        let active = live
            .iter()
            .position(|l| *l == key)
            .map(|at| live.remove(at));
        AuditRow::Durable {
            class,
            index: Some(index),
            write,
            sig: sig.clone(),
            active: active.is_some(),
            target: target.to_owned(),
            missing: active.is_some()
                && !unverified
                && class == CapabilityClass::Fs
                && newt_core::ocap_store::missing_fs_target(target),
            unread: false,
            unverified: active.is_some() && unverified,
        }
    };
    let mut listed: Vec<AuditRow> = Vec::new();
    listed.extend(
        file.exec
            .iter()
            .enumerate()
            .map(|(i, e)| durable(CapabilityClass::Exec, i, &e.target, false, &e.sig)),
    );
    listed.extend(
        file.fs
            .iter()
            .enumerate()
            .map(|(i, e)| durable(CapabilityClass::Fs, i, &e.path, e.write, &e.sig)),
    );
    listed.extend(
        file.net
            .iter()
            .enumerate()
            .map(|(i, e)| durable(CapabilityClass::Net, i, &e.host, false, &e.sig)),
    );
    rows.extend(listed);
    rows.extend(
        live.into_iter()
            .map(|(class, target, write, sig)| AuditRow::Durable {
                class,
                index: None,
                target,
                write,
                sig,
                active: true,
                unread: false,
                missing: false,
                unverified: false,
            }),
    );
    Ok(rows)
}

/// Read the `approve.toml` this session loaded its policy from (beside
/// [`PermissionPromptState::ocap_policy_config`]); a missing file is empty.
pub(crate) fn read_approve(state: &PermissionPromptState) -> Result<String, String> {
    let Some(config) = state.ocap_policy_config.as_deref() else {
        return Ok(String::new());
    };
    let path = config.with_file_name("ocap").join("approve.toml");
    match std::fs::read_to_string(&path) {
        Ok(text) => Ok(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(format!("cannot read {}: {e}", path.display())),
    }
}

/// The rows, the text they were built from, and the lines the panel shows
/// above them. An unreadable or malformed file costs only its own rows.
pub(crate) fn listing(state: &PermissionPromptState) -> (Vec<AuditRow>, String, Vec<String>) {
    let mut lines = Vec::new();
    let mut unread = false;
    let text = read_approve(state).unwrap_or_else(|e| {
        lines.push(format!("ocap audit: {e}"));
        unread = true;
        String::new()
    });
    let mut rows = rows(state, &text).unwrap_or_else(|e| {
        lines.push(format!(
            "ocap audit: approve.toml is not valid ({e}); only this session's approvals are listed"
        ));
        unread = true;
        rows(state, "").unwrap_or_default()
    });
    for row in &mut rows {
        if let AuditRow::Durable {
            unread: u,
            index: None,
            ..
        } = row
        {
            *u = unread;
        }
    }
    (rows, text, lines)
}

#[cfg(any(test, feature = "rich-tui"))]
/// Where a removal is recorded: the permission log and the conversation.
pub(crate) struct Journal<'a> {
    pub path: Option<&'a std::path::Path>,
    pub conversation: &'a str,
}

#[cfg(any(test, feature = "rich-tui"))]
/// The running session a removal is judged against: what holds authority it
/// cannot narrow, and the caveats the next turn is minted over.
pub(crate) struct Session<'a> {
    pub holders: Option<Holders>,
    pub base: &'a newt_core::Caveats,
    pub ceiling: Option<&'a newt_core::Caveats>,
    pub saved: SavedStore<'a>,
}

#[cfg(any(test, feature = "rich-tui"))]
/// Where this workspace's saved grants live and the key that signs them.
#[derive(Clone, Copy)]
pub(crate) struct SavedStore<'a> {
    pub config: Option<&'a std::path::Path>,
    pub key: Option<&'a std::path::Path>,
    pub workspace: &'a std::path::Path,
}

#[cfg(any(test, feature = "rich-tui"))]
const WORDING: newt_core::ocap_store_remove::Wording<'static> =
    newt_core::ocap_store_remove::Wording {
        unavailable: "durable removal is report-only on Windows: owner-only backup access is not supported; nothing changed",
        changed: "approve.toml changed during confirmation; nothing removed, review it again",
        backup: "backup could not be durably published; nothing removed",
    };

#[cfg(any(test, feature = "rich-tui"))]
/// Remove one approval from disk (file rows only) and from the live session.
/// `reviewed` is the `approve.toml` text the rows were built from.
pub(crate) fn remove(
    state: &mut PermissionPromptState,
    reviewed: &str,
    row: &AuditRow,
    journal: Option<&Journal<'_>>,
    session: &Session<'_>,
) -> Result<String, String> {
    let (done, scope) = match row {
        AuditRow::Session { kind, target } => {
            state.revoke_session_allow(*kind, target);
            (format!("Removed session allow: {}", row.label()), "session")
        }
        AuditRow::Saved { kind, target, .. } => {
            // The store first: a failed write must leave the session as it was.
            let SavedStore {
                config,
                key,
                workspace,
            } = session.saved;
            let left = crate::permissions::remove_saved_grant(
                config,
                key,
                workspace,
                &(*kind, target.clone()),
            )?;
            state.revoke_saved(*kind, target, left);
            (format!("Removed saved grant: {}", row.label()), "saved")
        }
        AuditRow::Durable {
            class,
            index: None,
            target,
            write,
            sig,
            unread,
            ..
        } => {
            state.revoke_durable(*class, target, *write, sig, true);
            let why = if *unread {
                "approve.toml could not be read"
            } else {
                "not in approve.toml"
            };
            (
                format!("Removed from this session only: {} ({why})", row.label()),
                "durable-session-only",
            )
        }
        AuditRow::Durable {
            class,
            index: Some(index),
            target,
            write,
            sig,
            active,
            missing,
            ..
        } => {
            let config = state
                .ocap_policy_config
                .clone()
                .ok_or("no trusted configuration: approve.toml cannot be located")?;
            let backup = newt_core::ocap_store_remove::remove_approve_entries(
                &config,
                reviewed,
                &[(*class, *index)],
                |_, name| {
                    anyhow::ensure!(
                        !missing || newt_core::ocap_store::missing_fs_target(name),
                        "path is no longer missing or could not be checked; review it again"
                    );
                    Ok(())
                },
                newt_core::atomic_fs::sync_parent,
                &WORDING,
            )
            .map_err(|e| format!("{e:#}"))?;
            state.revoke_durable(*class, target, *write, sig, *active);
            let comments = reviewed.lines().any(|l| l.trim_start().starts_with('#'));
            let kept = if comments {
                "; hand-written comments were not kept (the backup has them)"
            } else {
                ""
            };
            (
                format!(
                    "Removed durable approval: {}; backup: {backup:?}{kept}",
                    row.label()
                ),
                "durable",
            )
        }
    };
    let grants = row.grants();
    let mut unlogged: Vec<String> = grants
        .iter()
        .filter_map(|(kind, target)| record(state, journal, *kind, target, scope))
        .collect();
    unlogged.dedup();
    let mut out = format!("{done}. {}", after(state, &grants, session));
    if let Some(keeps) = row.keeps(session.holders.as_ref()) {
        let mut chars = keeps.chars();
        out.push(' ');
        out.extend(chars.next().into_iter().flat_map(char::to_uppercase));
        out.push_str(chars.as_str());
        out.push('.');
    }
    if let Some(error) = unlogged.first() {
        out.push_str(&format!(" The permission log was not written: {error}."));
    }
    Ok(out)
}

#[cfg(any(test, feature = "rich-tui"))]
/// A `revoke` record beside the original allow, in the permission log. Returns
/// why the log could not be written, so the result line can say so.
fn record(
    state: &mut PermissionPromptState,
    journal: Option<&Journal<'_>>,
    kind: DenialKind,
    target: &str,
    scope: &str,
) -> Option<String> {
    let rec = newt_policy::PermissionRecord::new(
        journal.map_or("", |j| j.conversation),
        "ocap_audit",
        kind,
        target,
        "revoke",
        scope,
    );
    let failed = journal
        .and_then(|j| j.path)
        .and_then(|path| newt_core::permission_journal::append_record(path, rec.clone()).err())
        .map(|e| e.to_string());
    state.decisions.push(rec);
    failed
}

#[cfg(any(test, feature = "rich-tui"))]
/// What is left of the removed grants, kind by kind, by the predicates the
/// next request meets.
fn after(
    state: &PermissionPromptState,
    grants: &[(DenialKind, String)],
    session: &Session<'_>,
) -> String {
    let covered: Vec<(DenialKind, Vec<&str>)> = grants
        .iter()
        .map(|(kind, target)| {
            let by = state.still_covered_by(*kind, target, session.base, session.ceiling);
            (*kind, by)
        })
        .collect();
    let name = |kind: DenialKind| match kind {
        DenialKind::FsRead => "read",
        DenialKind::FsWrite => "write",
        other => other.as_str(),
    };
    let mut out = if covered.iter().all(|(_, by)| by.is_empty()) {
        "No longer pre-approved.".to_owned()
    } else if covered.iter().all(|(_, by)| !by.is_empty()) {
        let mut left: Vec<&str> = covered.iter().flat_map(|(_, by)| by.clone()).collect();
        left.sort_unstable();
        left.dedup();
        format!("Still covered by {}.", left.join(" and "))
    } else {
        let gone: Vec<&str> = covered
            .iter()
            .filter(|(_, by)| by.is_empty())
            .map(|(kind, _)| name(*kind))
            .collect();
        let kept: Vec<String> = covered
            .iter()
            .filter(|(_, by)| !by.is_empty())
            .map(|(kind, by)| format!("{} is still covered by {}", name(*kind), by.join(" and ")))
            .collect();
        format!(
            "{} is no longer pre-approved; {}.",
            gone.join(" and "),
            kept.join("; ")
        )
    };
    if grants.iter().any(|(kind, target)| {
        state
            .saved_grants
            .iter()
            .any(|(k, t)| k == kind && crate::permissions::same_target(*kind, t, target))
    }) {
        out.push_str(" It is also saved with /permissions save and returns at the next start unless you remove its saved row too.");
    }
    out
}

/// Plain rows for a pipe or a lean build: nothing is removed here.
pub(crate) fn list_lines(state: &PermissionPromptState, holders: Option<&Holders>) -> Vec<String> {
    let (rows, _, mut lines) = listing(state);
    if rows.is_empty() {
        lines.push("No session allows, saved grants or approve.toml entries.".into());
        return lines;
    }
    lines.extend(
        rows.iter()
            .map(|r| format!("{}   [{}]", r.label(), r.note(holders))),
    );
    lines.push("Removal needs the rich TUI on an interactive terminal.".into());
    lines
}

#[cfg(feature = "rich-tui")]
fn confirmed(ask: crate::SlashAsk<'_>, row: &AuditRow, holders: Option<&Holders>) -> bool {
    confirm(
        ask,
        format!(
            "Remove this approval?\n\n{}\n\n{}",
            row.label(),
            row.note(holders)
        ),
        "Cancel is the default.",
        "Remove",
        "Cancel (default)",
    )
}

#[cfg(feature = "rich-tui")]
pub(crate) fn offer_review(ask: crate::SlashAsk<'_>, missing: bool) -> bool {
    use newt_core::build_info::name_the_agent;
    if missing {
        confirm(
            ask,
            name_the_agent("{Agent} skipped a write permission for a missing path. Review missing approvals?"),
            &name_the_agent("Keep approvals for paths you plan to reconnect or recreate. {Agent} asks before removal and keeps a backup."),
            "Review",
            "Keep (default)",
        )
    } else {
        confirm(
            ask,
            "The same command was denied twice. Review recent permission decisions?",
            "An approval may still need a retry. Review does not run commands or change permissions.",
            "Review",
            "Dismiss (default)",
        )
    }
}

#[cfg(feature = "rich-tui")]
fn confirm(
    ask: crate::SlashAsk<'_>,
    body: impl Into<String>,
    hint: &str,
    yes: &str,
    no: &str,
) -> bool {
    use newt_core::interaction_surface::SurfaceInteraction;
    let interaction =
        SurfaceInteraction::blocking(newt_core::interaction_form::confirm(body, hint, yes, no))
            .with_default_option(
                newt_interaction::OptionId::new(newt_core::interaction_form::NO)
                    .expect("constant option id"),
            );
    match ask(&interaction) {
        newt_policy::HumanQuestionOutcome::Answer(answer) => {
            newt_core::interaction_form::resolve(&interaction.definition, &answer)
                .is_some_and(|id| id.as_str() == newt_core::interaction_form::YES)
        }
        _ => false,
    }
}

/// The panel loop: pick, confirm, remove, redraw; returns the messages to print.
#[cfg(feature = "rich-tui")]
pub(crate) fn run_panel(
    state: &mut PermissionPromptState,
    journal: &Journal<'_>,
    session: &Session<'_>,
    missing_only: bool,
    ask: crate::SlashAsk<'_>,
    mut open: impl FnMut(u16) -> Option<crate::session_worker::PanelWindow>,
) -> Vec<String> {
    let holders = session.holders;
    let mut messages: Vec<String> = Vec::new();
    let mut panel = crate::ocap_audit_panel::OcapAuditPanel::new(Vec::new(), Vec::new(), holders);
    loop {
        // Re-read each round: the file the operator confirms is the file shown.
        let (mut rows, reviewed, mut lines) = listing(state);
        if missing_only {
            rows.retain(AuditRow::missing_write);
            if rows.is_empty() {
                messages.extend(lines);
                return messages;
            }
            lines.push("Missing write paths · Esc keeps the remaining approvals".into());
        }
        if let Some(last) = messages.last() {
            lines.insert(0, last.clone());
        }
        panel.refresh(rows, lines);
        let pick =
            crate::ocap_audit_panel::run(&mut panel, open(crate::permissions_panel::height()));
        let row = match pick {
            Ok(Some(row)) => row,
            Ok(None) => return messages,
            Err(e) => return [messages, vec![format!("ocap audit: {e}")]].concat(),
        };
        if !confirmed(ask, &row, holders.as_ref()) {
            continue;
        }
        messages.push(
            match remove(state, &reviewed, &row, Some(journal), session) {
                Ok(done) => done,
                Err(e) => format!("ocap audit: not removed: {e}"),
            },
        );
    }
}

/// What `/ocap audit` prints: the panel on a rich interactive terminal, the
/// plain rows anywhere else.
#[cfg(feature = "rich-tui")]
pub(crate) fn lines(
    state: &mut PermissionPromptState,
    journal: &Journal<'_>,
    session: &Session<'_>,
    interactive: bool,
    missing_only: bool,
    ask: crate::SlashAsk<'_>,
    open: impl FnMut(u16) -> Option<crate::session_worker::PanelWindow>,
) -> Vec<String> {
    if interactive && std::io::IsTerminal::is_terminal(&std::io::stdout()) {
        run_panel(state, journal, session, missing_only, ask, open)
    } else {
        list_lines(state, session.holders.as_ref())
    }
}

#[cfg(not(feature = "rich-tui"))]
pub(crate) fn lines(state: &PermissionPromptState, holders: Option<&Holders>) -> Vec<String> {
    list_lines(state, holders)
}
