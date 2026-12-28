//! The Rich `/settings` tabs host the session dials, audit, theme and
//! inference screens. Linked sections return to chat for their own workflows.
//!
//! NewtUI owns the draft and cursor. [`Field`] defines the allowed values
//! and `settings_form::apply_and_record` validates and records the changes.
//! Leaving a section with Esc restores the last applied draft. The typed
//! commands and the plain form use those same settings.

use newtui::{
    components::settings_panel::{
        Backend, Choice, Model, Setting, SettingsIntent, SettingsPanel as Dials, SettingsSeed,
    },
    Component, Key,
};

use crate::config_panel::{render_panel, ModelChoice, RowView};
use crate::panel::{Flow, Screen};
use crate::settings_form::{Field, ValueSpace};

/// Tab order, shortcuts and summaries. The bodies borrow their screens in
/// [`settings_shell`] for one call to the shared panel driver.
const SECTIONS: &[(&str, char, &str)] = &[
    ("Session", 's', "dials, editor, reasoning, prompt"),
    (
        "Permissions (OCAP)",
        'p',
        "defaults · session allows · audit",
    ),
    ("Audit", 'a', "settings receipts · does each still verify"),
    ("Backends", 'b', "choose · edit · add · remove"),
    ("Themes", 't', "presets · styles · live preview · save"),
    ("MCP", 'm', "servers · connection · login · tools"),
    // #2567: read-only, so it is hosted (PR10a's rule), appended so the LINK
    // indices above keep their meaning.
    (
        "Inference",
        'i',
        "window · ceiling · thinking · sampling · server launch",
    ),
    ("Workspaces", 'w', "directories · commands · next launch"),
];

/// Index of the Session section in the shell — the one whose outcome
/// `commit()` belongs to.
const SESSION_SECTION: usize = 0;

pub(crate) fn panel_height() -> u16 {
    // Every field, the model dial and backend door, tabs, border and legend.
    u16::try_from(Field::ALL.len() + 2)
        .unwrap_or(8)
        .saturating_add(3 + crate::panel::TAB_ROWS)
        .max(17)
}

/// Field owns the vocabulary and the NewtUI component owns the draft.
fn setting(field: Field, current: String) -> Setting {
    let (name, label) = (field.name(), field.label());
    match field.value_space() {
        ValueSpace::Choice(offers) => Setting::choice(
            name,
            label,
            current,
            offers
                .into_iter()
                .map(|(token, note)| Choice::new(token, note))
                .collect(),
        ),
        ValueSpace::Number { release, min, max } => {
            Setting::number(name, label, current, release, min, max)
        }
        ValueSpace::Text { .. } => {
            let hint = if field == Field::Tools {
                "Enter opens the checklist · /settings tools <all|pi|a,b,c>".to_owned()
            } else if field.shepherd_seat().is_some() {
                format!("Enter picks its backend and model once /settings closes · /settings {name} session|backend=<name> model=<id>")
            } else {
                format!("edit with /settings {name} \"<template>\"")
            };
            Setting::fixed(name, label, current, hint)
        }
    }
}

/// What the panel wants to happen after it closes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Outcome {
    OpenWorkspaces {
        lines: Vec<String>,
        model: Option<String>,
    },
    OpenPermissions {
        lines: Vec<String>,
        model: Option<String>,
    },
    /// Lines to print, and the model the operator dialled to (if any).
    ///
    /// The model pick is REPORTED, not applied. `/model` validates a name
    /// against what the backend actually serves, suggests a near-miss, and
    /// refuses an unserved one — a network round trip the caller already owns.
    /// A panel that applied it would be a second, unvalidated switch.
    Applied {
        lines: Vec<String>,
        model: Option<String>,
    },
    /// Apply these, then open the backend chooser. A model dialled on the way
    /// through is carried too, for the same reason a setting is.
    ///
    /// The pick is NOT applied here. Choosing a backend reroutes the session,
    /// refreshes runtime state and reports from it — the caller's job, and
    /// already written once for `/backends`. A panel that did it again would
    /// be the second place that knows how a session switches backends.
    OpenBackends {
        lines: Vec<String>,
        model: Option<String>,
    },
    OpenMcp {
        lines: Vec<String>,
        model: Option<String>,
    },
    /// Enter on a row that holds a list (`tools`, #2932) or a shepherd
    /// seat's backend and model (#3370). Neither is a dial, so the row cannot
    /// be edited here; it links to its picker instead.
    OpenPicker {
        field: Field,
        lines: Vec<String>,
        model: Option<String>,
    },
}

pub(crate) struct SettingsPanel {
    draft: Dials,
    // Returning to the tabs keeps only edits accepted with Enter.
    applied: Dials,
    walk_to: Option<Field>,
}

impl SettingsPanel {
    pub(crate) fn new(
        backend: Option<String>,
        models: Option<Vec<ModelChoice>>,
        current_model: String,
    ) -> Self {
        let rows = Field::ALL
            .iter()
            .map(|&field| setting(field, field.current()))
            .collect();
        let choices = models.map(|models| {
            models
                .into_iter()
                .map(|model| Choice::new(model.name, model.tag))
                .collect()
        });
        let draft = Dials::new(SettingsSeed::new(
            rows,
            Model::new(current_model, choices),
            Backend::new(backend),
        ));
        Self {
            applied: draft.clone(),
            draft,
            walk_to: None,
        }
    }

