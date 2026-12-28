//! Which of the session's prompts the operator is typing into (#3569): `main`,
//! or one durable sub-agent they switched into.
//!
//! Pure state over the roster and the flock, so the rules are testable
//! without a terminal. Switching changes where a submitted line goes and what
//! is committed to the scrollback; it never touches `main`'s turn, which goes
//! on whether or not anyone is looking at it.

use crate::session_view::{MemberInbox, MemberLine, SessionMembers};
use newt_core::agentic::flock::durable_name;

/// Where a submitted line goes.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Routed {
    /// End the session from either prompt.
    Exit,
    /// To `main`: the operator has not switched in.
    Main,
    /// Sent to the sub-agent they are in.
    Sent,
    /// The member rejected the line. Return to main and show the
    /// member's last unread replies before the handoff note.
    Gone(Seat),
}

/// The selected member and the position reached by its transcript reader.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Seat {
    id: u64,
    name: String,
    /// Lines of its log already committed to the scrollback.
    seen: u64,
}

impl Seat {
    fn unread(&mut self, roster: &SessionMembers) -> Vec<String> {
        let (lines, seen) = roster.log_since(self.id, self.seen);
        self.seen = seen;
        // The mounted prompt owns the live operator echo, including its
        // multiline preview. The roster reserves `you: ` for that same
        // submission and gives every member reply its own gutter. Keep
        // the operator line in the log for inspection and switch_in.
        lines
            .iter()
            .filter(|line| !line.starts_with("you: "))
            .map(|line| shown(&self.name, line))
            .collect()
    }

    /// Enter can arrive after the last reply but before the next draw.
    pub(crate) fn handoff(mut self, roster: Option<&SessionMembers>) -> Vec<String> {
        let mut rows = roster
            .map(|members| self.unread(members))
            .unwrap_or_default();
        rows.push(format!(
            "{} is no longer running; the prompt is main's again",
            self.name
        ));
        rows
    }
}

/// The operator's current target.
#[derive(Default)]
pub(crate) struct Switch(Option<Seat>);

/// A line of a member's transcript as committed: its name, then the line.
fn shown(name: &str, line: &str) -> String {
    format!("{name} ▸ {line}")
}

impl Switch {
    /// The name of the sub-agent the prompt is in, if any.
    pub(crate) fn name(&self) -> Option<&str> {
        self.0.as_ref().map(|seat| seat.name.as_str())
    }

    /// What the `main` row says while switched in.
    pub(crate) fn headline(&self, key: &str) -> Option<String> {
        self.name()
            .map(|name| format!("typing to {name} · {key} m returns to main"))
    }

    /// Give the prompt to member `id`. Its transcript so far is returned for
    /// the scrollback. A row that is not a live durable member changes
    /// nothing.
    pub(crate) fn switch_in(&mut self, roster: &SessionMembers, id: u64) -> Vec<String> {
        let Some(row) = roster.row(id).filter(|row| row.state.is_live()) else {
            return Vec::new();
        };
        let Some(name) = durable_name(&row.role) else {
            return Vec::new();
        };
        let (lines, seen) = roster.log_since(id, 0);
        let name = name.to_string();
        let mut out = vec![format!("── typing to {name}; its transcript follows ──")];
        out.extend(lines.iter().map(|line| shown(&name, line)));
        self.0 = Some(Seat { id, name, seen });
        out
    }

    /// Give the prompt back to `main`. The note to show, or `None` when it
    /// already was.
    pub(crate) fn switch_out(&mut self) -> Option<String> {
        self.0
            .take()
            .map(|seat| format!("── back to main; {} keeps running ──", seat.name))
    }

    /// An exit leaves the session from either seat. Commands stay with the
    /// session, and other lines go to the selected member.
    pub(crate) fn route(&mut self, flock: Option<&dyn MemberInbox>, line: &str) -> Routed {
        let task = crate::chat::operator_task(line);
        if matches!(task.as_str(), "exit" | "quit" | "/exit" | "/quit") {
            return Routed::Exit;
        }
        // A line the session reads as a command — `/…` or a `!cmd` bang —
        // stays the session's: it is how the operator stops this member,
        // leaves it, or runs a host command on main, and it is never text
        // for the member (`hand_over` applies the `/` half of this test).
        if crate::chat::is_command(&task) {
            return Routed::Main;
        }
        let Some(seat) = self.0.take() else {
            return Routed::Main;
        };
        if flock.is_some_and(|inbox| {
            inbox.deliver(MemberLine {
                member: seat.id,
                text: line,
            })
        }) {
            self.0 = Some(seat);
            Routed::Sent
        } else {
            Routed::Gone(seat)
        }
    }

