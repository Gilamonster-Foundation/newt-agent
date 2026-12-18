//! What the operator submitted that no `ReadLine` has taken yet.
//!
//! A line typed while a turn runs used to wait here until the turn ended,
//! however long that took (#3772). It is now also offered to the session's
//! steering inbox, so the agent reads it at its next round. The line stays
//! here as well until the agent has read it: a turn that ends first leaves it
//! as the next prompt, in the order it was typed.

use std::collections::VecDeque;
use std::sync::Arc;

use newt_core::agentic::{Rev, SessionSteeringInbox, SteeringInbox as _};

#[derive(Default)]
pub(super) struct Backlog {
    /// Each line, and its inbox handle while the agent may still read it.
    lines: VecDeque<(String, Option<Rev>)>,
    steering: Option<Arc<SessionSteeringInbox>>,
}

impl Backlog {
    /// The session's inbox. Without one every line waits for a `ReadLine`.
    pub(super) fn lend(&mut self, inbox: Arc<SessionSteeringInbox>) {
        self.steering = Some(inbox);
    }

    /// Queue a line. While a turn runs, text for the model is offered to the
    /// agent too. A command or a blank line is the session's to read, never
    /// the model's, so it only waits.
    pub(super) fn push(&mut self, line: String, turn_running: bool) {
        let task = crate::chat::operator_task(&line);
        let steers = turn_running && !task.is_empty() && !crate::chat::is_command(&task);
        let rev = self
            .steering
            .as_ref()
            .filter(|_| steers)
            .map(|inbox| inbox.submit(line.clone()));
        self.lines.push_back((line, rev));
    }

    /// How many lines still wait, after dropping what the agent has read.
    pub(super) fn waiting(&mut self) -> usize {
        if let Some(inbox) = &self.steering {
            self.lines
                .retain(|(_, rev)| rev.is_none_or(|rev| inbox.is_queued(rev)));
        }
        self.lines.len()
    }

    /// No turn is reading the inbox now: take back what the agent never read.
    /// One drain decides which lines those are, so a line is never both read
    /// by the agent and kept here.
    pub(super) fn reclaim(&mut self) {
        let Some(inbox) = &self.steering else { return };
        // The agent reads everything queued at once, so the unread lines are
        // the newest of those offered.
        let mut unread = inbox.drain_for_round().len();
        for (_, rev) in self.lines.iter_mut().rev() {
            if rev.is_some() && unread > 0 {
                unread -= 1;
                *rev = None;
            }
        }
        self.lines.retain(|(_, rev)| rev.is_none());
    }

    /// The next line for a `ReadLine`.
    pub(super) fn pop(&mut self) -> Option<String> {
        self.reclaim();
        self.lines.pop_front().map(|(line, _)| line)
    }

    /// The operator is leaving: nothing queued may run, here or in the turn.
    pub(super) fn clear(&mut self) {
        self.reclaim();
        self.lines.clear();
    }

    pub(super) fn len(&self) -> usize {
        self.lines.len()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lent() -> (Backlog, Arc<SessionSteeringInbox>) {
        let inbox = Arc::new(SessionSteeringInbox::new());
        let mut backlog = Backlog::default();
        backlog.lend(Arc::clone(&inbox));
        (backlog, inbox)
    }

    #[test]
    fn a_line_typed_mid_turn_is_the_agents_at_its_next_round() {
        let (mut backlog, inbox) = lent();
        backlog.push("use drop, not shutdown".into(), true);
        assert_eq!(backlog.waiting(), 1, "it waits until the agent reads it");

        assert_eq!(inbox.drain_for_round(), ["use drop, not shutdown"]);
        assert_eq!(backlog.waiting(), 0, "read by the agent, it waits no more");
        assert_eq!(backlog.pop(), None, "and is not the next prompt as well");
    }

    #[test]
    fn what_the_turn_never_read_is_the_next_prompt_in_the_order_typed() {
        let (mut backlog, inbox) = lent();
        backlog.push("read mid-turn".into(), true);
        assert_eq!(inbox.drain_for_round().len(), 1);
        backlog.push("first".into(), true);
        backlog.push("/status".into(), true);
        backlog.push("second".into(), true);

        backlog.reclaim();
        assert_eq!(inbox.pending(), 0, "a later turn must not read them too");
        assert_eq!(backlog.pop().as_deref(), Some("first"));
        assert_eq!(backlog.pop().as_deref(), Some("/status"));
        assert_eq!(backlog.pop().as_deref(), Some("second"));
        assert_eq!(backlog.pop(), None);
    }

    #[test]
    fn a_command_or_a_blank_line_is_never_offered_to_the_model() {
        let (mut backlog, inbox) = lent();
        for line in ["/model other", "! ls", "   "] {
            backlog.push(line.into(), true);
        }
        assert_eq!(inbox.pending(), 0);
        assert_eq!(backlog.waiting(), 3);
    }

    #[test]
    fn a_line_typed_with_no_turn_running_only_waits() {
        let (mut backlog, inbox) = lent();
        backlog.push("typed while a command ran".into(), false);
        assert_eq!(inbox.pending(), 0);
        assert_eq!(backlog.pop().as_deref(), Some("typed while a command ran"));
    }

    #[test]
    fn without_an_inbox_every_line_waits_for_a_read() {
        let mut backlog = Backlog::default();
        backlog.push("a".into(), true);
        backlog.push("b".into(), true);
        assert_eq!(backlog.waiting(), 2);
        backlog.reclaim();
        assert_eq!(backlog.pop().as_deref(), Some("a"));
        assert_eq!(backlog.pop().as_deref(), Some("b"));
    }

    #[test]
    fn leaving_empties_the_inbox_as_well() {
        let (mut backlog, inbox) = lent();
        backlog.push("never mind".into(), true);
        backlog.clear();
        assert!(backlog.is_empty());
        assert_eq!(
            inbox.pending(),
            0,
            "the turn being stopped must not read it"
        );
    }
}
