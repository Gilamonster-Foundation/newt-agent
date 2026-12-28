//! What a turn is doing while it runs, for a watcher that is not this
//! process's own terminal (#3370).
//!
//! A shepherd member runs with no terminal. Between two tool calls its
//! shepherd heard nothing from it, so a model spending minutes on a reply
//! looked exactly like one that had hung. A watcher installed here hears each
//! request go to the model, and the reply as it arrives on a wire that
//! streams it: chat completions, read here, and the Anthropic wire, which
//! reads its own stream. An Ollama or Responses reply arrives whole, so there
//! the watcher hears it only once it has been written.
//!
//! Renderer-neutral and absent by default, like
//! [`LiveOutput`](super::LiveOutput): with no watcher installed every
//! call here returns at once. It is installed per turn thread ([`scoped`])
//! because the read it observes sits several calls below anything that holds
//! the turn's context, and the driver's turn thread polls that read itself.
//!
//! A watcher runs on the turn thread, inside the read of the reply. It must
//! return at once: record and go.

use std::cell::RefCell;
use std::sync::Arc;

/// Which part of a reply some text is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    /// The model's thinking.
    Reasoning,
    /// Its answer.
    Reply,
    /// A tool call it is writing: the tool's name, then its arguments.
    Call,
}

/// Hears a turn's traffic with the model.
pub trait LiveProgress: Send + Sync {
    /// A request went to the model; its reply has not started.
    fn requested(&self);
    /// Part of a reply arrived, and this is what it said. Never empty.
    fn received(&self, part: Part, text: &str);
    /// Bytes of a reply arrived that show nothing: half of a line, a
    /// keep-alive. The model is at work; what it is doing has not changed.
    fn heard(&self);
}

/// What [`scoped`] installs: the watcher, and how this turn's replies read.
#[derive(Clone)]
struct Installed {
    watcher: Arc<dyn LiveProgress>,
    /// The backend declares that a reply opens with its reasoning, closed by
    /// `</think>` (#528), which is how the loop reads it too.
    leading_reasoning: bool,
}

thread_local! {
    static WATCHER: RefCell<Option<Installed>> = const { RefCell::new(None) };
}

/// Puts back the watcher this thread had before [`scoped`].
#[must_use = "the watcher is removed when this is dropped"]
pub struct Scoped {
    previous: Option<Installed>,
    _thread_bound: std::marker::PhantomData<*const ()>,
}

impl Drop for Scoped {
    fn drop(&mut self) {
        let previous = self.previous.take();
        WATCHER.with(|slot| *slot.borrow_mut() = previous);
    }
}

/// Install `watcher` on this thread until the returned guard drops, for a
/// turn whose backend does or does not declare `leading_reasoning`.
pub fn scoped(watcher: Option<Arc<dyn LiveProgress>>, leading_reasoning: bool) -> Scoped {
    let installed = watcher.map(|watcher| Installed {
        watcher,
        leading_reasoning,
    });
    Scoped {
        previous: WATCHER.with(|slot| slot.replace(installed)),
        _thread_bound: std::marker::PhantomData,
    }
}

fn installed() -> Option<Installed> {
    // Cloned out of the slot, so a watcher that reaches this module again
    // cannot find the slot borrowed.
    WATCHER.with(|slot| slot.borrow().clone())
}

/// A request is going to the model.
pub(crate) fn requested() {
    if let Some(installed) = installed() {
        installed.watcher.requested();
    }
}

/// Part of a reply arrived on a wire that reads its own stream.
pub(crate) fn received(part: Part, text: &str) {
    if let Some(installed) = installed().filter(|_| !text.is_empty()) {
        installed.watcher.received(part, text);
    }
}

/// Bytes arrived on a wire that reads its own stream, showing nothing.
pub(crate) fn heard() {
    if let Some(installed) = installed() {
        installed.watcher.heard();
    }
}

/// Bytes of a stream as text, a character cut between two chunks carried in
/// `carry` to the next: what a watcher shows of a command's output as well.
pub fn decode_text(carry: &mut Vec<u8>, bytes: &[u8]) -> String {
    super::decode_chunk(carry, bytes)
}

