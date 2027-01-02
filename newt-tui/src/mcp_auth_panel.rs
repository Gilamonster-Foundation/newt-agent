use crate::mcp_auth_state::RowState;
use newt_core::{interaction_form, interaction_surface::SurfaceInteraction};
use newt_mcp_config::mcp::{McpConflict, McpSource};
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
        _ => {
            return format!(
                "the resolved {title} configuration",
                title = newt_core::build_info::agent_title()
            )
        }
    };
    path.display().to_string().escape_debug().to_string()
}

pub(crate) fn pick(
    rows: &[(String, RowState, Option<String>)],
    conflicts: &[McpConflict],
    manage: bool,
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
                (manage || state.can_login()).then_some(Pick::Server(i)),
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
    ask: impl FnMut(&SurfaceInteraction) -> HumanQuestionOutcome,
) -> BatchAnswer {
    let action = "Sign in";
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
    confirm_action(
        title,
        ("n", "Keep the current resource"),
        ("a", "Approve this resource and retry"),
        ask,
    )
}

#[cfg(feature = "rich-tui")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ServerAction {
    Back,
    SignIn,
    ShowLoginLink,
    Access(ModelAccess),
    Remove,
    Exit,
}

#[cfg(feature = "rich-tui")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ModelAccess {
    Off,
    Session,
    Always,
}

#[cfg(feature = "rich-tui")]
impl ModelAccess {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Session => "Session",
            Self::Always => "Always",
        }
    }
}

#[cfg(feature = "rich-tui")]
pub(crate) fn server_action(
    name: &str,
    can_login: bool,
    pending_link: bool,
    access: Option<ModelAccess>,
    always_enables: bool,
    suppressed: bool,
    ask: impl FnMut(&SurfaceInteraction) -> HumanQuestionOutcome,
) -> ServerAction {
    let mut choices = vec![("q".into(), "Back".into(), Some(ServerAction::Back))];
    if can_login {
        choices.push(("l".into(), "Sign in".into(), Some(ServerAction::SignIn)));
    }
    if can_login || pending_link {
        choices.push((
            "u".into(),
            "Show sign-in link".into(),
            Some(ServerAction::ShowLoginLink),
        ));
    }
    let mut title = name.escape_debug().to_string();
    if let Some(access) = access {
        title.push_str(&format!(" · Model access {}", access.label()));
        choices.extend([
            (
                "o".into(),
                "Off".into(),
                Some(ServerAction::Access(ModelAccess::Off)),
            ),
            (
                "s".into(),
                "Session".into(),
                Some(ServerAction::Access(ModelAccess::Session)),
            ),
            (
                "a".into(),
                if always_enables {
                    "Always (also enables at startup)"
                } else {
                    "Always"
                }
                .into(),
                Some(ServerAction::Access(ModelAccess::Always)),
            ),
        ]);
    }
    choices.push((
        "r".into(),
        if suppressed {
            "Restore import"
        } else {
            "Remove registration"
        }
        .into(),
        Some(ServerAction::Remove),
    ));
    menu(
        &title,
        &choices,
        ServerAction::Back,
        ServerAction::Exit,
        ask,
    )
}

#[cfg(feature = "rich-tui")]
pub(crate) fn confirm_removal(
    title: &str,
    restore: bool,
    ask: impl FnMut(&SurfaceInteraction) -> HumanQuestionOutcome,
) -> Option<bool> {
    confirm_action(
        title,
        (
            "k",
            if restore {
                "Keep suppression"
            } else {
                "Keep registration"
            },
        ),
        (
            "r",
            if restore {
                "Restore import"
            } else {
                "Remove registration"
            },
        ),
        ask,
    )
}

pub(crate) fn confirm_action(
    title: &str,
    reject: (&str, &str),
    accept: (&str, &str),
    ask: impl FnMut(&SurfaceInteraction) -> HumanQuestionOutcome,
) -> Option<bool> {
    menu(
        title,
        &[
            (reject.0.into(), reject.1.into(), Some(Some(false))),
            (accept.0.into(), accept.1.into(), Some(Some(true))),
        ],
        Some(false),
        None,
        ask,
    )
}

