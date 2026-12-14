//! `/ocap audit`: list what this session has been allowed (session allows and
//! the durable approvals in force from `approve.toml`) and take back the ones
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
    /// An approval from `approve.toml`. `index` is its position in the
    /// reviewed text, or `None` for an entry still live in this session that
    /// the file no longer holds. `active` says a verified live entry matches.
    Durable {
        class: CapabilityClass,
        index: Option<usize>,
        target: String,
        write: bool,
        active: bool,
    },
}

/// What the session is running and cannot narrow, said on every row: a
/// stdio MCP server or a `/flock` member holds the authority it was started with.
pub(crate) fn holders(mcp_stdio: bool, flock_members: bool) -> Option<String> {
    let who = match (mcp_stdio, flock_members) {
        (false, false) => return None,
        (true, false) => "a running stdio MCP server keeps",
        (false, true) => "a running /flock member keeps",
        (true, true) => "a running stdio MCP server and /flock member keep",
    };
    Some(format!(
        "{who} the authority it started with until /mcp reconnect or a member restart"
    ))
}

impl AuditRow {
    pub(crate) fn label(&self) -> String {
        match self {
            Self::Session { kind, target } => format!("session  {:<8} {target}", kind.as_str()),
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
            } | Self::Durable {
                class: CapabilityClass::Net,
                ..
            }
        )
    }

    /// What removal cannot take back, said plainly on the row.
    pub(crate) fn note(&self, holders: Option<&str>) -> String {
        let mut note = match self {
            Self::Durable { index: Some(_), .. } if cfg!(windows) => {
                return "durable removal is report-only on Windows".into()
            }
            Self::Durable { index: None, .. } => {
                "not in approve.toml any more; removing it narrows this session only; ".into()
            }
            Self::Durable { active: false, .. } => {
                "inactive: grants nothing in this session; ".into()
            }
            _ => String::new(),
        };
        note.push_str(if self.is_net() {
            "MCP servers already connected keep this host until restarted"
        } else {
            "removed at once; the next request prompts"
        });
        if let (Some(holders), false) = (holders, self.is_net()) {
            note.push_str("; ");
            note.push_str(holders);
        }
        note
    }

    #[cfg(any(test, feature = "rich-tui"))]
    /// The grants this row stands for.
    fn grants(&self) -> Vec<(DenialKind, String)> {
        match self {
            Self::Session { kind, target } => vec![(*kind, target.clone())],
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

/// Session allows first, then every durable approval: the entries of the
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
    let file = PolicyFile::parse(approve_text)?;
    let mut live = state.live_approvals();
    let mut durable = |class, index, target: &str, write| {
        let key = (class, target.to_owned(), write);
        let active = live
            .iter()
            .position(|l| *l == key)
            .map(|at| live.remove(at));
        AuditRow::Durable {
            class,
            index: Some(index),
            write,
            active: active.is_some(),
            target: target.to_owned(),
        }
    };
    let mut listed: Vec<AuditRow> = Vec::new();
    listed.extend(
        file.exec
            .iter()
            .enumerate()
            .map(|(i, e)| durable(CapabilityClass::Exec, i, &e.target, false)),
    );
    listed.extend(
        file.fs
            .iter()
            .enumerate()
            .map(|(i, e)| durable(CapabilityClass::Fs, i, &e.path, e.write)),
    );
    listed.extend(
        file.net
            .iter()
            .enumerate()
            .map(|(i, e)| durable(CapabilityClass::Net, i, &e.host, false)),
    );
    rows.extend(listed);
    rows.extend(
        live.into_iter()
            .map(|(class, target, write)| AuditRow::Durable {
                class,
                index: None,
                target,
                write,
                active: true,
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
    let text = read_approve(state).unwrap_or_else(|e| {
        lines.push(format!("ocap audit: {e}"));
        String::new()
    });
    let rows = rows(state, &text).unwrap_or_else(|e| {
        lines.push(format!(
            "ocap audit: approve.toml is not valid ({e}); only this session's approvals are listed"
        ));
        rows(state, "").unwrap_or_default()
    });
    let saved = state.saved_in_force();
    if saved > 0 {
        lines.push(format!("{saved} grants saved with /permissions save are in force and cannot be listed here; delete ocap/session-grants.age and restart to revoke them (that drops every workspace's saved grants)"));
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
) -> Result<String, String> {
    let (done, scope) = match row {
        AuditRow::Session { kind, target } => {
            state.revoke_session_allow(*kind, target);
            (format!("Removed session allow: {}", row.label()), "session")
        }
        AuditRow::Durable {
            class,
            index: None,
            target,
            write,
            ..
        } => {
            state.revoke_durable(*class, target, *write, true);
            (
                format!(
                    "Removed from this session only: {} (not in approve.toml)",
                    row.label()
                ),
                "durable-session-only",
            )
        }
        AuditRow::Durable {
            class,
            index: Some(index),
            target,
            write,
            active,
        } => {
            let config = state
                .ocap_policy_config
                .clone()
                .ok_or("no trusted configuration: approve.toml cannot be located")?;
            let backup = newt_core::ocap_store_remove::remove_approve_entries(
                &config,
                reviewed,
                &[(*class, *index)],
                |_, _| Ok(()),
                newt_core::atomic_fs::sync_parent,
                &WORDING,
            )
            .map_err(|e| format!("{e:#}"))?;
            state.revoke_durable(*class, target, *write, *active);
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
    for (kind, target) in &grants {
        record(state, journal, *kind, target, scope);
    }
    Ok(format!("{done}. {}", after(state, &grants)))
}

#[cfg(any(test, feature = "rich-tui"))]
/// A `revoke` record beside the original allow, in the permission log.
fn record(
    state: &mut PermissionPromptState,
    journal: Option<&Journal<'_>>,
    kind: DenialKind,
    target: &str,
    scope: &str,
) {
    let rec = newt_policy::PermissionRecord::new(
        journal.map_or("", |j| j.conversation),
        "ocap_audit",
        kind,
        target,
        "revoke",
        scope,
    );
    if let Some(path) = journal.and_then(|j| j.path) {
        let _ = newt_core::permission_journal::append_record(path, rec.clone());
    }
    state.decisions.push(rec);
}

#[cfg(any(test, feature = "rich-tui"))]
/// What is left of the removed grants, by the gate's own predicates.
fn after(state: &PermissionPromptState, grants: &[(DenialKind, String)]) -> String {
    let mut left: Vec<&str> = grants
        .iter()
        .flat_map(|(kind, target)| state.still_covered_by(*kind, target))
        .collect();
    left.sort_unstable();
    left.dedup();
    let mut out = if left.is_empty() {
        "The next request prompts.".to_owned()
    } else {
        format!(
            "Still covered by {}: the next request will not prompt until that is removed too.",
            left.join(" and ")
        )
    };
    if grants.iter().any(|g| state.saved_grants.contains(g)) {
        out.push_str(" It is also saved with /permissions save and returns at the next start (delete ocap/session-grants.age and restart to drop every workspace's saved grants).");
    }
    out
}

/// Plain rows for a pipe or a lean build: nothing is removed here.
pub(crate) fn list_lines(state: &PermissionPromptState, holders: Option<&str>) -> Vec<String> {
    let (rows, _, mut lines) = listing(state);
    if rows.is_empty() {
        lines.push("No session allows and no approve.toml entries.".into());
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
fn confirmed(ask: crate::SlashAsk<'_>, row: &AuditRow, holders: Option<&str>) -> bool {
    use newt_core::interaction_surface::SurfaceInteraction;
    let interaction = SurfaceInteraction::blocking(newt_core::interaction_form::confirm(
        format!(
            "Remove this approval?\n\n{}\n\n{}",
            row.label(),
            row.note(holders)
        ),
        "Cancel is the default.",
        "Remove",
        "Cancel (default)",
    ))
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
    holders: Option<&str>,
    ask: crate::SlashAsk<'_>,
    mut open: impl FnMut(u16) -> Option<crate::session_worker::PanelWindow>,
) -> Vec<String> {
    let mut messages: Vec<String> = Vec::new();
    let mut panel = crate::ocap_audit_panel::OcapAuditPanel::new(
        Vec::new(),
        Vec::new(),
        holders.map(str::to_owned),
    );
    loop {
        // Re-read each round: the file the operator confirms is the file shown.
        let (rows, reviewed, mut lines) = listing(state);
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
        if !confirmed(ask, &row, holders) {
            continue;
        }
        messages.push(match remove(state, &reviewed, &row, Some(journal)) {
            Ok(done) => done,
            Err(e) => format!("ocap audit: not removed: {e}"),
        });
    }
}

/// What `/ocap audit` prints: the panel on a rich interactive terminal, the
/// plain rows anywhere else.
#[cfg(feature = "rich-tui")]
pub(crate) fn lines(
    state: &mut PermissionPromptState,
    journal: &Journal<'_>,
    holders: Option<&str>,
    interactive: bool,
    ask: crate::SlashAsk<'_>,
    open: impl FnMut(u16) -> Option<crate::session_worker::PanelWindow>,
) -> Vec<String> {
    if interactive && std::io::IsTerminal::is_terminal(&std::io::stdout()) {
        run_panel(state, journal, holders, ask, open)
    } else {
        list_lines(state, holders)
    }
}

#[cfg(not(feature = "rich-tui"))]
pub(crate) fn lines(state: &PermissionPromptState, holders: Option<&str>) -> Vec<String> {
    list_lines(state, holders)
}
