use crate::mcp_auth_state::RowState;
use newt_core::mcp::{McpConflict, McpSource};
use newt_core::{interaction_form, interaction_surface::SurfaceInteraction};
use newt_policy::HumanQuestionOutcome;
use std::cell::LazyCell;
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Pick {
    Server(usize),
    All,
    Close,
    Exit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BatchAnswer {
    Login,
    Skip,
    Stop,
    Exit,
}

fn configuration_file(base: Option<PathBuf>, project: Option<PathBuf>) -> String {
    let path = match (base, project) {
        (Some(base), Some(project)) if base == project => base,
        (Some(path), None) | (None, Some(path)) => path,
        _ => return "the resolved Newt configuration".into(),
    };
    path.display().to_string().escape_debug().to_string()
}

pub(crate) fn pick(
    rows: &[(String, RowState, Option<String>)],
    conflicts: &[McpConflict],
    ask: impl FnMut(&SurfaceInteraction) -> HumanQuestionOutcome,
) -> Pick {
    let config_file = LazyCell::new(|| {
        configuration_file(
            newt_core::Config::base_config_path(),
            newt_core::Config::project_config_path(),
        )
    });
    let mut other_files = BTreeMap::<_, Vec<_>>::new();
    for conflict in conflicts {
        let file = match conflict.source {
            McpSource::Configuration => config_file.as_str(),
            McpSource::UserMcpFile => "mcp.toml",
            McpSource::ClaudeUser => ".claude.json",
            McpSource::ClaudeProject => ".mcp.json",
        };
        let files = other_files.entry(conflict.winner.as_str()).or_default();
        if !files.contains(&file) {
            files.push(file);
        }
    }
    let mut choices: Vec<_> = rows
        .iter()
        .enumerate()
        .map(|(i, (name, state, last))| {
            let mut label = format!("{} · {}", name.escape_debug(), state.label());
            if let Some(message) = last {
                label.push_str(" · ");
                label.push_str(message);
            }
            if let Some(files) = other_files.get(name.as_str()) {
                label.push_str(" · also defined in ");
                label.push_str(&files.join(", "));
            }
            (
                (i + 1).to_string(),
                label,
                state.can_login().then_some(Pick::Server(i)),
            )
        })
        .collect();
    if rows.iter().any(|(_, state, _)| state.needs_login()) {
        choices.push((
            "a".into(),
            "Sign in to all needing it".into(),
            Some(Pick::All),
        ));
    }
    choices.push(("q".into(), "Close".into(), Some(Pick::Close)));
    menu(
        if rows.is_empty() {
            "No MCP servers configured"
        } else {
            "MCP authentication"
        },
        &choices,
        Pick::Close,
        Pick::Exit,
        ask,
    )
}

pub(crate) fn batch_answer(
    name: &str,
    enabled: bool,
    ask: impl FnMut(&SurfaceInteraction) -> HumanQuestionOutcome,
) -> BatchAnswer {
    let action = if enabled {
        "Sign in"
    } else {
        "Sign in and enable"
    };
    menu(
        &format!("{action}: {}?", name.escape_debug()),
        &[
            (
                "s".into(),
                "Skip this server".into(),
                Some(BatchAnswer::Skip),
            ),
            (
                "q".into(),
                "Stop signing in".into(),
                Some(BatchAnswer::Stop),
            ),
            ("y".into(), action.into(), Some(BatchAnswer::Login)),
        ],
        BatchAnswer::Stop,
        BatchAnswer::Exit,
        ask,
    )
}

pub(crate) fn resource_approval(
    title: &str,
    ask: impl FnMut(&SurfaceInteraction) -> HumanQuestionOutcome,
) -> Option<bool> {
    menu(
        title,
        &[
            (
                "n".into(),
                "Keep the current resource".into(),
                Some(Some(false)),
            ),
            (
                "a".into(),
                "Approve this resource and retry".into(),
                Some(Some(true)),
            ),
        ],
        Some(false),
        None,
        ask,
    )
}

fn menu<T: Copy>(
    title: &str,
    choices: &[(String, String, Option<T>)],
    cancel: T,
    exit: T,
    mut ask: impl FnMut(&SurfaceInteraction) -> HumanQuestionOutcome,
) -> T {
    let entries: Vec<_> = choices
        .iter()
        .map(|(key, label, _)| (key.as_str(), label.as_str()))
        .collect();
    let mut definition =
        interaction_form::menu(title, "Select an option and press Enter.", &entries);
    loop {
        match ask(&SurfaceInteraction::blocking(definition.clone())) {
            HumanQuestionOutcome::Answer(answer) => {
                let id = interaction_form::resolve(&definition, answer.trim());
                if let Some((_, _, Some(action))) = choices
                    .iter()
                    .find(|(key, _, _)| id.as_ref().is_some_and(|id| id.as_str() == key))
                {
                    return *action;
                }
                definition.note = Some(
                    if id.is_some() {
                        "This server has no browser sign-in action. Choose another option."
                    } else {
                        "Choose one of the listed options."
                    }
                    .into(),
                );
            }
            HumanQuestionOutcome::ExitRequested => return exit,
            HumanQuestionOutcome::Cancelled
            | HumanQuestionOutcome::InputClosed
            | HumanQuestionOutcome::InputFailed
            | HumanQuestionOutcome::Unavailable => return cancel,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp_auth_state::classify;
    use crate::mcp_token::AuthState;
    #[test]
    fn resource_approval_requires_the_explicit_per_server_choice() {
        let title = "docs · 192.0.2.1 · advertised resource https://192.0.2.2/mcp";
        for (answer, expected) in [
            (HumanQuestionOutcome::Answer("n".into()), Some(false)),
            (HumanQuestionOutcome::Cancelled, Some(false)),
            (HumanQuestionOutcome::InputClosed, Some(false)),
            (HumanQuestionOutcome::ExitRequested, None),
            (HumanQuestionOutcome::Answer("a".into()), Some(true)),
        ] {
            let mut answer = Some(answer);
            let selected = resource_approval(title, |prompt| {
                let text = newt_core::markup::plain::render(&prompt.definition);
                assert!(text.contains(title), "{text}");
                let rich = newt_core::interaction_view::InteractionView::new(prompt);
                assert_eq!(rich.answer_for_selection().as_deref(), Some("n"));
                assert!(
                    text.find("Keep the current resource")
                        < text.find("Approve this resource and retry"),
                    "{text}"
                );
                answer.take().unwrap()
            });
            assert_eq!(selected, expected);
        }
    }
    use newt_core::mcp::TransportKind;

    fn row(name: &str, transport: TransportKind) -> (String, RowState, Option<String>) {
        let mut entry = crate::auth_command::test_http_entry(name);
        entry.url = Some("https://192.0.2.1/mcp".into());
        entry.transport = transport;
        let state = classify(&entry, Some(&AuthState::NeedsFlow), None);
        (name.into(), state, None)
    }

    #[test]
    fn picker_folds_duplicate_and_colliding_sources_onto_the_winner() {
        let rows = [
            row("wiki-api", TransportKind::Http),
            row("mail", TransportKind::Http),
        ];
        let conflict = |name: &str, source, winner: &str| McpConflict {
            name: name.into(),
            source,
            winner: winner.into(),
        };
        let conflicts = [
            conflict("mail", McpSource::UserMcpFile, "mail"),
            conflict("wiki_api", McpSource::ClaudeUser, "wiki-api"),
            conflict("mail", McpSource::UserMcpFile, "mail"),
            conflict("wiki-api", McpSource::ClaudeProject, "wiki-api"),
        ];
        let golden = "MCP authentication\n\
                      Select an option and press Enter.\n\
                      [1] wiki-api · needs sign-in · also defined in .claude.json, .mcp.json\n\
                      [2] mail · needs sign-in · also defined in mcp.toml\n\
                      [a] Sign in to all needing it\n\
                      [q] Close";
        for (input, expected) in [("2", Pick::Server(1)), ("a", Pick::All), ("q", Pick::Close)] {
            assert_eq!(
                pick(&rows, &conflicts, |prompt| {
                    assert_eq!(newt_core::markup::plain::render(&prompt.definition), golden);
                    HumanQuestionOutcome::Answer(input.into())
                }),
                expected
            );
        }
    }

    #[test]
    fn resolved_configuration_names_its_only_file_including_a_pinned_path() {
        let pinned = PathBuf::from("profiles/custom.toml");
        let project = PathBuf::from("project/.newt/config.toml");
        for (base, overlay, expected) in [
            (Some(pinned.clone()), None, "profiles/custom.toml"),
            (None, Some(project.clone()), "project/.newt/config.toml"),
            (
                Some(pinned.clone()),
                Some(pinned.clone()),
                "profiles/custom.toml",
            ),
            (
                Some(pinned),
                Some(project),
                "the resolved Newt configuration",
            ),
        ] {
            assert_eq!(configuration_file(base, overlay), expected);
        }
    }

    #[test]
    fn multi_digit_selection_matches_the_rich_cursor_and_plain_number() {
        let rows: Vec<_> = (1..=21)
            .map(|n| row(&format!("server-{n}"), TransportKind::Http))
            .collect();
        let picked = pick(&rows, &[], |menu| {
            let mut rich = newt_core::interaction_view::InteractionView::new(menu);
            rich.move_selection(20);
            assert!(rich.fallback().contains("[21] server-21"));
            let id = rich.answer_for_selection().unwrap();
            assert_eq!(id, "21");
            HumanQuestionOutcome::Answer(id)
        });
        assert_eq!(picked, Pick::Server(20));
    }

    #[test]
    fn batch_answers_skip_stop_exit_and_never_accept_an_empty_pipe() {
        use HumanQuestionOutcome::{Answer, Cancelled, ExitRequested, InputClosed};
        for (outcome, expected) in [
            (Answer("s".into()), BatchAnswer::Skip),
            (Answer("q".into()), BatchAnswer::Stop),
            (Cancelled, BatchAnswer::Stop),
            (ExitRequested, BatchAnswer::Exit),
            (Answer("y".into()), BatchAnswer::Login),
            (InputClosed, BatchAnswer::Stop),
        ] {
            let mut answers = [Answer(String::new()), outcome].into_iter();
            assert_eq!(
                batch_answer("mail", false, |menu| {
                    assert!(newt_core::markup::plain::render(&menu.definition)
                        .contains("[y] Sign in and enable"));
                    let rich = newt_core::interaction_view::InteractionView::new(menu);
                    assert_eq!(rich.answer_for_selection().as_deref(), Some("s"));
                    assert_eq!(menu.answer_or_default(""), "");
                    answers.next().unwrap()
                }),
                expected
            );
            assert!(answers.next().is_none());
        }
    }

    #[test]
    fn unsupported_row_and_absent_bulk_action_cannot_start_sign_in() {
        let rows = [row("stdio", TransportKind::Stdio)];
        let conflicts = [McpConflict {
            name: "stdio".into(),
            source: McpSource::ClaudeProject,
            winner: "stdio".into(),
        }];
        let mut answers = [
            HumanQuestionOutcome::Answer("1".into()),
            HumanQuestionOutcome::Answer("a".into()),
            HumanQuestionOutcome::InputClosed,
        ]
        .into_iter();
        assert_eq!(
            pick(&rows, &conflicts, |_| answers.next().unwrap()),
            Pick::Close
        );
        assert!(answers.next().is_none());
    }
}
