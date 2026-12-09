//! `/flock` (#3569): durable sub-agents the operator starts, lists and stops,
//! and `/flock shepherd [on|off]`, which is what `/shepherding` was.
//!
//! Pure: the lines a typed command answers with. Switching into a member is
//! the list's own key, not a command.

use newt_core::agentic::flock::Flock;

/// What every `/flock` answer says about getting in and out.
const SWITCH_HINT: &str = "select it in the list (ctrl+space a, then enter) to talk to it; \
                           ctrl+space m returns to main";

/// Run one typed `/flock` line against the session's `flock` (`None` where
/// the host cannot confine a member), returning the lines to show.
pub(crate) fn run(line: &str, flock: Option<&Flock>) -> Vec<String> {
    let body = line.trim_start().trim_start_matches('/');
    let mut words = body.split_whitespace().skip(1);
    let sub = words.next();
    if sub == Some("shepherd") {
        return vec![super::settings::shepherding_command(line)];
    }
    let Some(flock) = flock else {
        return vec![
            "durable sub-agents need the confined lane, which this session cannot run \
             (it needs Landlock on Linux or Seatbelt on macOS)"
                .into(),
        ];
    };
    let rest: Vec<&str> = words.collect();
    match (sub, rest.as_slice()) {
        (None, []) => list(flock),
        (Some("new"), []) => started(flock.start(None)),
        (Some("new"), [name]) => started(flock.start(Some(name))),
        (Some("stop"), [name]) if flock.stop(name) => {
            vec![format!("asked {name} to stop")]
        }
        (Some("stop"), [name]) => vec![format!("no running sub-agent is called `{name}`")],
        _ => vec![
            "usage: /flock · /flock new [name] · /flock stop <name> · /flock shepherd [on|off]"
                .into(),
        ],
    }
}

fn started(result: Result<String, String>) -> Vec<String> {
    match result {
        Ok(name) => vec![format!("{name} started, confined; {SWITCH_HINT}")],
        Err(why) => vec![format!("not started: {why}")],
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
        assert!(run("/flock", Some(&flock))[0].starts_with("no durable"));
        assert!(run("/flock new scout", Some(&flock))[0].starts_with("scout started, confined"));
        assert!(run("/flock new", Some(&flock))[0].starts_with("flock-1 started"));
        let listed = run("/flock", Some(&flock));
        assert!(
            listed[0].contains("scout") && listed[1].contains("flock-1"),
            "{listed:?}"
        );
        assert_eq!(
            run("/flock stop scout", Some(&flock)),
            ["asked scout to stop"]
        );
        assert!(run("/flock stop nobody", Some(&flock))[0].contains("no running"));
    }

    #[test]
    fn a_session_that_cannot_confine_says_so_and_starts_nothing() {
        assert!(run("/flock new", None)[0].contains("confined lane"));
        assert!(run("/flock", None)[0].contains("confined lane"));
    }

    #[test]
    fn a_duplicate_name_or_a_stray_argument_is_refused_in_words() {
        let flock = flock();
        run("/flock new a", Some(&flock));
        assert!(run("/flock new a", Some(&flock))[0].contains("already running"));
        assert!(run("/flock new a b", Some(&flock))[0].starts_with("usage:"));
        assert!(run("/flock bogus", Some(&flock))[0].starts_with("usage:"));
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
    fn shepherd_is_the_old_shepherding_command_and_needs_no_flock() {
        let _guard = newt_core::test_guard::GlobalSettingsGuard::acquire();
        let said = run("/flock shepherd on", None);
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