/// One reply's stream, read for the watcher as it arrives. A character cut
/// between two chunks is carried to the next, and so is an event-stream line
/// ([`SseAccumulator`](super::openai_sse::SseAccumulator)). Reasoning a
/// model writes inline in its reply is told apart the way the loop tells it
/// apart ([`ThinkFilter`](crate::reasoning::ThinkFilter)), including a
/// declared backend's leading block, which is shown as it arrives.
pub(crate) struct Relay {
    watcher: Option<Arc<dyn LiveProgress>>,
    carry: Vec<u8>,
    stream: super::openai_sse::SseAccumulator,
    think: crate::reasoning::ThinkFilter,
    /// How much of a leading block was shown before its closer arrived.
    shown: usize,
}

impl Relay {
    /// A relay to this thread's watcher, for a reply that `succeeded`. One
    /// for a refusal or an error does nothing: its body is not the model at
    /// work, and a backend still loading answers a retry storm of them.
    pub(crate) fn new(succeeded: bool) -> Self {
        let installed = installed().filter(|_| succeeded);
        let think = if installed.as_ref().is_some_and(|i| i.leading_reasoning) {
            crate::reasoning::ThinkFilter::with_leading_reasoning()
        } else {
            crate::reasoning::ThinkFilter::new()
        };
        Self {
            watcher: installed.map(|installed| installed.watcher),
            carry: Vec::new(),
            stream: super::openai_sse::SseAccumulator::new(),
            think,
            shown: 0,
        }
    }

    /// One raw chunk of the reply, as it arrived.
    pub(crate) fn chunk(&mut self, bytes: &[u8]) {
        use super::openai_sse::StreamAction;
        let Some(watcher) = &self.watcher else {
            return;
        };
        let mut shown = false;
        let mut say = |part: Part, text: &str| {
            if !text.is_empty() {
                shown = true;
                watcher.received(part, text);
            }
        };
        for action in self
            .stream
            .feed(&super::decode_chunk(&mut self.carry, bytes))
        {
            match action {
                StreamAction::TextDelta(text) => {
                    let (reply, reasoning) = self.think.feed_split(&text);
                    // The filter holds a leading block until its closer
                    // proves it reasoning; it is shown as reasoning as it
                    // arrives, and only its unshown rest once it closes.
                    let provisional = self.think.provisional();
                    if reasoning.is_empty() {
                        say(
                            Part::Reasoning,
                            provisional.get(self.shown..).unwrap_or_default(),
                        );
                        self.shown = provisional.len();
                    } else {
                        say(
                            Part::Reasoning,
                            reasoning.get(self.shown..).unwrap_or_default(),
                        );
                        self.shown = 0;
                    }
                    say(Part::Reply, &reply);
                }
                StreamAction::ReasoningDelta(text) => say(Part::Reasoning, &text),
                StreamAction::CallDelta(text) => say(Part::Call, &text),
            }
        }
        if !shown {
            // Bytes arrived that say nothing to show: half of a line, a
            // keep-alive. The member is heard from; what it is doing has not
            // changed.
            watcher.heard();
        }
    }
}

/// A watcher that writes down what it hears, for tests here and in the
/// modules that report to one.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct Heard(std::sync::Mutex<Vec<String>>);

#[cfg(test)]
impl Heard {
    /// What it heard, beats left out.
    pub(crate) fn said(&self) -> Vec<String> {
        self.all()
            .into_iter()
            .filter(|said| said != "heard")
            .collect()
    }