#[cfg(feature = "rich-tui")]
pub(crate) fn registration_form(
    mut ask: impl FnMut(&SurfaceInteraction) -> HumanQuestionOutcome,
) -> anyhow::Result<Option<newt_mcp_config::mcp::McpServerEntry>> {
    use newt_mcp_config::mcp::TransportKind;
    let field = |body: &str,
                 hint: &str,
                 ask: &mut dyn FnMut(&SurfaceInteraction) -> HumanQuestionOutcome| {
        match ask(&SurfaceInteraction::blocking(interaction_form::text_field(
            body, hint,
        ))) {
            HumanQuestionOutcome::Answer(answer) => Some(answer.trim().to_owned()),
            _ => None,
        }
    };
    let Some(name) = field(
        "Server name",
        "A unique name for this registration",
        &mut ask,
    ) else {
        return Ok(None);
    };
    let transport = menu(
        "Connection type",
        &[
            (
                "http".into(),
                "HTTP server".into(),
                Some(Some(TransportKind::Http)),
            ),
            (
                "stdio".into(),
                "Local command (stdio)".into(),
                Some(Some(TransportKind::Stdio)),
            ),
        ],
        None,
        None,
        &mut ask,
    );
    let Some(transport) = transport else {
        return Ok(None);
    };
    let mut entry = serde_json::json!({"name": name, "type": transport.as_str()});
    if transport == TransportKind::Http {
        let Some(url) = field("Server URL", "HTTP MCP endpoint", &mut ask) else {
            return Ok(None);
        };
        entry["url"] = url.into();
        let Some(client_id) = field("OAuth application / client ID (optional)", "Blank uses automatic client registration. Enter a registered public PKCE client ID to use it instead.", &mut ask) else { return Ok(None); };
        if !client_id.is_empty() {
            anyhow::ensure!(
                newt_mcp_config::mcp::valid_oauth_client_id(&client_id),
                "OAuth client ID must be nonempty visible ASCII."
            );
            entry["oauth_client_id"] = client_id.into();
            let Some(port) = field("OAuth callback port (optional)", "Match the registered http://localhost:PORT/callback redirect. Blank uses an available port.", &mut ask) else { return Ok(None); };
            if !port.is_empty() {
                let port = port
                    .parse::<u16>()
                    .ok()
                    .filter(|port| *port != 0)
                    .ok_or_else(|| anyhow::anyhow!("Callback port must be between 1 and 65535."))?;
                entry["oauth_callback_port"] = port.into();
            }
        }
    } else {
        let Some(command) = field(
            "Executable",
            "Program name or path; arguments are entered next",
            &mut ask,
        ) else {
            return Ok(None);
        };
        let Some(args) = field(
            "Arguments",
            r#"JSON array, e.g. ["--path", "two words"]. Blank means no arguments."#,
            &mut ask,
        ) else {
            return Ok(None);
        };
        let args: Vec<String> = if args.is_empty() {
            Vec::new()
        } else {
            serde_json::from_str(&args)
                .map_err(|_| anyhow::anyhow!("Arguments must be a JSON array of strings."))?
        };
        entry["command"] = command.into();
        entry["args"] = serde_json::to_value(args)?;
    }
    let entry = serde_json::from_value(entry)?;
    // The same validator and TOML builder used by `newt mcp add`.
    newt_core::Config::with_mcp_server_added("", &entry)?;
    Ok(Some(entry))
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
    #[cfg(feature = "rich-tui")]
    #[test]
    fn registration_form_builds_http_and_stdio_and_cancels_without_a_registration() {
        use newt_policy::HumanQuestionOutcome::{Answer, Cancelled};
        for (answers, transport) in [
            (
                vec!["docs", "http", "https://example.test/mcp", ""],
                newt_mcp_config::mcp::TransportKind::Http,
            ),
            (
                vec![
                    "local",
                    "stdio",
                    "example-mcp",
                    r#"["--path", "two words"]"#,
                ],
                newt_mcp_config::mcp::TransportKind::Stdio,
            ),
        ] {
            let mut answers = answers.into_iter();
            let entry = super::registration_form(|_| Answer(answers.next().unwrap().into()))
                .unwrap()
                .unwrap();
            assert_eq!(entry.transport, transport);
            assert!(!entry.model_access);
            if transport == newt_mcp_config::mcp::TransportKind::Stdio {
                assert_eq!(entry.args, ["--path", "two words"]);
            }
        }
        assert!(super::registration_form(|_| Cancelled).unwrap().is_none());
    }

    use super::*;
    #[cfg(feature = "rich-tui")]
    #[test]
    fn registration_form_keeps_the_configured_public_oauth_client_and_callback() {
        let mut answers = [
            "docs",
            "http",
            "https://example.test/mcp",
            "registered-client",
            "12345",
        ]
        .into_iter();
        let entry =
            registration_form(|_| HumanQuestionOutcome::Answer(answers.next().unwrap().into()))
                .unwrap()
                .unwrap();
        assert_eq!(entry.oauth_client_id.as_deref(), Some("registered-client"));
        assert_eq!(entry.oauth_callback_port, Some(12345));
    }
    use crate::mcp_auth_state::classify;
    use crate::mcp_token::AuthState;
    #[cfg(feature = "rich-tui")]
    #[test]
    fn mcp_suppressed_overlay_offers_restore_and_keeps_by_default() {
        let text = "[[mcp_servers]]\nname='fixture'\nenabled=false\nsuppress_import=true";
        let entry = newt_mcp_config::mcp::parse_newt_mcp_toml(text).remove(0);
        let state = classify(&entry, None, None);
        assert_eq!(state.label(), "suppressed import");
        assert!(!state.can_login() && !state.needs_login());
        let choice = server_action("fixture", false, false, None, false, true, |prompt| {
            let view = newt_core::interaction_view::InteractionView::new(prompt);
            assert!(view.fallback().contains("Restore import"));
            assert!(!view.fallback().contains("Sign in"));
            HumanQuestionOutcome::Answer("r".into())
        });
        assert_eq!(choice, ServerAction::Remove);
        assert_eq!(
            confirm_removal("Restore import?", true, |prompt| {
                let view = newt_core::interaction_view::InteractionView::new(prompt);
                assert!(view.fallback().contains("Keep suppression"));
                HumanQuestionOutcome::Answer(view.answer_for_selection().unwrap())
            }),
            Some(false)
        );
    }

    /// The three access items answer to `o`, `s` and `a`, each to the action it
    /// names, and are offered only when the registration can take a grant.
    #[cfg(feature = "rich-tui")]
    #[test]
    fn the_access_items_answer_to_their_letters() {
        for (letter, access) in [
            ("o", ModelAccess::Off),
            ("s", ModelAccess::Session),
            ("a", ModelAccess::Always),
        ] {
            let current = Some(ModelAccess::Off);
            let action = server_action("docs", false, false, current, false, false, |_| {
                HumanQuestionOutcome::Answer(letter.into())
            });
            assert_eq!(action, ServerAction::Access(access), "{letter}");
        }
        // With nothing to grant `a` is no choice: the menu asks again, and the
        // cancel that answers the second time wins.
        let mut answers = vec![
            HumanQuestionOutcome::Cancelled,
            HumanQuestionOutcome::Answer("a".into()),
        ];
        let action = server_action("docs", false, false, None, false, false, |_| {
            answers.pop().unwrap()
        });
        assert_eq!(action, ServerAction::Back);
    }

    /// Always on a disabled registration also writes `enabled = true`; the menu
    /// says so before the operator picks it, and says nothing when it does not.
    #[cfg(feature = "rich-tui")]
    #[test]
    fn always_says_when_it_also_enables_a_disabled_registration() {
        for (disabled, also_enables) in [(true, true), (false, false)] {
            server_action(
                "docs",
                false,
                false,
                Some(ModelAccess::Off),
                disabled,
                false,
                |prompt| {
                    let menu = newt_core::markup::plain::render(&prompt.definition);
                    assert!(menu.contains("Always"), "{menu}");
                    assert_eq!(
                        menu.contains("Always (also enables at startup)"),
                        also_enables,
                        "{menu}"
                    );
                    HumanQuestionOutcome::Answer("q".into())
                },
            );
        }
    }

    #[cfg(feature = "rich-tui")]
    #[test]
    fn pending_sign_in_can_reveal_the_existing_link() {
        assert_eq!(
            server_action("fixture", false, true, None, false, false, |prompt| {
                let menu = newt_core::markup::plain::render(&prompt.definition);
                assert!(menu.contains("Show sign-in link"));
                assert!(!menu.contains("[l] Sign in"));
                HumanQuestionOutcome::Answer("u".into())
            }),
            ServerAction::ShowLoginLink
        );
    }

    #[cfg(feature = "rich-tui")]
    #[test]
    fn mcp_removal_keeps_by_default_and_on_closed_input() {
        let title = "Remove docs from config.toml?\nSaved sign-in and other definitions are kept.\ndocs in mcp.toml will become visible.";
        assert_eq!(
            confirm_removal(title, false, |prompt| {
                let view = newt_core::interaction_view::InteractionView::new(prompt);
                assert!(view.fallback().contains("mcp.toml will become visible."));
                assert!(view.fallback().contains("Saved sign-in"));
                let default = view.answer_for_selection().unwrap();
                assert_eq!(default, "k");
                HumanQuestionOutcome::Answer(default)
            }),
            Some(false)
        );
        assert_eq!(
            confirm_removal(title, false, |_| HumanQuestionOutcome::InputClosed),
            Some(false)
        );
        assert_eq!(
            confirm_removal(title, false, |_| HumanQuestionOutcome::Cancelled),
            Some(false)
        );
        assert_eq!(
            confirm_removal(title, false, |_| HumanQuestionOutcome::Answer("r".into())),
            Some(true)
        );
    }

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
    use newt_mcp_config::mcp::TransportKind;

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
                pick(&rows, &conflicts, true, |prompt| {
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
        let picked = pick(&rows, &[], false, |menu| {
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
                batch_answer("mail", |menu| {
                    assert!(
                        newt_core::markup::plain::render(&menu.definition).contains("[y] Sign in")
                    );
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
            pick(&rows, &conflicts, false, |_| answers.next().unwrap()),
            Pick::Close
        );
        assert!(answers.next().is_none());
        assert_eq!(
            pick(&rows, &conflicts, true, |_| HumanQuestionOutcome::Answer(
                "1".into()
            )),
            Pick::Server(0)
        );
    }
}
