use crate::mcp_auth_state::RowState;
use newt_core::{interaction_form, interaction_surface::SurfaceInteraction};
use newt_policy::HumanQuestionOutcome;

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

pub(crate) fn pick(
    rows: &[(String, RowState, Option<String>)],
    ask: impl FnMut(&SurfaceInteraction) -> HumanQuestionOutcome,
) -> Pick {
    let mut choices: Vec<_> = rows
        .iter()
        .enumerate()
        .map(|(i, (name, state, last))| {
            let mut label = format!("{} · {}", name.escape_debug(), state.label());
            if let Some(message) = last {
                label.push_str(" · ");
                label.push_str(message);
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
        entry.transport = transport;
        let state = classify(&entry, Some(&AuthState::NeedsFlow), None);
        (name.into(), state, None)
    }

    #[test]
    fn picker_maps_number_and_all_to_displayed_actions() {
        let rows = [
            row("wiki", TransportKind::Http),
            row("mail", TransportKind::Http),
        ];
        for (input, expected) in [("2", Pick::Server(1)), ("a", Pick::All), ("q", Pick::Close)] {
            assert_eq!(
                pick(&rows, |prompt| {
                    let text = newt_core::markup::plain::render(&prompt.definition);
                    for expected in ["[1] wiki", "[2] mail", "Sign in to all"] {
                        assert!(text.contains(expected), "{text}");
                    }
                    HumanQuestionOutcome::Answer(input.into())
                }),
                expected
            );
        }
    }

    #[test]
    fn multi_digit_selection_matches_the_rich_cursor_and_plain_number() {
        let rows: Vec<_> = (1..=21)
            .map(|n| row(&format!("server-{n}"), TransportKind::Http))
            .collect();
        let picked = pick(&rows, |menu| {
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
        let mut answers = [
            HumanQuestionOutcome::Answer("1".into()),
            HumanQuestionOutcome::Answer("a".into()),
            HumanQuestionOutcome::InputClosed,
        ]
        .into_iter();
        assert_eq!(pick(&rows, |_| answers.next().unwrap()), Pick::Close);
        assert!(answers.next().is_none());
    }
}
