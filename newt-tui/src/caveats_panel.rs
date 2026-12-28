//! Session-only project limits. Changes apply between requests (#2960).
use newt_core::{
    project_caveats::{ProjectCaveats, Selection},
    Config,
};
use std::sync::Arc;

#[derive(Default)]
pub(crate) struct SessionCaveats(Option<Selection>);

impl SessionCaveats {
    pub(crate) fn bind(&self, ws: &str, cfg: &Config) -> Option<Arc<ProjectCaveats>> {
        self.0.map(|preset| Arc::new(preset.bind(ws.as_ref(), cfg)))
    }

    /// Bind once for the next turn, its preview or a new durable brief.
    /// Metadata and member authority use the same limits as the catalog.
    pub(crate) fn for_turn(
        &self,
        ws: &str,
        cfg: &Config,
        held: newt_core::Caveats,
    ) -> (newt_core::Caveats, Option<Arc<ProjectCaveats>>) {
        let project = self.bind(ws, cfg);
        let limited = match &project {
            Some(scope) => scope.clamp(held),
            None => held,
        };
        (limited, project)
    }

    pub(crate) fn label(&self, base: Option<String>) -> Option<String> {
        let Some(preset) = self.0 else {
            return base;
        };
        Some(match base {
            Some(s) => format!("{s} · {}", preset.name()),
            None => preset.name().to_owned(),
        })
    }

    pub(crate) fn change(&mut self, tokens: &[&str]) -> Result<(), &'static str> {
        let mut next = self.0;
        match tokens {
            [] => return Ok(()),
            ["session"] => next = None,
            ["review"] => next = Some(Selection::REVIEW),
            ["developer"] => next = Some(Selection::DEVELOPER),
            [key, on @ ("on" | "off")] => {
                next.get_or_insert(Selection::REVIEW)
                    .set(key, *on == "on")?;
            }
            _ => {
                return Err(concat!(
                    "Use /settings caveats session, review, developer ",
                    "or <read|write|check|test|lint|web> on|off."
                ))
            }
        }
        self.0 = next;
        Ok(())
    }

    pub(crate) fn describe(&self, ws: &str, cfg: &Config) -> String {
        let Some(bound) = self.bind(ws, cfg) else {
            return "Using the session permissions. Choose /settings caveats developer or /settings caveats review.".to_owned();
        };
        let choice = bound.selection();
        let toggles = Selection::CONTROLS
            .into_iter()
            .filter(|k| choice.enabled(k))
            .collect::<Vec<_>>()
            .join(", ");
        let phases = bound.phases();
        let id = bound
            .id()
            .map_or_else(|_| "unavailable".to_owned(), |cid| cid.to_string());
        format!(
            "{} · enabled [{}] · configured phases [{}] · applies next turn\nPreset ID {id}",
            choice.name(),
            toggles,
            phases.join(", ")
        )
    }
}

#[cfg(feature = "rich-tui")]
mod picker {
    use super::*;
    use crate::config_panel::{hint_line, render_panel, RowView};
    use crate::list_cursor::ListCursor;
    use crate::panel::{Flow, Key, Screen};

    struct Editor {
        draft: SessionCaveats,
        cursor: ListCursor,
        error: Option<&'static str>,
    }

    impl Editor {
        fn new(current: Option<Selection>) -> Self {
            Self {
                draft: SessionCaveats(current),
                cursor: ListCursor::new(1 + Selection::CONTROLS.len(), 8, 0),
                error: None,
            }
        }

        fn adjust(&mut self, key: Key) {
            self.error = None;
            if self.cursor.at() == 0 {
                self.draft.0 = match (self.draft.0, key == Key::Left) {
                    (None, true) | (Some(Selection::REVIEW), false) => Some(Selection::DEVELOPER),
                    (None, false) | (Some(Selection::DEVELOPER), true) => Some(Selection::REVIEW),
                    _ => None,
                };
                return;
            }
            let control = Selection::CONTROLS[self.cursor.at() - 1];
            let selected = self.draft.0.unwrap_or(Selection::REVIEW);
            let on = match key {
                Key::Left => false,
                Key::Right => true,
                _ => !selected.enabled(control),
            };
            self.error = self
                .draft
                .change(&[control, if on { "on" } else { "off" }])
                .err();
        }
    }