    fn picked_model(&self) -> Option<String> {
        self.draft.picked_model()
    }

    fn selected(&self) -> usize {
        self.draft
            .view()
            .rows
            .iter()
            .position(|row| row.selected)
            .expect("settings always has a model and backend")
    }

    fn walk_through(&self) -> bool {
        matches!(
            self.applied.intent(),
            Some(SettingsIntent::OpenBackends { .. })
        )
    }

    fn view_rows(&self) -> Vec<RowView> {
        self.draft
            .view()
            .rows
            .into_iter()
            .enumerate()
            .map(|(i, row)| {
                let label = match Field::ALL.get(i) {
                    Some(field) => field.label(),
                    None if i == Field::ALL.len() => "model",
                    None => "backend",
                };
                debug_assert_eq!(label, row.label);
                let mut provenance = row.note;
                if Field::ALL.get(i) == Some(&Field::Presentation)
                    && row.value == "framed"
                    && !row.selected
                {
                    if !provenance.is_empty() {
                        provenance.push_str(" · ");
                    }
                    provenance.push_str("experimental");
                }
                RowView {
                    label,
                    value: row.value,
                    provenance,
                    selected: row.selected,
                    editable: row.adjustable,
                }
            })
            .collect()
    }

    /// Commit through the same typed form as a direct slash command.
    fn commit(&self) -> Vec<String> {
        self.draft
            .changes()
            .into_iter()
            .map(|change| {
                let field =
                    Field::from_token(&change.key).expect("settings seeded from Field::ALL");
                match crate::settings_form::apply_and_record(field, &change.value, "/settings") {
                    Ok(message) | Err(message) => message,
                }
            })
            .collect()
    }
}

impl Screen for SettingsPanel {
    fn draw_in(&self, frame: crate::panel::Canvas<'_, '_>) {
        let bottom = frame.key_hint(&[
            "↑↓ select · ←→ change · Enter apply · Esc cancel",
            "↑↓ ←→ · Enter apply · Esc cancel",
            "↑↓ ←→ · Enter · Esc",
        ]);
        render_panel(frame, " settings ", &self.view_rows(), bottom, 26, 12);
    }

    fn key(&mut self, key: Key) -> Flow {
        let key = if key == Key::Char('q') { Key::Esc } else { key };
        let flow = self.draft.handle(key);
        match flow {
            Flow::Close(true) => {
                self.walk_to = Field::ALL
                    .get(self.selected())
                    .copied()
                    .filter(|field| *field == Field::Tools || field.shepherd_seat().is_some());
                self.applied = self.draft.clone();
            }
            Flow::Close(false) => self.draft = self.applied.clone(),
            Flow::Stay => {}
        }
        flow
    }
}

/// Look up the visible name and shortcut for this body.
fn section(i: usize, body: crate::shell::Body<'_>) -> crate::shell::Section<'_> {
    let (name, accel, summary) = SECTIONS[i];
    crate::shell::Section {
        name,
        accel,
        summary: summary.to_string(),
        body,
    }
}

fn settings_shell<'a>(
    panel: &'a mut dyn Screen,
    audit: &'a mut dyn Screen,
    theme: &'a mut dyn Screen,
    inference: &'a mut dyn Screen,
    initial_section: Option<char>,
) -> crate::shell::Shell<'a> {
    let mut shell = crate::shell::Shell::new(vec![
        section(0, crate::shell::Body::Screen(panel)),
        section(1, crate::shell::Body::Link),
        section(2, crate::shell::Body::Screen(audit)),
        section(3, crate::shell::Body::Link),
        section(4, crate::shell::Body::Screen(theme)),
        section(5, crate::shell::Body::Link),
        section(6, crate::shell::Body::Screen(inference)),
        section(7, crate::shell::Body::Link),
    ]);
    if let Some(index) = initial_section.and_then(|initial| {
        SECTIONS
            .iter()
            .position(|(_, accelerator, _)| *accelerator == initial.to_ascii_lowercase())
    }) {
        for _ in 0..index {
            shell.key(Key::Down);
        }
    }
    shell
}

