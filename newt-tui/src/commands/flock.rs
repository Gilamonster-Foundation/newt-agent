//! `/flock` (#3569): durable sub-agents the operator starts, lists and stops,
//! and `/flock shepherd [on|off]`, which is what `/shepherding` was.
//!
//! Pure: the lines a typed command answers with. Switching into a member is
//! the list's own key, not a command.

use newt_core::agentic::flock::{Flock, MemberAuthority};

/// Whether a slash body names `/flock` (any subcommand, any whitespace
/// between fields — a tab-separated `flock\tnew` is a flock line too).
pub(crate) fn names_flock(body: &str) -> bool {
    crate::slash_parts(body).0 == "flock"
}

/// Whether a slash body is exactly `/flock tui` (#4083).
pub(crate) fn names_tui(body: &str) -> bool {
    body.split_whitespace().eq(["flock", "tui"])
}

/// What a row of the `/flock tui` menu does.
#[cfg(any(feature = "rich-tui", test))]
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum TuiRow {
    /// Turn shepherding to this.
    Shepherding(newt_core::config::ShepherdSetting),
    /// Open the seat picker for this seat's settings field.
    Seat(crate::settings_form::Field),
}

/// The `/flock tui` menu (#4083): shepherding, then each seat, each with what
/// it is now. One menu over `/flock on|off` and the two seat pickers.
#[cfg(any(feature = "rich-tui", test))]
pub(crate) fn tui_menu(
    shepherding: newt_core::config::ShepherdSetting,
    coder: &str,
    reviewer: &str,
) -> newt_interaction::InteractionDefinition {
    use newt_core::config::ShepherdSetting;
    let other = match shepherding {
        ShepherdSetting::On => ShepherdSetting::Off,
        ShepherdSetting::Off => ShepherdSetting::On,
    };
    let toggle = format!("shepherding — currently {shepherding}, choose to turn it {other}");
    let coder = format!("coder seat — currently {coder}");
    let reviewer = format!("reviewer seat — currently {reviewer}");
    newt_core::interaction_form::menu(
        "flock",
        "Esc closes",
        &[("1", &toggle), ("2", &coder), ("3", &reviewer)],
    )
}

/// The row a `/flock tui` answer names, given what shepherding is now.
#[cfg(any(feature = "rich-tui", test))]
pub(crate) fn tui_row(
    choice: &str,
    shepherding: newt_core::config::ShepherdSetting,
) -> Option<TuiRow> {
    use crate::settings_form::Field;
    use newt_core::config::ShepherdSetting;
    match choice {
        "1" => Some(TuiRow::Shepherding(match shepherding {
            ShepherdSetting::On => ShepherdSetting::Off,
            ShepherdSetting::Off => ShepherdSetting::On,
        })),
        "2" => Some(TuiRow::Seat(Field::ShepherdCoder)),
        "3" => Some(TuiRow::Seat(Field::ShepherdReviewer)),
        _ => None,
    }
}

/// What every `/flock` answer says about getting in and out, using the
/// operator's configured prefix chord (`ctrl+space` by default).
fn switch_hint() -> String {
    #[cfg(feature = "rich-tui")]
    let chord = crate::prefix::active_label();
    #[cfg(not(feature = "rich-tui"))]
    let chord = crate::settings_form::prefix_setting();
    format!(
        "select it in the list ({chord} a, then enter) to talk to it; {chord} m returns to main"
    )
}

/// What a typed `/flock` line answered with, and the state change it made, so
/// the caller can journal it where the event journal is reachable.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Reply {
    pub lines: Vec<String>,
    /// The member this line started.
    pub started: Option<(String, String)>,
    /// The member this line asked to stop.
    pub stopped: Option<String>,
    /// A dismissed model brief the operator wants to review again.
    pub review: Option<String>,
    /// Local feedback controls are handled only by the operator host.
    pub triage: Option<Vec<String>>,
}

impl From<Vec<String>> for Reply {
    fn from(lines: Vec<String>) -> Self {
        Self {
            lines,
            ..Self::default()
        }
    }
}

