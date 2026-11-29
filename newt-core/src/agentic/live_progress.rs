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
//! [`LiveToolOutput`](super::LiveToolOutput): with no watcher installed every
//! call here returns at once. It is installed per turn thread ([`scoped`])
//! because the read it observes sits several calls below anything that holds
//! the turn's context, and the driver's turn thread polls that read itself.
//!
//! A watcher runs on the turn thread, inside the read of the reply. It must
//! return at once: record and go.

use std::cell::RefCell;
use std::sync::Arc;

/// Hears a turn's traffic with the model.
pub trait LiveProgress: Send + Sync {
    /// A request went to the model; its reply has not started.
    fn requested(&self);
    /// Part of a reply arrived. `text` is what it said when the wire's stream
    /// could be read for that, and empty when not (a tool call being written,
    /// or a wire this does not parse). `reasoning` tells the model's thinking
    /// from its answer.
    fn received(&self, reasoning: bool, text: &str);
}

thread_local! {
    static WATCHER: RefCell<Option<Arc<dyn LiveProgress>>> = const { RefCell::new(None) };
}

/// Puts back the watcher this thread had before [`scoped`].
#[must_use = "the watcher is removed when this is dropped"]
pub struct Scoped {
    previous: Option<Arc<dyn LiveProgress>>,
    _thread_bound: std::marker::PhantomData<*const ()>,
}

impl Drop for Scoped {
    fn drop(&mut self) {
        let previous = self.previous.take();
        WATCHER.with(|slot| *slot.borrow_mut() = previous);
    }
}

/// Install `watcher` on this thread until the returned guard drops.
pub fn scoped(watcher: Option<Arc<dyn LiveProgress>>) -> Scoped {
    Scoped {
        previous: WATCHER.with(|slot| slot.replace(watcher)),
        _thread_bound: std::marker::PhantomData,
    }
}

fn watcher() -> Option<Arc<dyn LiveProgress>> {
    // Cloned out of the slot, so a watcher that reaches this module again
    // cannot find the slot borrowed.
    WATCHER.with(|slot| slot.borrow().clone())
}

/// A request is going to the model.
pub(crate) fn requested() {
    if let Some(watcher) = watcher() {
        watcher.requested();
    }
}

/// Part of a reply arrived on a wire that reads its own stream.
pub(crate) fn received(reasoning: bool, text: &str) {
    if let Some(watcher) = watcher() {
        watcher.received(reasoning, text);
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
/// model writes inline in its reply (`<think>…</think>`) is told apart the
/// way the loop tells it apart ([`ThinkFilter`](crate::reasoning::ThinkFilter)).
pub(crate) struct Relay {
    watcher: Option<Arc<dyn LiveProgress>>,
    carry: Vec<u8>,
    stream: super::openai_sse::SseAccumulator,
    think: crate::reasoning::ThinkFilter,
}

impl Relay {
    /// A relay to this thread's watcher, for a reply that `succeeded`. One
    /// for a refusal or an error does nothing: its body is not the model at
    /// work, and a backend still loading answers a retry storm of them.
    pub(crate) fn new(succeeded: bool) -> Self {
        Self {
            watcher: watcher().filter(|_| succeeded),
            carry: Vec::new(),
            stream: super::openai_sse::SseAccumulator::new(),
            think: crate::reasoning::ThinkFilter::new(),
        }
    }

    /// One raw chunk of the reply, as it arrived.
    pub(crate) fn chunk(&mut self, bytes: &[u8]) {
        use super::openai_sse::StreamAction;
        let Some(watcher) = &self.watcher else {
            return;
        };
        let mut shown = false;
        let mut say = |reasoning: bool, text: &str| {
            if !text.is_empty() {
                shown = true;
                watcher.received(reasoning, text);
            }
        };
        for action in self
            .stream
            .feed(&super::decode_chunk(&mut self.carry, bytes))
        {
            match action {
                StreamAction::TextDelta(text) => {
                    let (reply, reasoning) = self.think.feed_split(&text);
                    say(true, &reasoning);
                    say(false, &reply);
                }
                StreamAction::ReasoningDelta(text) => say(true, &text),
            }
        }
        if !shown {
            // Bytes arrived that say nothing to show: a tool call being
            // written, or half of a line. The member is heard from; what it
            // is doing has not changed.
            watcher.received(false, "");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Heard(Mutex<Vec<String>>);

    impl LiveProgress for Heard {
        fn requested(&self) {
            self.0.lock().unwrap().push("requested".to_string());
        }
        fn received(&self, reasoning: bool, text: &str) {
            let kind = if reasoning { "thinking" } else { "reply" };
            self.0.lock().unwrap().push(format!("{kind}:{text}"));
        }
    }

    fn installed() -> (Arc<Heard>, Scoped) {
        let heard = Arc::new(Heard::default());
        let guard = scoped(Some(Arc::clone(&heard) as Arc<dyn LiveProgress>));
        (heard, guard)
    }

    /// A reply's stream arrives in chunks cut anywhere: inside an
    /// event-stream line and inside a character. What the watcher hears is
    /// the text as sent, reasoning apart from the answer.
    #[test]
    fn a_stream_cut_anywhere_reaches_the_watcher_whole_and_in_order() {
        let (heard, _guard) = installed();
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
        let said: Vec<String> = heard
            .0
            .lock()
            .unwrap()
            .iter()
            .filter(|said| *said != "reply:")
            .cloned()
            .collect();
        assert_eq!(said, ["thinking:find it", "reply:caf\u{e9} ", "reply:done"]);
    }

    /// Bytes that show nothing are still heard: a tool call being written
    /// arrives as such chunks.
    #[test]
    fn a_chunk_that_shows_nothing_is_still_heard() {
        let (heard, _guard) = installed();
        let mut relay = Relay::new(true);
        relay.chunk(b"data: {\"choices\":[{\"delta\":{\"tool_calls\":[]}}]}\n\n");
        assert_eq!(*heard.0.lock().unwrap(), ["reply:"]);
    }

    /// An error is not the model at work: a backend still loading its model
    /// answers each retry with one, and a member waiting on it must not read
    /// as writing.
    #[test]
    fn a_failed_reply_is_not_heard() {
        let (heard, _guard) = installed();
        Relay::new(false).chunk(b"{\"error\":{\"message\":\"Loading model\"}}");
        assert!(heard.0.lock().unwrap().is_empty());
    }

    /// Reasoning written inline in the reply is reasoning, as the loop reads it.
    #[test]
    fn inline_reasoning_is_heard_as_reasoning() {
        let (heard, _guard) = installed();
        let mut relay = Relay::new(true);
        relay.chunk(
            b"data: {\"choices\":[{\"delta\":{\"content\":\"<think>plan it</think>Done.\"}}]}\n\n",
        );
        assert_eq!(
            *heard.0.lock().unwrap(),
            ["thinking:plan it", "reply:Done."]
        );
    }

    #[test]
    fn with_no_watcher_nothing_is_heard_and_a_scope_puts_the_previous_one_back() {
        let (outer, _outer_guard) = installed();
        {
            let _none = scoped(None);
            requested();
            Relay::new(true).chunk(b"data: {\"choices\":[{\"delta\":{\"content\":\"x\"}}]}\n\n");
        }
        assert!(outer.0.lock().unwrap().is_empty());
        requested();
        received(true, "back");
        assert_eq!(*outer.0.lock().unwrap(), ["requested", "thinking:back"]);
    }
}