    /// New lines of the transcript, for the scrollback; and the note when the
    /// sub-agent has ended and the prompt went back to `main`.
    pub(crate) fn news(&mut self, roster: &SessionMembers) -> Vec<String> {
        let Some(seat) = &mut self.0 else {
            return Vec::new();
        };
        // Read state first. A member that finishes during this poll gets
        // another draw to deliver its last lines before we drop the seat.
        let live = roster.row(seat.id).is_some_and(|row| row.state.is_live());
        let mut out = seat.unread(roster);
        if !live {
            out.push(format!("── {} has ended; back to main ──", seat.name));
            self.0 = None;
        }
        out
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use newt_core::agentic::flock::{Flock, FlockLauncher, MemberAuthority};
    use newt_core::agentic::roster::{Member, MemberState, Roster};
    use std::sync::{Arc, Mutex};
    use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};

    #[derive(Default)]
    pub(crate) struct Fake {
        pub(crate) held: Mutex<
            Vec<(
                Member,
                UnboundedReceiver<newt_core::agentic::flock::Delivery>,
            )>,
        >,
    }
    impl FlockLauncher for Fake {
        fn launch(
            &self,
            _: &str,
            member: Member,
            _: &MemberAuthority,
        ) -> Result<UnboundedSender<newt_core::agentic::flock::Delivery>, String> {
            let (tx, rx) = unbounded_channel();
            self.held.lock().unwrap().push((member, rx));
            Ok(tx)
        }
    }

    pub(crate) fn setup() -> (Arc<Roster>, Flock, Arc<Fake>) {
        let roster = Roster::new(Arc::new(|| std::time::Duration::ZERO));
        let fake = Arc::new(Fake::default());
        (roster.clone(), Flock::new(roster, fake.clone()), fake)
    }

    pub(crate) fn seat_member(switch: &mut Switch) -> Flock {
        let (roster, flock, _) = setup();
        let members = SessionMembers::new(roster.clone());
        flock
            .start(Some("a"), &crate::commands::flock::test_authority())
            .unwrap();
        switch.switch_in(&members, flock.id_of("a").unwrap());
        assert_eq!(switch.name(), Some("a"));
        flock
    }

    #[test]
    fn only_a_whole_exit_line_leaves_the_session_from_either_seat() {
        let mut switch = Switch::default();
        for line in ["exit", "quit", "/quit", "  /exit  "] {
            assert_eq!(switch.route(None, line), Routed::Exit);
        }
        let flock = seat_member(&mut switch);
        for line in ["exit", "quit", "/quit", "  /exit  "] {
            assert_eq!(switch.route(Some(&flock), line), Routed::Exit);
        }
        assert_eq!(switch.route(Some(&flock), "/exit --help"), Routed::Main);
        for line in ["quit doing that", "exit code 2?"] {
            assert_eq!(switch.route(Some(&flock), line), Routed::Sent);
        }
    }

    #[test]
    fn typed_lines_go_to_main_until_switched_in_then_only_to_the_member() {
        let (roster, flock, fake) = setup();
        let members = SessionMembers::new(roster.clone());
        flock
            .start(Some("a"), &crate::commands::flock::test_authority())
            .unwrap();
        let id = flock.id_of("a").unwrap();
        let mut switch = Switch::default();
        assert_eq!(switch.route(Some(&flock), "hi"), Routed::Main);
        let intro = switch.switch_in(&members, id);
        assert!(intro[0].contains("typing to a"));
        assert_eq!(switch.route(Some(&flock), "hello"), Routed::Sent);
        assert_eq!(
            fake.held.lock().unwrap()[0].1.try_recv().unwrap().text(),
            "hello"
        );
        assert!(switch.switch_out().unwrap().contains("a keeps running"));
        assert_eq!(switch.route(Some(&flock), "hi"), Routed::Main);
        assert!(fake.held.lock().unwrap()[0].1.try_recv().is_err());
    }