/// Return the applied edits and any next workflow to the session.
///
/// # Errors
///
/// The terminal could not be acquired, read, painted or restored.
pub(crate) fn run(
    backend: Option<String>,
    models: Option<Vec<ModelChoice>>,
    current_model: String,
    // The Audit section's rows — the receipts journal, read by the caller
    // because the fs read is the caller's, rendered by `receipt_audit_lines`
    // because the verification belongs with the rendering.
    audit: Vec<String>,
    // The Inference section's rows, resolved by the caller before the panel
    // opens (`inference_panel::gather`): its launch fetch is network I/O.
    inference: Vec<crate::lines_panel::LineRow>,
    initial_section: Option<char>,
    window: Option<crate::session_worker::PanelWindow>,
) -> std::io::Result<Outcome> {
    let mut panel = SettingsPanel::new(backend, models, current_model);
    // The shell borrows these panels. Chat owns live grants, backend changes
    // and the other workflows that need access to session state.
    let mut audit_panel = crate::lines_panel::LinesPanel::new("audit", audit);
    let mut theme_panel = crate::theme_panel::ThemePanel::new();
    let mut inference_panel = crate::lines_panel::LinesPanel::with_columns(
        "inference",
        inference,
        crate::inference_panel::WIDTHS,
    );
    let (applied, linked) = {
        let mut shell = settings_shell(
            &mut panel,
            &mut audit_panel,
            &mut theme_panel,
            &mut inference_panel,
            initial_section,
        );
        crate::panel::drive(&mut shell, panel_height(), window.as_ref())?;
        // **This section's flag, not the shell's.** With a second hosted
        // section the two are no longer the same question: `commit()` below
        // belongs to Session, and asking "did anything apply" would let a
        // future writing section put Session's messages on screen. Correct by
        // construction rather than by Permissions happening never to apply.
        (shell.section_applied(SESSION_SECTION), shell.linked())
    };
    if let Some(linked) = linked {
        let mut lines = panel.commit();
        lines.extend(theme_panel.applied.clone());
        let model = panel.picked_model();
        return Ok(if linked == 7 {
            Outcome::OpenWorkspaces { lines, model }
        } else if linked == 5 {
            Outcome::OpenMcp { lines, model }
        } else if linked == 1 {
            Outcome::OpenPermissions { lines, model }
        } else {
            Outcome::OpenBackends { lines, model }
        });
    }
    if !applied {
        return Ok(Outcome::Applied {
            lines: theme_panel.applied.clone().map_or_else(
                || vec!["settings: cancelled".to_string()],
                |message| vec![message],
            ),
            model: None,
        });
    }
    let mut messages = panel.commit();
    messages.extend(theme_panel.applied);
    let model = panel.picked_model();
    if let Some(field) = panel.walk_to {
        return Ok(Outcome::OpenPicker {
            field,
            lines: messages,
            model,
        });
    }
    if panel.walk_through() {
        // Pending dial changes are applied on the way through, not discarded:
        // the operator asked for both, and dropping half of it because they
        // left by a different door would be a surprise.
        return Ok(Outcome::OpenBackends {
            lines: messages,
            model,
        });
    }
    // An Enter that changed nothing is indistinguishable from Esc, which is
    // `/psyche`'s rule (#1665) for the same reason: a bare `/settings` opens
    // this panel, so browsing must never look like an edit. A model pick
    // counts as a change even though its message comes from the caller that
    // applies it.
    Ok(Outcome::Applied {
        lines: if messages.is_empty() && model.is_none() {
            vec!["settings: cancelled".to_string()]
        } else {
            messages
        },
        model,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use newt_core::test_guard::GlobalSettingsGuard;

    #[test]
    fn management_mcp_is_a_primary_settings_section() {
        assert!(SECTIONS.iter().any(|(name, accelerator, summary)| {
            *name == "MCP"
                && *accelerator == 'm'
                && summary.contains("servers")
                && summary.contains("tools")
        }));
    }

    #[test]
    fn workspaces_link_opens_the_operator_workflow() {
        let _g = GlobalSettingsGuard::acquire();
        assert!(SECTIONS.iter().any(|(name, accelerator, summary)| {
            *name == "Workspaces" && *accelerator == 'w' && summary.contains("next launch")
        }));
        let mut panel = panel();
        let mut audit = crate::lines_panel::LinesPanel::new("audit", Vec::new());
        let mut theme = crate::theme_panel::ThemePanel::new();
        let mut inference = crate::lines_panel::LinesPanel::new("inference", Vec::new());
        let mut shell = settings_shell(
            &mut panel,
            &mut audit,
            &mut theme,
            &mut inference,
            Some('w'),
        );
        assert_eq!(shell.key(Key::Enter), Flow::Close(false));
        assert_eq!(shell.linked(), Some(7));
    }

    fn models(names: &[&str]) -> Option<Vec<ModelChoice>> {
        Some(
            names
                .iter()
                .map(|n| ModelChoice {
                    name: (*n).to_string(),
                    tag: String::new(),
                })
                .collect(),
        )
    }

    fn panel() -> SettingsPanel {
        SettingsPanel::new(
            Some("sol".to_string()),
            models(&["qwen3.5:397b", "nemotron:30b"]),
            "qwen3.5:397b".to_string(),
        )
    }

    #[test]
    fn settings_opens_with_session_controls_below_wrapping_tabs() {
        use ratatui::{backend::TestBackend, Terminal};

        let _g = GlobalSettingsGuard::acquire();
        let mut session = panel();
        let mut audit = crate::lines_panel::LinesPanel::new("audit", Vec::new());
        let mut themes = crate::theme_panel::ThemePanel::new();
        let mut inference = crate::lines_panel::LinesPanel::new("inference", Vec::new());
        let mut shell = settings_shell(&mut session, &mut audit, &mut themes, &mut inference, None);
        let render = |shell: &crate::shell::Shell<'_>, width| {
            let mut term = Terminal::new(TestBackend::new(width, panel_height())).unwrap();
            term.draw(|f| shell.draw(f)).unwrap();
            let buf = term.backend().buffer();
            (0..panel_height())
                .map(|y| (0..width).map(|x| buf[(x, y)].symbol()).collect::<String>())
                .collect::<Vec<_>>()
        };
        for (width, last_row) in [(152, 1), (103, 2), (80, 2), (60, 2), (43, 2)] {
            let rows = render(&shell, width);
            assert!(rows[1].contains("Session") && rows[1].contains("Permissions (OCAP)"));
            assert!(rows[last_row].contains("Workspaces"));
            let tabs = rows[1..=last_row].join(" ");
            let mut rest = tabs.as_str();
            for (name, _, _) in SECTIONS {
                rest = rest
                    .split_once(name)
                    .expect("complete tab in section order")
                    .1;
            }
            let controls = rows[last_row + 1..].join("\n");
            assert!(controls.contains("terminal presentation"));
            assert!(controls.contains("header size"));
            assert!(!controls.contains("Enter apply"));
            assert!(controls.contains("Enter") && controls.contains("Esc"));
        }
        assert_eq!(shell.key(Key::Enter), Flow::Stay);
        let focused = render(&shell, 80);
        assert!(focused[1].contains("Session") && focused[2].contains("Workspaces"));
        assert!(focused.join("\n").contains("Enter apply"));
        assert_eq!(shell.key(Key::Esc), Flow::Stay);
        assert_eq!(shell.key(Key::BackTab), Flow::Stay);
        let narrow = render(&shell, 32);
        assert!(narrow[2].contains("Workspaces"));
        assert!(narrow.join("\n").contains("Esc"));
        assert_eq!(shell.key(Key::Tab), Flow::Stay);
        assert!(render(&shell, 80).join("\n").contains("header size"));
        assert_eq!(shell.key(Key::Esc), Flow::Close(false));
    }

    #[test]
    fn switching_tabs_cannot_commit_a_session_draft_through_a_link() {
        let _g = GlobalSettingsGuard::acquire();
        let mut session = panel();
        let mut audit = crate::lines_panel::LinesPanel::new("audit", Vec::new());
        let mut themes = crate::theme_panel::ThemePanel::new();
        let mut inference = crate::lines_panel::LinesPanel::new("inference", Vec::new());
        let model = model_index(&session);
        let mut shell = settings_shell(&mut session, &mut audit, &mut themes, &mut inference, None);
        assert_eq!(shell.focus_tab(SESSION_SECTION), Flow::Stay);
        for _ in 0..model {
            shell.key(Key::Down);
        }
        shell.key(Key::Right);
        assert_eq!(shell.focus_tab(1), Flow::Close(false));
        assert_eq!(shell.linked(), Some(1));
        drop(shell);
        assert_eq!(session.picked_model(), None);
        assert!(session.commit().is_empty());
    }

    fn model_index(panel: &SettingsPanel) -> usize {
        panel
            .view_rows()
            .iter()
            .position(|r| r.label == "model")
            .unwrap()
    }

    fn model_row(panel: &SettingsPanel) -> RowView {
        panel.view_rows().remove(model_index(panel))
    }

    fn row_of(panel: &SettingsPanel, field: Field) -> RowView {
        panel.view_rows().remove(index_of(panel, field))
    }

    fn index_of(panel: &SettingsPanel, field: Field) -> usize {
        panel
            .view_rows()
            .iter()
            .position(|r| r.label == field.label())
            .unwrap()
    }

    fn door_index(panel: &SettingsPanel) -> usize {
        panel
            .view_rows()
            .iter()
            .position(|r| r.label == "backend")
            .unwrap()
    }

    fn move_to(panel: &mut SettingsPanel, index: usize) {
        let start = panel.selected();
        for _ in 0..start.abs_diff(index) {
            panel.key(if index > start { Key::Down } else { Key::Up });
        }
        assert_eq!(panel.selected(), index);
    }

    /// #3804. Moving focus used to hide the experimental label on Framed.
    #[test]
    fn framed_dial_keeps_its_warning_when_focus_moves() {
        let _g = GlobalSettingsGuard::acquire();
        crate::settings_form::apply_and_record(Field::Presentation, "framed", "/settings").unwrap();
        let mut panel = panel();
        let index = index_of(&panel, Field::Presentation);
        for target in [0, index, 0] {
            move_to(&mut panel, target);
            let row = &panel.view_rows()[index];
            assert_eq!(row.value, "framed");
            assert!(
                row.provenance.contains("experimental"),
                "{}",
                row.provenance
            );
        }
    }

    /// Every host field is offered in declaration order with its live value.
    #[test]
    fn every_field_has_a_row() {
        let _g = GlobalSettingsGuard::acquire();
        let panel = panel();
        assert_eq!(
            panel.view_rows().len() - 2,
            Field::ALL.len(),
            "one row per field, plus the door"
        );
        for (row, field) in panel.view_rows().iter().zip(Field::ALL) {
            assert_eq!(row.label, field.label());
            assert_eq!(row.value, field.current(), "a row opens on the live value");
        }
    }

    /// ↑↓ move and CLAMP — they do not wrap. A wrapping cursor on a six-row
    /// panel puts the operator on `rounds` when they meant to stop at the top.
    #[test]
    fn selection_clamps_at_both_ends() {
        let _g = GlobalSettingsGuard::acquire();
        let mut panel = panel();
        panel.key(Key::Up);
        assert_eq!(panel.selected(), 0, "already at the top");
        for _ in 0..panel.view_rows().len() * 2 {
            panel.key(Key::Down);
        }
        assert_eq!(
            panel.selected(),
            panel.view_rows().len() - 1,
            "stops at the bottom"
        );
    }

    /// ←→ walks a field's OWN vocabulary — the one `settings_form` publishes,
    /// not a list this module keeps.
    #[test]
    fn a_dial_walks_the_forms_vocabulary() {
        let _g = GlobalSettingsGuard::acquire();
        let mut panel = panel();
        let offered: Vec<&str> = match Field::EditMode.value_space() {
            ValueSpace::Choice(offers) => offers.iter().map(|(t, _)| *t).collect(),
            ValueSpace::Number { .. } | ValueSpace::Text { .. } => {
                panic!("edit-mode is a choice")
            }
        };
        // Walk right past the end; every value seen must be an offered one.
        for _ in 0..offered.len() + 2 {
            panel.key(Key::Right);
            let value = &row_of(&panel, Field::EditMode).value;
            assert!(offered.contains(&value.as_str()), "{value} is not offered");
        }
        assert_eq!(
            row_of(&panel, Field::EditMode).value,
            *offered.last().expect("a vocabulary"),
            "stepping past the end clamps rather than wrapping"
        );
    }

    /// The number row steps its range and reaches the release token by
    /// stepping BELOW the floor — one gesture for the whole space.
    #[test]
    fn the_number_row_steps_its_range_and_releases_below_the_floor() {
        let _g = GlobalSettingsGuard::acquire();
        let (min, max, release) = match Field::Rounds.value_space() {
            ValueSpace::Number { min, max, release } => (min, max, release),
            ValueSpace::Choice(_) | ValueSpace::Text { .. } => {
                panic!("the round cap is a number")
            }
        };
        let dial = |initial: usize| {
            Dials::new(SettingsSeed::new(
                vec![setting(Field::Rounds, initial.to_string())],
                Model::new("test", None),
                Backend::new(None::<String>),
            ))
        };
        let mut panel = dial(min);
        panel.handle(Key::Left);
        assert_eq!(
            panel.view().rows[0].value,
            release,
            "below the floor is auto"
        );
        panel.handle(Key::Left);
        assert_eq!(panel.view().rows[0].value, release, "and stays there");
        panel.handle(Key::Right);
        assert_eq!(
            panel.view().rows[0].value,
            min.to_string(),
            "stepping up re-enters at the floor"
        );
        let mut panel = dial(max);
        panel.handle(Key::Right);
        assert_eq!(
            panel.view().rows[0].value,
            max.to_string(),
            "the ceiling clamps"
        );

        // Whatever the dial produces, the form must accept — this panel never
        // submits a value `/settings rounds` could refuse.
        for probe in [release.to_string(), min.to_string(), max.to_string()] {
            assert!(
                Field::Rounds.accepts(&probe).is_some(),
                "the dial produced {probe}, which the form refuses"
            );
        }
    }

    /// **Only changed rows are submitted.** A browse-and-leave visit must be
    /// indistinguishable from never opening the panel — no write, and no
    /// receipt claiming the operator set something to what it already was.
    #[test]
    fn an_untouched_panel_submits_nothing() {
        let _g = GlobalSettingsGuard::acquire();
        let panel = panel();
        assert!(panel.draft.changes().is_empty());
        assert!(panel.commit().is_empty(), "nothing to apply");
    }

    /// A linked settings screen commits the parent's edits when it opens.
    /// Esc in Session used to leave its abandoned draft in that commit.
    #[test]
    fn cancelling_session_discards_only_edits_since_the_last_apply() {
        let _g = GlobalSettingsGuard::acquire();
        let mut panel = panel();
        let opened = panel.view_rows()[0].value.clone();
        panel.key(Key::Right);
        if panel.view_rows()[0].value == opened {
            panel.key(Key::Left);
        }
        let changed = panel.view_rows()[0].value.clone();
        assert_ne!(changed, opened);
        assert_eq!(panel.key(Key::Esc), Flow::Close(false));
        assert_eq!(panel.view_rows()[0].value, opened);
        assert!(panel.commit().is_empty());
        panel.key(Key::Right);
        if panel.view_rows()[0].value == opened {
            panel.key(Key::Left);
        }
        assert_eq!(panel.key(Key::Enter), Flow::Close(true));
        panel.key(Key::Left);
        if panel.view_rows()[0].value == changed {
            panel.key(Key::Right);
        }
        assert_ne!(panel.view_rows()[0].value, changed);
        assert_eq!(panel.key(Key::Esc), Flow::Close(false));
        assert_eq!(panel.view_rows()[0].value, changed);
    }

    /// A tools checklist opens a picker and must not advertise inactive dials.
    #[test]
    fn picker_rows_have_no_fake_arrow_targets() {
        let _g = GlobalSettingsGuard::acquire();
        let panel = panel();
        assert!(!panel.view_rows()[index_of(&panel, Field::Tools)].editable);
    }

    /// A dialled row is dirty, applies through the recorded path, and the
    /// setting actually moves.
    #[test]
    fn a_dialled_row_applies_through_the_form() {
        let _g = GlobalSettingsGuard::acquire();
        let mut panel = panel();
        // Move the edit-mode dial off whatever it opened on.
        let opened = row_of(&panel, Field::EditMode).value.clone();
        while row_of(&panel, Field::EditMode).value == opened {
            {
                let index = index_of(&panel, Field::EditMode);
                move_to(&mut panel, index);
            }
            panel.key(Key::Right);
            if row_of(&panel, Field::EditMode).value == opened {
                panel.key(Key::Left);
                panel.key(Key::Left);
            }
        }
        let dialled = row_of(&panel, Field::EditMode).value.clone();
        assert_ne!(dialled, opened);

        let messages = panel.commit();
        assert_eq!(messages.len(), 1, "only the dirty row: {messages:?}");
        assert!(messages[0].contains(&dialled), "{messages:?}");
        assert_eq!(
            Field::EditMode.current(),
            dialled,
            "the setting moved through the form"
        );
    }

    /// Enter closes as an apply, Esc as a cancel — and the key table says so
    /// without a terminal.
    #[test]
    fn enter_applies_and_escape_cancels() {
        let _g = GlobalSettingsGuard::acquire();
        let mut panel = panel();
        assert_eq!(panel.key(Key::Enter), Flow::Close(true));
        assert_eq!(panel.key(Key::Esc), Flow::Close(false));
        assert_eq!(panel.key(Key::Char('q')), Flow::Close(false));
        assert_eq!(panel.key(Key::Char('x')), Flow::Stay);
        // Ctrl-Q is not `q`. This panel used to discard the control flag
        // entirely, so it cancelled — and Ctrl-Q is flow control on some
        // terminals, which made it a cancel the operator never typed.
        assert_eq!(panel.key(Key::Ctrl('q')), Flow::Stay);
    }

    /// The panel is as tall as it has rows, so a new setting widens it rather
    /// than falling off the bottom.
    #[test]
    fn the_panel_is_sized_by_its_row_count() {
        let _g = GlobalSettingsGuard::acquire();
        let rows = u16::try_from(panel().view_rows().len()).expect("few rows");
        assert_eq!(panel_height(), rows + 3 + crate::panel::TAB_ROWS);
    }

    /// **The door is a row you slide to, and Enter walks through it.**
    ///
    /// The operator's ask in its own words: *"I want to slide to the /backends
    /// as one of the settings I can choose."* So it is the last row, reachable
    /// by ↓, and Enter on it reports `OpenBackends` rather than applying.
    #[test]
    fn the_backend_row_is_a_door_not_a_dial() {
        let _g = GlobalSettingsGuard::acquire();
        let mut panel = panel();
        let door = door_index(&panel);
        assert_eq!(
            door,
            panel.view_rows().len() - 1,
            "the door is the last row"
        );

        // Slide to it.
        while panel.selected() < door {
            panel.key(Key::Down);
        }
        let view = &panel.view_rows()[door];
        assert_eq!(view.value, "sol", "the door shows the current backend");
        assert!(!view.editable, "no `‹ ›` chrome: ←→ does not cycle a door");
        assert!(view.provenance.contains("Enter"), "{:?}", view.provenance);

        // ←→ on a door changes nothing, so a stray arrow cannot silently
        // repoint the backend.
        panel.key(Key::Right);
        panel.key(Key::Left);
        assert_eq!(panel.view_rows()[door].value, "sol");

        assert_eq!(panel.key(Key::Enter), Flow::Close(true));
        assert!(panel.walk_through(), "Enter on the door walks through it");
    }

    /// Enter on a SETTING is an apply, not a walk-through — the flag is set
    /// per keypress, so arriving at Enter from a dial cannot open a panel the
    /// operator did not ask for.
    #[test]
    fn enter_on_a_setting_does_not_open_the_chooser() {
        let _g = GlobalSettingsGuard::acquire();
        let mut panel = panel();
        {
            let index = index_of(&panel, Field::Tenacity);
            move_to(&mut panel, index);
        }
        assert_eq!(panel.key(Key::Enter), Flow::Close(true));
        assert!(!panel.walk_through());
        assert_eq!(panel.walk_to, None);
    }

    /// #2932, #3370: a row that holds a list (`tools`) or a shepherd seat's
    /// backend and model is not a dial — ←→ leave it alone, its provenance
    /// names its picker, and Enter on it links there rather than applying.
    #[test]
    fn a_row_that_holds_a_list_or_a_seat_links_to_its_picker() {
        let _g = GlobalSettingsGuard::acquire();
        for (field, picker) in [
            (Field::Tools, "checklist"),
            (Field::ShepherdCoder, "backend and model"),
            (Field::ShepherdReviewer, "backend and model"),
        ] {
            let mut panel = panel();
            let at = index_of(&panel, field);
            {
                let index = at;
                move_to(&mut panel, index);
            }
            let before = row_of(&panel, field).value.clone();
            panel.key(Key::Right);
            assert_eq!(row_of(&panel, field).value, before, "{field:?}");
            let provenance = panel.view_rows()[at].provenance.clone();
            assert!(provenance.contains(picker), "{field:?}: {provenance:?}");
            assert_eq!(panel.key(Key::Enter), Flow::Close(true));
            assert_eq!(panel.walk_to, Some(field));
            assert!(!panel.walk_through());
        }
    }

    /// Walking through the door still APPLIES what was dialled on the way.
    /// The operator asked for both; dropping half because they left by a
    /// different door would be a surprise.
    #[test]
    fn changes_made_before_the_door_are_applied_on_the_way_through() {
        let _g = GlobalSettingsGuard::acquire();
        let mut panel = panel();
        {
            let index = index_of(&panel, Field::Thinking);
            move_to(&mut panel, index);
        }
        let opened = row_of(&panel, Field::Thinking).value.clone();
        panel.key(Key::Right);
        panel.key(Key::Left);
        panel.key(Key::Right);
        let dialled = row_of(&panel, Field::Thinking).value.clone();
        if dialled == opened {
            // A two-value dial that landed back where it started proves
            // nothing; step it once more.
            panel.key(Key::Left);
        }
        assert_ne!(row_of(&panel, Field::Thinking).value, opened);

        {
            let index = door_index(&panel);
            move_to(&mut panel, index);
        }
        panel.key(Key::Enter);
        assert!(panel.walk_through());
        let applied = panel.commit();
        assert_eq!(applied.len(), 1, "the dialled row applied: {applied:?}");
        assert_eq!(
            Field::Thinking.current(),
            row_of(&panel, Field::Thinking).value,
            "and the setting actually moved"
        );
    }

    /// **←→ picks a model from what the backend actually serves.**
    ///
    /// The ask: *"when picking a model I want to use arrow keys to select the
    /// model."* The list is data the caller resolved before the panel opened —
    /// a fetch in a draw loop would freeze the terminal for as long as the
    /// backend took to answer.
    #[test]
    fn the_model_row_dials_the_served_list() {
        let _g = GlobalSettingsGuard::acquire();
        let mut panel = panel();
        {
            let index = model_index(&panel);
            move_to(&mut panel, index);
        }
        assert_eq!(
            model_row(&panel).value,
            "qwen3.5:397b",
            "opens on the active"
        );
        assert!(panel.picked_model().is_none());
        assert_eq!(panel.picked_model(), None, "nothing picked yet");

        panel.key(Key::Right);
        assert_eq!(model_row(&panel).value, "nemotron:30b");
        assert!(panel.picked_model().is_some());
        assert_eq!(panel.picked_model(), Some("nemotron:30b".to_string()));

        // Clamps rather than wrapping, like every other dial here.
        panel.key(Key::Right);
        assert_eq!(model_row(&panel).value, "nemotron:30b");
        panel.key(Key::Left);
        panel.key(Key::Left);
        assert_eq!(model_row(&panel).value, "qwen3.5:397b");
        assert!(panel.picked_model().is_none(), "back where it started");
        assert_eq!(panel.picked_model(), None, "so nothing is picked");
    }

    /// **The ACTIVE model is always selectable**, even when the served list
    /// omits it — a stale list or a model just unloaded. Without the ghost the
    /// dial would silently reposition on open, and Enter would apply a model
    /// nobody chose. `/psyche`'s spinner makes the same guarantee (#1666).
    #[test]
    fn an_unserved_active_model_is_still_the_opening_position() {
        let _g = GlobalSettingsGuard::acquire();
        let panel = SettingsPanel::new(None, models(&["a", "b"]), "gone-from-the-list".to_string());
        let row = model_row(&panel);
        assert_eq!(row.value, "gone-from-the-list", "opens on the active model");
        assert!(panel.picked_model().is_none(), "and that is not a change");
        assert_eq!(row.provenance, "(not served)", "said out loud, not hidden");
    }

    /// A backend that could not be listed renders the row and REFUSES to dial,
    /// saying why. A row that just ignored the arrows would read as broken.
    #[test]
    fn an_unlistable_backend_shows_the_row_and_will_not_dial() {
        let _g = GlobalSettingsGuard::acquire();
        let mut panel = SettingsPanel::new(Some("sol".into()), None, "qwen3.5:397b".into());
        {
            let index = model_index(&panel);
            move_to(&mut panel, index);
        }
        assert_eq!(model_row(&panel).value, "qwen3.5:397b", "still shown");
        assert!(!model_row(&panel).editable);

        panel.key(Key::Right);
        assert_eq!(model_row(&panel).value, "qwen3.5:397b", "unmoved");
        assert_eq!(panel.picked_model(), None);

        let view = &panel.view_rows()[model_index(&panel)];
        assert!(!view.editable, "no dial chrome on a row that cannot dial");
        assert!(
            view.provenance.contains("could not be listed"),
            "it says why: {:?}",
            view.provenance
        );

        // A single-model backend is the same shape: nothing to choose between.
        let one = SettingsPanel::new(Some("sol".into()), models(&["only"]), "only".into());
        assert!(!model_row(&one).editable);
    }

    /// A model pick is REPORTED, never applied here — `/model` validates the
    /// name against what the backend serves and refuses an unserved one. The
    /// panel carrying that out itself would be a second, unvalidated switch.
    #[test]
    fn the_model_pick_is_reported_not_applied() {
        let _g = GlobalSettingsGuard::acquire();
        let mut panel = panel();
        {
            let index = model_index(&panel);
            move_to(&mut panel, index);
        }
        panel.key(Key::Right);
        // `commit` is the SETTINGS writer; it must not have touched the model.
        assert!(
            panel.commit().is_empty(),
            "a model pick is not a settings write"
        );
        assert_eq!(panel.picked_model(), Some("nemotron:30b".to_string()));
    }

    /// The selected row explains itself, and a changed row says what it was —
    /// the two things the sequential form spent a whole question on.
    #[test]
    fn the_rows_carry_meaning_and_the_previous_value() {
        let _g = GlobalSettingsGuard::acquire();
        let mut panel = panel();
        let selected = &panel.view_rows()[0];
        assert!(
            !selected.provenance.is_empty(),
            "the selected row explains its value"
        );
        // Dial the first row off whatever it opened on. It is process-global
        // state, so it may already sit on the last option, where stepping right
        // clamps and changes nothing; step left from there instead.
        let opened = panel.view_rows()[0].value.clone();
        panel.key(Key::Right);
        if panel.view_rows()[0].value == opened {
            panel.key(Key::Left);
        }
        panel.key(Key::Down);
        let moved_off = &panel.view_rows()[0];
        assert!(
            moved_off.provenance.starts_with("was "),
            "a changed row shows what it was: {:?}",
            moved_off.provenance
        );
    }

    /// **No two sections share an accelerator.**
    ///
    /// The shell opens a section on the first row whose accel matches, so a
    /// duplicate would make one section unreachable by keyboard — and it would
    /// look fine: the index still lists it, the arrow keys still reach it, and
    /// only the shortcut silently opens the wrong row. Four sections is
    /// exactly the size where this is easy to do and hard to notice.
    #[test]
    fn every_section_has_its_own_accelerator() {
        let mut seen = std::collections::BTreeMap::new();
        for (name, accel, _) in SECTIONS {
            let lower = accel.to_ascii_lowercase();
            if let Some(other) = seen.insert(lower, *name) {
                panic!("`{accel}` opens both {other} and {name}");
            }
            assert!(
                name.to_lowercase().starts_with(lower),
                "{name}'s accelerator `{accel}` is not its own first letter — \
                 an operator guesses the first letter before they read a hint"
            );
        }
        assert_eq!(seen.len(), SECTIONS.len());
    }

    /// Every section says what it holds. A row with no summary is a row an
    /// operator has to open to identify.
    #[test]
    fn every_section_carries_a_summary() {
        for (name, _, summary) in SECTIONS {
            assert!(!summary.is_empty(), "{name} has no summary");
            assert!(!name.is_empty());
        }
    }

    /// `SESSION_SECTION` indexes the row whose outcome `commit()` belongs to.
    /// A reorder that moved Session without moving this constant would put
    /// Session's applied flag on another section — and `commit()`'s messages
    /// with it.
    #[test]
    fn the_session_constant_indexes_the_session_row() {
        assert_eq!(SECTIONS[SESSION_SECTION].0, "Session");
    }

    #[test]
    fn permissions_opens_the_caller_owned_workflow_by_arrows_or_shortcut() {
        let _g = GlobalSettingsGuard::acquire();
        for keys in [vec![Key::Down, Key::Enter], vec![Key::Char('p')]] {
            let mut panel = panel();
            let mut audit = crate::lines_panel::LinesPanel::new("audit", Vec::new());
            let mut theme = crate::theme_panel::ThemePanel::new();
            let mut inference = crate::lines_panel::LinesPanel::new("inference", Vec::new());
            let mut shell =
                settings_shell(&mut panel, &mut audit, &mut theme, &mut inference, None);
            let mut flow = Flow::Stay;
            for key in keys {
                flow = shell.key(key);
            }
            assert_eq!(flow, Flow::Close(false));
            assert_eq!(shell.linked(), Some(1));
            assert!(!shell.section_applied(SESSION_SECTION));
        }
    }

    #[test]
    fn returning_from_permissions_or_mcp_keeps_its_parent_selection() {
        let _g = GlobalSettingsGuard::acquire();
        for (shortcut, index) in [('p', 1), ('m', 5)] {
            let mut panel = panel();
            let mut audit = crate::lines_panel::LinesPanel::new("audit", Vec::new());
            let mut theme = crate::theme_panel::ThemePanel::new();
            let mut inference = crate::lines_panel::LinesPanel::new("inference", Vec::new());
            let mut shell = settings_shell(
                &mut panel,
                &mut audit,
                &mut theme,
                &mut inference,
                Some(shortcut),
            );
            assert_eq!(shell.key(Key::Enter), Flow::Close(false));
            assert_eq!(shell.linked(), Some(index));
        }
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 18:30 EST | Date: 2026-12-27