    impl Screen for Editor {
        fn draw_in(&self, frame: crate::panel::Canvas<'_, '_>) {
            let choice = self.draft.0;
            let mut rows = vec![RowView {
                label: "Preset",
                value: choice.map_or("session", Selection::name).to_owned(),
                provenance: "session / review / developer".to_owned(),
                selected: self.cursor.at() == 0,
                editable: true,
            }];
            for (i, name) in Selection::CONTROLS.into_iter().enumerate() {
                let state =
                    choice.map_or("session", |c| if c.enabled(name) { "on" } else { "off" });
                rows.push(RowView {
                    label: name,
                    value: state.to_owned(),
                    selected: self.cursor.at() == i + 1,
                    editable: true,
                    provenance: match name {
                        "read" | "write" => "workspace",
                        "web" => "web_fetch within existing grants",
                        "check" => "project build check",
                        _ => "project lifecycle",
                    }
                    .to_owned(),
                });
            }
            render_panel(
                frame,
                "Caveats for this session",
                &rows,
                hint_line(
                    self.error
                        .unwrap_or("↑↓ select · ←→ change · Enter apply next turn · Esc cancel"),
                ),
                10,
                14,
            );
        }
        fn key(&mut self, key: Key) -> Flow {
            match key {
                Key::Esc | Key::Char('q') | Key::Ctrl('c' | 'd') => return Flow::Close(false),
                Key::Up | Key::Char('k') => self.cursor.step(-1),
                Key::Down | Key::Char('j') => self.cursor.step(1),
                Key::Left | Key::Right | Key::Char(' ') => self.adjust(key),
                Key::Enter => return Flow::Close(true),
                _ => {}
            }
            Flow::Stay
        }
    }

    impl SessionCaveats {
        pub(crate) fn edit(
            &mut self,
            window: Option<crate::session_worker::PanelWindow>,
        ) -> std::io::Result<bool> {
            let mut editor = Editor::new(self.0);
            let apply =
                crate::panel::drive(&mut editor, crate::tools_panel::height(), window.as_ref())?;
            if apply {
                self.0 = editor.draft.0;
            }
            Ok(apply)
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        /// #2960. Edits stay private until Enter and cancel never writes.
        #[test]
        fn draft_is_distinct_from_the_active_preset() {
            let active = SessionCaveats::default();
            let mut p = Editor::new(active.0);
            p.key(Key::Right);
            assert_eq!(p.draft.0, Some(Selection::REVIEW));
            p.key(Key::Right);
            assert_eq!(p.draft.0, Some(Selection::DEVELOPER));
            p.key(Key::Down);
            p.key(Key::Down);
            p.key(Key::Char(' '));
            assert_eq!(p.draft.0, Some(Selection::REVIEW));
            assert_eq!(p.key(Key::Esc), Flow::Close(false));
            assert_eq!(active.0, None);
            assert_eq!(Editor::new(p.draft.0).key(Key::Enter), Flow::Close(true));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    /// #2960. Previews, durable member capture and the next turn used
    /// different read and write limits despite showing the same tool names.
    #[test]
    fn project_preset_scopes_each_snapshot_without_changing_previous_turns() {
        use newt_core::{Caveats, Scope};
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let workspace = root.to_str().unwrap();
        let cfg: Config = toml::from_str("[lifecycle]\ncheck='cargo check'\n").unwrap();
        let mut session = SessionCaveats::default();
        session.change(&["developer"]).unwrap();
        let (before, first) = session.for_turn(workspace, &cfg, Caveats::top());
        let first = first.unwrap();
        let workspace_only = Scope::only([workspace.to_owned()]);
        assert_eq!(before.fs_read, workspace_only);
        assert_eq!(before.fs_write, workspace_only);
        assert_eq!(before.exec, Scope::none());
        assert_eq!(before.net, Scope::none());
        session.change(&["read", "off"]).unwrap();
        let (next, second) = session.for_turn(workspace, &cfg, Caveats::top());
        let second = second.unwrap();
        assert_eq!(next.fs_read, Scope::none());
        assert_eq!(next.fs_write, Scope::none());
        assert!(second.phases().is_empty());
        assert!(first.phases().contains(&"check"));
        assert_ne!(first.id().unwrap(), second.id().unwrap());
        session.change(&["session"]).unwrap();
        let (restored, preset) = session.for_turn(workspace, &cfg, before.clone());
        assert_eq!(restored, before);
        assert!(preset.is_none());
    }

    #[test]
    fn bad_caveat_changes_preserve_the_prior_choice() {
        let mut p = SessionCaveats::default();
        assert!(p.change(&["bogus", "on"]).is_err());
        assert_eq!(p.0, None);
        p.change(&["review"]).unwrap();
        assert!(p.change(&["lint", "on"]).is_err());
        assert_eq!(p.0, Some(Selection::REVIEW));
        assert_eq!(
            p.label(Some("read-only".into())).as_deref(),
            Some("read-only · review")
        );
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 23:42 EST | Date: 2026-12-27
