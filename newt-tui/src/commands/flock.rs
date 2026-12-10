//! `/flock` (#3569): durable sub-agents the operator starts, lists and stops,
//! and `/flock shepherd [on|off]`, which is what `/shepherding` was.
//!
//! Pure: the lines a typed command answers with. Switching into a member is
//! the list's own key, not a command.

use newt_core::agentic::flock::Flock;

/// What the confined lane grants a member (`confined_bench_caveats`): writes
/// only inside the workspace and its scratch; reads, commands and network are
/// not fenced by it. The answer says both halves.
const FENCE: &str = "confined: writes only inside its workspace and scratch; reads, commands and network are not fenced";

/// What every `/flock` answer says about getting in and out.
const SWITCH_HINT: &str = "select it in the list (ctrl+space a, then enter) to talk to it; \
                           ctrl+space m returns to main";

/// What a typed `/flock` line answered with, and the state change it made, so
/// the caller can journal it where the event journal is reachable.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Reply {
    pub lines: Vec<String>,
    /// The member this line started.
    pub started: Option<String>,
    /// The member this line asked to stop.
    pub stopped: Option<String>,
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
pub(crate) fn run(line: &str, flock: Option<&Flock>) -> Reply {
    let body = line.trim_start().trim_start_matches('/');
    let mut words = body.split_whitespace().skip(1);
    let sub = words.next();
    if sub == Some("shepherd") {
        return vec![super::settings::shepherding_command(&format!("/{body}"))].into();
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
        (Some("new"), [] | [_]) => match flock.start(rest.first().copied()) {
            Ok(name) => Reply {
                lines: vec![format!("{name} started, {FENCE}; {SWITCH_HINT}")],
                started: Some(name),
                ..Reply::default()
            },
            Err(why) => vec![format!("not started: {why}")].into(),
        },
        (Some("stop"), [name]) if flock.stop(name) => Reply {
            lines: vec![format!("asked {name} to stop")],
            stopped: Some((*name).to_string()),
            ..Reply::default()
        },
        (Some("stop"), [name]) => vec![format!("no running sub-agent is called `{name}`")].into(),
        _ => vec![
            "usage: /flock · /flock new [name] · /flock stop <name> · /flock shepherd [on|off]"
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
        .map(|(name, row)| format!("{} {name}  {}", row.state.glyph(), row.activity))
        .chain(std::iter::once(SWITCH_HINT.to_string()))
        .collect()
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
        fn launch(&self, _: &str, member: Member) -> Result<UnboundedSender<String>, String> {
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

    #[test]
    fn new_list_and_stop_walk_through_one_members_life() {
        let flock = flock();
        assert!(run("/flock", Some(&flock)).lines[0].starts_with("no durable"));
        assert!(
            run("/flock new scout", Some(&flock)).lines[0].starts_with("scout started, confined")
        );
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
        let said = &run("/flock new scout", Some(&flock)).lines[0];
        assert!(
            said.contains("writes only inside its workspace and scratch")
                && said.contains("reads, commands and network are not fenced"),
            "{said}"
        );
    }

    /// The state change a line made is reported, so it can be journaled.
    #[test]
    fn a_start_and_a_stop_report_the_member_they_changed_and_a_refusal_reports_none() {
        let flock = flock();
        let new = run("/flock new scout", Some(&flock));
        assert_eq!((new.started.as_deref(), new.stopped), (Some("scout"), None));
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