    /// #3569 review: while switched in, a slash line is `main`'s (so
    /// `/flock stop` still works) and a plain line is the member's.
    #[test]
    fn while_switched_in_a_slash_line_is_mains_and_a_plain_line_is_the_members() {
        let (roster, flock, fake) = setup();
        let members = SessionMembers::new(roster.clone());
        flock
            .start(Some("a"), &crate::commands::flock::test_authority())
            .unwrap();
        let id = flock.id_of("a").unwrap();
        let mut switch = Switch::default();
        switch.switch_in(&members, id);
        assert_eq!(switch.route(Some(&flock), "/flock stop a"), Routed::Main);
        assert_eq!(switch.route(Some(&flock), "  /help"), Routed::Main);
        assert!(fake.held.lock().unwrap()[0].1.try_recv().is_err());
        assert_eq!(switch.route(Some(&flock), "plain words"), Routed::Sent);
        assert_eq!(
            fake.held.lock().unwrap()[0].1.try_recv().unwrap().text(),
            "plain words"
        );
        assert_eq!(switch.name(), Some("a"), "still switched in");
    }

    /// #3600: while switched in, a bang line (`!cmd`) is `main`'s so
    /// the host command runs on main's bang handler, never the member's model.
    #[test]
    fn while_switched_in_a_bang_line_is_mains_not_the_members() {
        let (roster, flock, fake) = setup();
        let members = SessionMembers::new(roster.clone());
        flock
            .start(Some("a"), &crate::commands::flock::test_authority())
            .unwrap();
        let id = flock.id_of("a").unwrap();
        let mut switch = Switch::default();
        switch.switch_in(&members, id);
        assert_eq!(switch.route(Some(&flock), "!date"), Routed::Main);
        assert!(fake.held.lock().unwrap()[0].1.try_recv().is_err());
    }

    #[test]
    fn a_step_member_is_never_switched_into() {
        let (roster, _flock, _fake) = setup();
        let members = SessionMembers::new(roster.clone());
        let step = roster.start("coder", None, "step 1");
        let mut switch = Switch::default();
        assert!(switch.switch_in(&members, step.id()).is_empty());
        assert_eq!(switch.name(), None);
    }

    #[test]
    fn the_transcript_is_committed_once_and_then_only_what_is_new() {
        let (roster, flock, fake) = setup();
        let members = SessionMembers::new(roster.clone());
        flock
            .start(Some("a"), &crate::commands::flock::test_authority())
            .unwrap();
        let id = flock.id_of("a").unwrap();
        flock.send(id, "first").unwrap();
        let mut switch = Switch::default();
        let intro = switch.switch_in(&members, id);
        assert_eq!(intro[1], "a ▸ you: first");
        assert!(switch.news(&members).is_empty());
        fake.held.lock().unwrap()[0].0.say("answer");
        assert_eq!(
            switch.news(&members),
            ["a ▸ ── member said ──", "a ▸ │ answer"]
        );
        assert!(switch.news(&members).is_empty());
    }

    /// #3809. The mounted prompt has already shown each accepted line.
    /// The live log still owes the operator all replies, even one quoting
    /// their words. Reopening the member shows its complete transcript.
    #[test]
    fn a_live_member_does_not_echo_the_accepted_prompt_twice() {
        let (roster, flock, fake) = setup();
        let members = SessionMembers::new(roster.clone());
        flock
            .start(Some("a"), &crate::commands::flock::test_authority())
            .unwrap();
        let id = flock.id_of("a").unwrap();
        let mut switch = Switch::default();
        switch.switch_in(&members, id);
        fake.held.lock().unwrap()[0].0.say("before");
        assert_eq!(switch.route(Some(&flock), "hello"), Routed::Sent);
        fake.held.lock().unwrap()[0].0.say("you: hello");
        assert_eq!(
            switch.news(&members),
            [
                "a ▸ ── member said ──",
                "a ▸ │ before",
                "a ▸ ── member said ──",
                "a ▸ │ you: hello",
            ]
        );
        assert!(switch.news(&members).is_empty());
        assert!(switch.switch_out().is_some());
        let replay = switch.switch_in(&members, id);
        assert_eq!(replay[3], "a ▸ you: hello");
        assert_eq!(replay[5], "a ▸ │ you: hello");
    }