    /// What it heard, beats included.
    pub(crate) fn all(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

#[cfg(test)]
impl LiveProgress for Heard {
    fn requested(&self) {
        self.0.lock().unwrap().push("requested".to_string());
    }
    fn received(&self, part: Part, text: &str) {
        let kind = match part {
            Part::Reasoning => "thinking",
            Part::Reply => "reply",
            Part::Call => "call",
        };
        self.0.lock().unwrap().push(format!("{kind}:{text}"));
    }
    fn heard(&self) {
        self.0.lock().unwrap().push("heard".to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn installed(leading_reasoning: bool) -> (Arc<Heard>, Scoped) {
        let heard = Arc::new(Heard::default());
        let guard = scoped(
            Some(Arc::clone(&heard) as Arc<dyn LiveProgress>),
            leading_reasoning,
        );
        (heard, guard)
    }

    fn content(text: &str) -> String {
        format!(
            "data: {}\n\n",
            serde_json::json!({"choices": [{"delta": {"content": text}}]})
        )
    }

    /// A reply's stream arrives in chunks cut anywhere: inside an
    /// event-stream line and inside a character. What the watcher hears is
    /// the text as sent, reasoning apart from the answer.
    #[test]
    fn a_stream_cut_anywhere_reaches_the_watcher_whole_and_in_order() {
        let (heard, _guard) = installed(false);
        let body = concat!(
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"find it\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"caf\u{e9} \"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"done\"}}]}\n\n",
            "data: [DONE]\n\n",
        )
        .as_bytes();
        let mut relay = Relay::new(true);
        // Cut inside the `é`, which is two bytes.
        let cut = body.windows(2).position(|w| w == [0xc3, 0xa9]).unwrap() + 1;
        for part in [&body[..17], &body[17..cut], &body[cut..]] {
            relay.chunk(part);
        }
        assert_eq!(
            heard.said(),
            ["thinking:find it", "reply:caf\u{e9} ", "reply:done"]
        );
    }

    /// Bytes that show nothing are still heard, and only heard.
    #[test]
    fn a_chunk_that_shows_nothing_is_still_heard() {
        let (heard, _guard) = installed(false);
        let mut relay = Relay::new(true);
        relay.chunk(b": keep-alive\n\n");
        relay.chunk(b"data: {\"choices\":[{\"delta\":{\"role\":\"assistant\"}}]}\n\n");
        assert_eq!(heard.all(), ["heard", "heard"]);
    }

    /// A tool call being written is part of the reply: its name, then its
    /// arguments as they arrive.
    #[test]
    fn a_tool_call_is_heard_as_it_is_written() {
        let (heard, _guard) = installed(false);
        let mut relay = Relay::new(true);
        for delta in [
            serde_json::json!({"tool_calls": [{"index": 0, "id": "c1", "type": "function",
                "function": {"name": "write_file", "arguments": ""}}]}),
            serde_json::json!({"tool_calls": [{"index": 0, "function": {"arguments": "{\"path\":"}}]}),
        ] {
            relay.chunk(
                format!(
                    "data: {}\n\n",
                    serde_json::json!({"choices": [{"delta": delta}]})
                )
                .as_bytes(),
            );
        }
        assert_eq!(heard.all(), ["call:write_file ", "call:{\"path\":"]);
    }

    /// An error is not the model at work: a backend still loading its model
    /// answers each retry with one, and a member waiting on it must not read
    /// as writing.
    #[test]
    fn a_failed_reply_is_not_heard() {
        let (heard, _guard) = installed(false);
        Relay::new(false).chunk(b"{\"error\":{\"message\":\"Loading model\"}}");
        assert!(heard.all().is_empty());
    }

    /// Reasoning written inline in the reply is reasoning, as the loop reads it.
    #[test]
    fn inline_reasoning_is_heard_as_reasoning() {
        let (heard, _guard) = installed(false);
        let mut relay = Relay::new(true);
        relay.chunk(content("<think>plan it</think>Done.").as_bytes());
        assert_eq!(heard.said(), ["thinking:plan it", "reply:Done."]);
    }

    /// A backend that declares a leading reasoning block sends it with no
    /// opening tag. It is heard as reasoning as it arrives, not held until
    /// its closer, and each piece is heard once; what follows the closer is
    /// the reply. Undeclared, the same text is all reply, as the loop reads it.
    #[test]
    fn a_declared_leading_block_is_heard_as_reasoning_as_it_arrives() {
        let pieces = ["The user wants", " a fix</th", "ink>Done."];
        let (heard, _guard) = installed(true);
        let mut relay = Relay::new(true);
        for piece in pieces {
            relay.chunk(content(piece).as_bytes());
        }
        assert_eq!(
            heard.said(),
            ["thinking:The user wants", "thinking: a fix", "reply:Done."]
        );
        drop(_guard);

        let (heard, _guard) = installed(false);
        let mut relay = Relay::new(true);
        for piece in pieces {
            relay.chunk(content(piece).as_bytes());
        }
        assert_eq!(
            heard.said().concat(),
            "reply:The user wantsreply: a fix</threply:ink>Done."
        );
    }

    #[test]
    fn with_no_watcher_nothing_is_heard_and_a_scope_puts_the_previous_one_back() {
        let (outer, _outer_guard) = installed(false);
        {
            let _none = scoped(None, false);
            requested();
            heard();
            Relay::new(true).chunk(content("x").as_bytes());
        }
        assert!(outer.all().is_empty());
        requested();
        received(Part::Reasoning, "back");
        received(Part::Reply, "");
        assert_eq!(outer.all(), ["requested", "thinking:back"]);
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:03 EST | Date: 2026-12-25
