//! `/ocap audit`: list what this session has been allowed (session allows and
//! the durable approvals in `approve.toml`) and take back the ones the operator
//! picks. The model and the removal live here; `ocap_audit_panel` only draws
//! and returns the picked row, and chat confirms.

use crate::permissions::PermissionPromptState;
use newt_core::ocap_store::{CapabilityClass, PolicyFile};
use newt_policy::DenialKind;
use std::path::Path;

/// One removable approval.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AuditRow {
    /// A "Session allow": lives only in this process.
    Session { kind: DenialKind, target: String },
    /// An `approve.toml` entry, addressed by its position in the reviewed text.
    Durable {
        class: CapabilityClass,
        index: usize,
        target: String,
        write: bool,
        active: bool,
    },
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
            }
        ) || matches!(
            self,
            Self::Durable {
                class: CapabilityClass::Net,
                ..
            }
        )
    }

    /// What removal cannot take back, said plainly on the row.
    pub(crate) fn note(&self) -> String {
        let mut note = match self {
            Self::Durable { active: false, .. } => "unsigned or invalid: grants nothing; ".into(),
            Self::Durable { .. } if cfg!(windows) => {
                return "durable removal is report-only on Windows".into()
            }
            _ => String::new(),
        };
        note.push_str(if self.is_net() {
            "MCP servers already connected keep this host until restarted"
        } else {
            "removed at once; the next request prompts"
        });
        note
    }
}

/// Session allows first, then every entry of the reviewed `approve.toml` text.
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
    let durable = |class, index, target: &str, write| AuditRow::Durable {
        class,
        index,
        write,
        active: state.approval_is_active(class, target),
        target: target.to_owned(),
    };
    rows.extend(
        file.exec
            .iter()
            .enumerate()
            .map(|(i, e)| durable(CapabilityClass::Exec, i, &e.target, false)),
    );
    rows.extend(
        file.fs
            .iter()
            .enumerate()
            .map(|(i, e)| durable(CapabilityClass::Fs, i, &e.path, e.write)),
    );
    rows.extend(
        file.net
            .iter()
            .enumerate()
            .map(|(i, e)| durable(CapabilityClass::Net, i, &e.host, false)),
    );
    Ok(rows)
}

/// Read `approve.toml` beside `config`; a missing file is an empty store.
pub(crate) fn read_approve(config: Option<&Path>) -> Result<String, String> {
    let Some(config) = config else {
        return Ok(String::new());
    };
    let path = config.with_file_name("ocap").join("approve.toml");
    match std::fs::read_to_string(&path) {
        Ok(text) => Ok(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(format!("cannot read {}: {e}", path.display())),
    }
}

#[cfg(any(test, feature = "rich-tui"))]
/// Remove one approval from disk (durable rows only) and from the live session.
/// `reviewed` is the `approve.toml` text the rows were built from.
pub(crate) fn remove(
    state: &mut PermissionPromptState,
    config: Option<&Path>,
    reviewed: &str,
    row: &AuditRow,
) -> Result<String, String> {
    match row {
        AuditRow::Session { kind, target } => {
            state.revoke_session_allow(*kind, target);
            Ok(format!("Removed session allow: {}", row.label()))
        }
        AuditRow::Durable {
            class,
            index,
            target,
            ..
        } => {
            if let Some(reason) = newt_core::ocap_store_remove::removal_unavailable_reason() {
                return Err(reason.into());
            }
            let config =
                config.ok_or("no trusted configuration: approve.toml cannot be located")?;
            let backup = newt_core::ocap_store_remove::remove_approve_entries(
                config,
                reviewed,
                &[(*class, *index)],
                |_, _| Ok(()),
                newt_core::atomic_fs::sync_parent,
            )
            .map_err(|e| format!("{e:#}"))?;
            state.revoke_durable(*class, target);
            Ok(format!(
                "Removed durable approval: {}; backup: {backup:?}",
                row.label()
            ))
        }
    }
}

/// Plain rows for a pipe or a lean build: nothing is removed here.
pub(crate) fn list_lines(state: &PermissionPromptState, config: Option<&Path>) -> Vec<String> {
    let listed = read_approve(config).and_then(|text| rows(state, &text));
    match listed {
        Err(e) => vec![format!("ocap audit: {e}")],
        Ok(rows) if rows.is_empty() => {
            vec!["No session allows and no approve.toml entries.".into()]
        }
        Ok(rows) => rows
            .iter()
            .map(|r| format!("{}   [{}]", r.label(), r.note()))
            .chain(["Removal needs an interactive terminal.".to_owned()])
            .collect(),
    }
}

#[cfg(feature = "rich-tui")]
fn confirmed(ask: crate::SlashAsk<'_>, row: &AuditRow) -> bool {
    use newt_core::interaction_surface::SurfaceInteraction;
    let interaction = SurfaceInteraction::blocking(newt_core::interaction_form::confirm(
        format!("Remove this approval?\n\n{}\n\n{}", row.label(), row.note()),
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
    config: Option<&Path>,
    ask: crate::SlashAsk<'_>,
    mut open: impl FnMut(u16) -> Option<crate::session_worker::PanelWindow>,
) -> Vec<String> {
    let mut messages = Vec::new();
    let mut panel = crate::ocap_audit_panel::OcapAuditPanel::new(Vec::new());
    loop {
        // Re-read each round: the file the operator confirms is the file shown.
        let reviewed = match read_approve(config) {
            Ok(text) => text,
            Err(e) => return [messages, vec![format!("ocap audit: {e}")]].concat(),
        };
        match rows(state, &reviewed) {
            Ok(rows) => panel.refresh(rows),
            Err(e) => return [messages, vec![format!("ocap audit: {e}")]].concat(),
        }
        let pick =
            crate::ocap_audit_panel::run(&mut panel, open(crate::permissions_panel::height()));
        let row = match pick {
            Ok(Some(row)) => row,
            Ok(None) => return messages,
            Err(e) => return [messages, vec![format!("ocap audit: {e}")]].concat(),
        };
        if !confirmed(ask, &row) {
            continue;
        }
        messages.push(match remove(state, config, &reviewed, &row) {
            Ok(done) => done,
            Err(e) => format!("ocap audit: not removed: {e}"),
        });
    }
}