/// Run one typed `/flock` line against the session's `flock` (`None` where
/// the host cannot confine a member).
pub(crate) fn run(
    line: &str,
    flock: Option<&Flock>,
    can_switch: bool,
    capture: impl FnOnce() -> Result<MemberAuthority, String>,
) -> Reply {
    let body = line.trim_start().trim_start_matches('/');
    let mut words = body.split_whitespace().skip(1);
    let sub = words.next();
    // One parser decides what the shepherd toggle is, short form included.
    let typed = format!("/{body}");
    if super::settings::parse_shepherding(&typed).is_some() {
        return vec![super::settings::shepherding_command(&typed)].into();
    }
    // #4083: the menu is the chat loop's. Reached here, no menu can open.
    if sub == Some("tui") {
        return vec![
            "/flock tui needs a terminal. The typed forms are /flock on|off, \
             /settings shepherd-coder and /settings shepherd-reviewer."
                .into(),
        ]
        .into();
    }
    if sub == Some("triage") {
        let triage: Vec<String> = words.map(str::to_owned).collect();
        if triage == ["help"] {
            return crate::herding::usage().into();
        }
        return Reply {
            triage: Some(triage),
            ..Reply::default()
        };
    }
    let Some(flock) = flock else {
        return vec![
            "durable sub-agents need the confined lane, which this session cannot run \
             (it needs Landlock on Linux or Seatbelt on macOS)"
                .into(),
        ]
        .into();
    };
    let rest: Vec<&str> = words.collect();
    match (sub, rest.as_slice()) {
        (None, []) => list(flock).into(),
        (Some("new"), [] | [_]) => {
            if !can_switch {
                return vec![
                    "not started: use the rich cockpit to talk to a durable sub-agent".into(),
                ]
                .into();
            }
            let name = match flock.name_for(rest.first().copied()) {
                Ok(name) => name,
                Err(why) => return vec![format!("not started: {why}")].into(),
            };
            let authority = match capture() {
                Ok(authority) => authority,
                Err(why) => return vec![format!("not started: {why}")].into(),
            };
            match flock.start(Some(&name), &authority) {
                Ok(name) => {
                    let access = format!(
                        "confined to the lane’s write roots and these session limits:\n{}",
                        crate::workspace_settings::access_summary(&authority.caveats)
                    );
                    let route = authority.route_label();
                    Reply {
                        lines: vec![format!("{name} started on {route}, {access}\nNarrowing this session later does not narrow a running member. {}", switch_hint())],
                        started: Some((name, access)),
                        ..Reply::default()
                    }
                }
                Err(why) => vec![format!("not started: {why}")].into(),
            }
        }
        (Some("review"), [name]) => Reply {
            review: Some((*name).to_string()),
            ..Reply::default()
        },
        (Some("stop"), [name]) if flock.stop(name) => Reply {
            lines: vec![format!("asked {name} to stop")],
            stopped: Some((*name).to_string()),
            ..Reply::default()
        },
        (Some("stop"), [name]) => vec![format!("no running sub-agent is called `{name}`")].into(),
        _ => vec![
            "usage: /flock · /flock on|off · /flock tui · /flock new [name] · /flock stop <name> · /flock review <name> · /flock triage help · /flock shepherd [on|off]"
                .into(),
        ]
        .into(),
    }
}

fn list(flock: &Flock) -> Vec<String> {
    let members = flock.list();
    if members.is_empty() {
        return vec!["no durable sub-agents; /flock new [name] starts one".into()];
    }
    members
        .iter()
        .map(|(name, row)| {
            let status = flock.worker_status(row.id);
            let activity = if status == newt_core::agentic::flock::WorkerStatus::Pending {
                format!("/flock review {name}")
            } else {
                row.activity.clone()
            };
            format!("{} {name}  {status} · {activity}", row.state.glyph())
        })
        .chain(std::iter::once(switch_hint()))
        .collect()
}