    #[test]
    fn a_member_answer_cannot_pose_as_the_operator_in_the_scrollback() {
        let (roster, flock, fake) = setup();
        let members = SessionMembers::new(roster.clone());
        flock
            .start(Some("a"), &crate::commands::flock::test_authority())
            .unwrap();
        let id = flock.id_of("a").unwrap();
        flock.send(id, "first").unwrap();
        let mut switch = Switch::default();
        switch.switch_in(&members, id);
        fake.held.lock().unwrap()[0].0.say("you: first");
        let news = switch.news(&members);
        assert_eq!(news, ["a ▸ ── member said ──", "a ▸ │ you: first"]);
    }

    #[test]
    fn a_member_that_ends_returns_the_prompt_to_main_instead_of_swallowing_lines() {
        let (roster, flock, fake) = setup();
        let members = SessionMembers::new(roster.clone());
        flock
            .start(Some("a"), &crate::commands::flock::test_authority())
            .unwrap();
        let id = flock.id_of("a").unwrap();
        let mut switch = Switch::default();
        switch.switch_in(&members, id);
        let (member, _rx) = fake.held.lock().unwrap().pop().unwrap();
        member.say("last reply");
        member.finish(MemberState::Stopped, "stopped");
        assert_eq!(
            switch.news(&members),
            [
                "a ▸ ── member said ──",
                "a ▸ │ last reply",
                "── a has ended; back to main ──",
            ]
        );
        assert!(switch.news(&members).is_empty());
        assert_eq!(switch.route(Some(&flock), "hi"), Routed::Main);
    }

    #[test]
    fn a_line_to_a_member_that_vanished_is_not_lost_to_the_void() {
        let (roster, flock, fake) = setup();
        let members = SessionMembers::new(roster.clone());
        flock
            .start(Some("a"), &crate::commands::flock::test_authority())
            .unwrap();
        let id = flock.id_of("a").unwrap();
        let mut switch = Switch::default();
        switch.switch_in(&members, id);
        let (member, _rx) = fake.held.lock().unwrap().pop().unwrap();
        member.finish(MemberState::Stopped, "stopped");
        let Routed::Gone(ended) = switch.route(Some(&flock), "hi") else {
            panic!("the member has vanished");
        };
        assert_eq!(
            ended.handoff(None),
            ["a is no longer running; the prompt is main's again"]
        );
        assert_eq!(switch.name(), None);
    }

    /// #3809. Enter can beat the next draw after a member's final reply.
    /// Returning to main used to discard that reply along with the seat.
    #[test]
    fn rejected_delivery_preserves_the_unread_reply_before_handoff() {
        let (roster, flock, fake) = setup();
        let members = SessionMembers::new(roster);
        flock
            .start(Some("a"), &crate::commands::flock::test_authority())
            .unwrap();
        let id = flock.id_of("a").unwrap();
        let mut switch = Switch::default();
        switch.switch_in(&members, id);
        let (member, mut inbox) = fake.held.lock().unwrap().pop().unwrap();
        member.say("already shown");
        assert_eq!(
            switch.news(&members),
            ["a ▸ ── member said ──", "a ▸ │ already shown"]
        );
        assert_eq!(switch.route(Some(&flock), "first"), Routed::Sent);
        assert_eq!(inbox.try_recv().unwrap().text(), "first");
        member.say("last reply");
        member.finish(MemberState::Stopped, "stopped");
        let Routed::Gone(ended) = switch.route(Some(&flock), "late") else {
            panic!("the member ended before Enter");
        };
        assert_eq!(
            ended.handoff(Some(&members)),
            [
                "a ▸ ── member said ──",
                "a ▸ │ last reply",
                "a is no longer running; the prompt is main's again",
            ]
        );
        assert_eq!(switch.name(), None);
        assert!(inbox.try_recv().is_err());
        assert!(switch.news(&members).is_empty());
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 23:07 EST | Date: 2026-12-27