#[cfg(test)]
pub(crate) fn test_authority() -> MemberAuthority {
    MemberAuthority {
        caveats: newt_core::ToolPermissions {
            preset: newt_core::PermissionPreset::ReadOnly,
            ..Default::default()
        }
        .to_caveats("/w"),
        tools: vec!["read_file".to_owned()],
        route: newt_core::config::BackendOverride {
            name: Some("session".into()),
            model: Some("served".into()),
            ..Default::default()
        },
        destination: "fixture".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use newt_core::agentic::flock::FlockLauncher;
    use newt_core::agentic::roster::{Member, Roster};
    use std::sync::{Arc, Mutex};
    use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};

    /// Keeps each member handle alive, as a process's task would.
    #[derive(Default)]
    struct Fake(Mutex<Vec<Member>>);
    impl FlockLauncher for Fake {
        fn launch(
            &self,
            _: &str,
            member: Member,
            authority: &MemberAuthority,
        ) -> Result<UnboundedSender<newt_core::agentic::flock::Delivery>, String> {
            assert_eq!(authority.caveats, test_authority().caveats);
            assert_eq!(authority.tools, test_authority().tools);
            self.0.lock().unwrap().push(member);
            Ok(unbounded_channel().0)
        }
    }

    fn flock() -> Flock {
        Flock::new(
            Roster::new(Arc::new(|| std::time::Duration::ZERO)),
            Arc::new(Fake::default()),
        )
    }

    fn run(line: &str, flock: Option<&Flock>) -> Reply {
        super::run(line, flock, true, || Ok(test_authority()))
    }

    /// #3746. Operators still need to inspect or correct past feedback
    /// if this launch has no confined worker available.
    #[test]
    fn herding_triage_help_does_not_need_a_worker() {
        for flock in [None, Some(&flock())] {
            let help = super::run("/flock triage help", flock, false, || {
                panic!("feedback controls must not request worker access")
            });
            let text = help.lines.join("\n");
            for command in ["retract", "correct", "forget", "reset"] {
                assert!(text.contains(command), "{text}");
            }
            assert_eq!(help.started, None);
            assert_eq!(help.review, None);
        }
    }

    /// The chat loop's `/flock` predicate must also catch a tab-separated
    /// line; whitespace between fields is syntax, not a new command.
    #[test]
    fn a_tab_separated_flock_line_is_a_flock_line() {
        assert!(names_flock("flock\tnew") && names_flock("flock") && names_flock("flock new"));
        assert!(!names_flock("flockx"));
    }

    /// A `/flock new` route refusal speaks to the durable sub-agent the
    /// operator is starting, not to a shepherd seat they never asked for.
    #[test]
    fn flock_new_route_refusal_speaks_of_the_sub_agent_not_a_shepherd_seat() {
        let cfg = newt_core::ResolvedConfig::unrequested(newt_core::Config::default());
        let choice = crate::BackendChoice::synthesized(
            "dgx",
            "http://router:8080".into(),
            newt_core::BackendKind::Openai,
            None,
        );
        let said = super::run("/flock new", Some(&flock()), true, || {
            crate::shepherd_run::follow_route(&cfg, &choice, false).map(|_| test_authority())
        })
        .lines;
        assert!(
            !said[0].contains("shepherd") && !said[0].contains("seat"),
            "{:?}",
            said[0]
        );
    }

    #[test]
    fn new_list_and_stop_walk_through_one_members_life() {
        let flock = flock();
        assert!(run("/flock", Some(&flock)).lines[0].starts_with("no durable"));
        assert!(run("/flock new scout", Some(&flock)).lines[0]
            .starts_with("scout started on session/served, confined"));
        assert!(run("/flock new", Some(&flock)).lines[0].starts_with("flock-1 started"));
        let listed = run("/flock", Some(&flock)).lines;
        assert!(
            listed[0].contains("scout") && listed[1].contains("flock-1"),
            "{listed:?}"
        );
        assert_eq!(
            run("/flock stop scout", Some(&flock)).lines,
            ["asked scout to stop"]
        );
        assert!(run("/flock stop nobody", Some(&flock)).lines[0].contains("no running"));
    }

    /// #3569 review: the answer names the fence the member runs under.
    #[test]
    fn a_new_member_is_announced_with_its_fence() {
        let flock = flock();
        let reply = run("/flock new scout", Some(&flock));
        let (name, access) = reply.started.unwrap();
        assert_eq!(name, "scout");
        assert!(access.contains(&crate::workspace_settings::access_summary(
            &test_authority().caveats
        )));
        assert!(reply.lines[0].contains(&access));
        assert!(reply.lines[0]
            .contains("Narrowing this session later does not narrow a running member"));
    }

    /// The state change a line made is reported, so it can be journaled.
    #[test]
    fn a_start_and_a_stop_report_the_member_they_changed_and_a_refusal_reports_none() {
        let flock = flock();
        let new = run("/flock new scout", Some(&flock));
        assert_eq!(
            (
                new.started.as_ref().map(|(name, _)| name.as_str()),
                new.stopped
            ),
            (Some("scout"), None)
        );
        let again = run("/flock new scout", Some(&flock));
        assert_eq!(again.started, None, "a refused start changed nothing");
        let stop = run("/flock stop scout", Some(&flock));
        assert_eq!(
            (stop.stopped.as_deref(), stop.started),
            (Some("scout"), None)
        );
        assert_eq!(run("/flock stop nobody", Some(&flock)).stopped, None);
        assert_eq!(
            run("/flock", Some(&flock)),
            Reply::from(run("/flock", Some(&flock)).lines)
        );
    }

    #[test]
    fn a_surface_without_member_input_refuses_to_start_one() {
        let flock = flock();
        let reply = super::run("/flock new scout", Some(&flock), false, || {
            Ok(test_authority())
        });
        assert_eq!(
            reply.lines,
            ["not started: use the rich cockpit to talk to a durable sub-agent"]
        );
        assert!(reply.started.is_none() && flock.list().is_empty());
    }

    #[test]
    fn a_session_that_cannot_confine_says_so_and_starts_nothing() {
        assert!(run("/flock new", None).lines[0].contains("confined lane"));
        assert!(run("/flock", None).lines[0].contains("confined lane"));
    }

    #[test]
    fn a_duplicate_name_or_a_stray_argument_is_refused_in_words() {
        let flock = flock();
        run("/flock new a", Some(&flock));
        assert!(run("/flock new a", Some(&flock)).lines[0].contains("already running"));
        assert!(run("/flock new a b", Some(&flock)).lines[0].starts_with("usage:"));
        assert!(run("/flock bogus", Some(&flock)).lines[0].starts_with("usage:"));
    }

    #[test]
    fn a_bad_or_taken_name_is_refused_before_the_authority_is_captured() {
        let flock = flock();
        let reply = super::run("/flock new bad!name", Some(&flock), true, || {
            panic!("captured before the name was checked")
        });
        assert!(reply.lines[0].contains("is not a name"));
        run("/flock new scout", Some(&flock));
        assert!(super::run(
            "/flock new scout",
            Some(&flock),
            true,
            || Err("boom".into())
        )
        .lines[0]
            .contains("already running"));
    }

    /// #4083: `/flock tui` is one menu over `/flock on|off` and the two
    /// seat pickers. Row 1 flips shepherding, rows 2 and 3 open a seat.
    #[test]
    fn the_flock_menu_flips_shepherding_and_opens_each_seat() {
        use crate::settings_form::Field;
        use newt_core::config::ShepherdSetting::{Off, On};
        assert!(names_tui("flock tui") && names_tui("flock\ttui"));
        assert!(!names_tui("flock") && !names_tui("flock tui now"));
        assert_eq!(tui_row("1", Off), Some(TuiRow::Shepherding(On)));
        assert_eq!(tui_row("1", On), Some(TuiRow::Shepherding(Off)));
        assert_eq!(tui_row("2", Off), Some(TuiRow::Seat(Field::ShepherdCoder)));
        assert_eq!(
            tui_row("3", Off),
            Some(TuiRow::Seat(Field::ShepherdReviewer))
        );
        assert_eq!(tui_row("4", Off), None);
        let menu = tui_menu(Off, "backend=local model=small", "session");
        let shown = format!("{menu:?}");
        for said in [
            "currently off",
            "turn it on",
            "backend=local model=small",
            "currently session",
        ] {
            assert!(shown.contains(said), "{said}: {shown}");
        }
        for key in ["1", "2", "3"] {
            assert!(
                newt_core::interaction_form::resolve(&menu, key).is_some(),
                "{key}"
            );
        }
    }

    /// Where no menu can open, `/flock tui` names the typed forms. It must not
    /// answer with the confined-lane refusal, which is about members.
    #[test]
    fn flock_tui_without_a_terminal_names_the_typed_forms() {
        let said = run("/flock tui", None).lines;
        for form in [
            "/flock on|off",
            "/settings shepherd-coder",
            "/settings shepherd-reviewer",
        ] {
            assert!(said[0].contains(form), "{form}: {said:?}");
        }
        let usage = run("/flock nonsense", Some(&flock())).lines;
        assert!(usage[0].contains("/flock tui"), "{usage:?}");
    }

    /// `/shepherding` moved here; the old word must point, not say "unknown".
    #[test]
    fn the_old_shepherding_word_answers_with_a_pointer() {
        assert_eq!(
            crate::slash_registry::fallthrough_message("shepherding"),
            "/shepherding is retired — use /flock shepherd"
        );
    }

    #[test]
    fn shepherd_accepts_the_body_passed_by_the_chat_loop() {
        let _guard = newt_core::test_guard::GlobalSettingsGuard::acquire();
        for state in ["off", "on"] {
            run(&format!("flock shepherd {state}"), None);
            let said = run("flock shepherd", None).lines;
            assert!(
                said[0].starts_with(&format!("shepherding is {state}")),
                "{said:?}"
            );
        }
    }

    #[test]
    fn the_switch_hint_names_the_configured_prefix_chord() {
        let _guard = newt_core::test_guard::GlobalSettingsGuard::acquire();
        newt_core::process_env::set_var("NEWT_PREFIX_KEY", "ctrl+a");
        #[cfg(feature = "rich-tui")]
        crate::prefix::invalidate();
        let flock = flock();
        let new_lines = run("/flock new scout", Some(&flock)).lines;
        assert!(new_lines[0].contains("ctrl+a a") && new_lines[0].contains("ctrl+a m"));
        assert!(!new_lines[0].contains("ctrl+space"));
        let list_lines = run("/flock", Some(&flock)).lines;
        let hint = list_lines.last().unwrap();
        assert!(hint.contains("ctrl+a a") && hint.contains("ctrl+a m"));
        assert!(!hint.contains("ctrl+space"));
        newt_core::process_env::remove_var("NEWT_PREFIX_KEY");
        #[cfg(feature = "rich-tui")]
        crate::prefix::invalidate();
    }

    #[cfg(feature = "rich-tui")]
    #[test]
    fn the_switch_hint_labels_the_prefix_chord_the_cockpit_binds() {
        let _guard = newt_core::test_guard::GlobalSettingsGuard::acquire();
        newt_core::process_env::set_var("NEWT_PREFIX_KEY", "C-a");
        crate::prefix::invalidate();
        let flock = flock();
        let new_lines = run("/flock new scout", Some(&flock)).lines;
        assert!(new_lines[0].contains("ctrl+space a") && new_lines[0].contains("ctrl+space m"));
        assert!(!new_lines[0].contains("C-a"));
        newt_core::process_env::remove_var("NEWT_PREFIX_KEY");
        crate::prefix::invalidate();
    }

    /// `/flock on` and `/flock off` are the short form of the shepherd
    /// toggle. Like it, they need no flock and refuse a stray argument.
    #[test]
    fn on_and_off_are_the_short_shepherd_toggle() {
        let _guard = newt_core::test_guard::GlobalSettingsGuard::acquire();
        let said = run("/flock on", None).lines;
        assert!(said[0].contains("shepherding"), "{said:?}");
        assert_eq!(
            std::env::var(newt_core::config::SHEPHERD_ENV).as_deref(),
            Ok("on")
        );
        let refused = run("/flock off now", None).lines;
        assert!(refused[0].starts_with("usage:"), "{refused:?}");
        assert_eq!(
            std::env::var(newt_core::config::SHEPHERD_ENV).as_deref(),
            Ok("on")
        );
        run("/flock OFF", None);
        assert_eq!(
            std::env::var(newt_core::config::SHEPHERD_ENV).as_deref(),
            Ok("off")
        );
    }

    #[test]
    fn shepherd_is_the_old_shepherding_command_and_needs_no_flock() {
        let _guard = newt_core::test_guard::GlobalSettingsGuard::acquire();
        let said = run("/flock shepherd on", None).lines;
        assert!(said[0].contains("shepherding"), "{said:?}");
        assert_eq!(
            std::env::var(newt_core::config::SHEPHERD_ENV).as_deref(),
            Ok("on")
        );
        run("/flock shepherd off", None);
        assert_eq!(
            std::env::var(newt_core::config::SHEPHERD_ENV).as_deref(),
            Ok("off")
        );
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 14:38 EST | Date: 2026-12-25
