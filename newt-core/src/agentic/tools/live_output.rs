//! Shell observer and spinner handoff for tool calls. The producer queue
//! and generation lifetime are shared with non-tool output.

#[cfg(feature = "confine")]
use crate::agentic::LiveOutputRelay;

#[cfg(feature = "confine")]
impl agent_bridle::ShellOutputObserver for LiveOutputRelay {
    fn on_output(
        &self,
        _invocation: agent_bridle::ShellInvocationId,
        stream: agent_bridle::ShellOutputStream,
        chunk: &[u8],
    ) {
        let stream = match stream {
            agent_bridle::ShellOutputStream::Stdout => crate::agentic::LiveOutputStream::Stdout,
            agent_bridle::ShellOutputStream::Stderr => crate::agentic::LiveOutputStream::Stderr,
        };
        self.write(stream, chunk);
    }

    fn on_finish(&self, _invocation: agent_bridle::ShellInvocationId) {
        self.request_finish();
    }
}

// ---------------------------------------------------------------------------
// #1727: the tool spinner, and who owns the row until the first byte
// ---------------------------------------------------------------------------

/// The liveness cue for ONE tool call, and the single hand-off of the
/// terminal's ephemeral row from that cue to the live-output viewport.
///
/// # The gap this closes (#1727)
///
/// The inference spinner is scoped to the model call and gone before a tool
/// runs. During the tool the only writer was [`crate::agentic::LiveOutput`],
/// whose `start` is bookkeeping and whose first paint is the child's **first
/// byte** — so a `gh pr list` waiting on the network, an MCP call, or an
/// `experience_recall` painted nothing at all, and "waiting" was
/// indistinguishable from "hung". This holds the ONE spinner for the whole
/// call instead, so the row is never silent while a tool is in flight.
///
/// # The hand-off
///
/// The spinner paints the bottom row with `\r ESC[K`; the viewport paints a
/// multi-row block from the cursor. They cannot coexist, so the row belongs to
/// the spinner **until the first live chunk**, then to the viewport. That
/// order is not remembered by two cooperating call sites — it is one object,
/// [`SpinnerUntilFirstChunk`], doing both in sequence on the relay's own
/// dispatch thread: yield (erase, release the lease), *then* delegate the
/// write. `start` and `abandon` do NOT yield: a silent child keeps its
/// spinner, and a cancel that never painted has nothing to hand over.
///
/// # Scope
///
/// Held by the funnel for exactly one call and dropped before the result is
/// printed. Nothing inside a tool call leases the row today (member dispatch,
/// offload, MCP: verified, no spinner), so this cannot starve a nested writer;
/// if one appears it gets `None` after `LEASE_WAIT` and the tool spinner stays
/// the liveness cue — a label lost, not liveness. Under `LineCaps::None`
/// (pipe, protocol tier) there is no spinner and [`ToolSpinner::wrap`] returns
/// the caller's sink untouched: **zero bytes**, byte-identical to before.
///
/// The funnel's `Drop` yields explicitly rather than relying on the last `Arc`
/// going away: the wrapped sink is cloned into the relay worker, which may
/// outlive the call by up to `LIVE_OUTPUT_FINISH_WAIT`, and a spinner that
/// lingered that long would paint over the printed result.
pub(super) struct ToolSpinner {
    slot: std::sync::Arc<std::sync::Mutex<Option<crate::tty::Spinner>>>,
}

impl ToolSpinner {
    /// Start the cue for a tool call, or hold nothing when this process may not
    /// own a line. `label` is the tool's presentation name; the elapsed clock
    /// and the interrupt acknowledgment (`interrupting…`) come from the shared
    /// spinner for free.
    pub(super) fn start(label: &str, color: bool) -> Self {
        Self::from_spinner(crate::tty::Spinner::start(
            &format!("{label}…"),
            crate::tty::Sink::Stdout,
            color,
        ))
    }

    /// The seam the tests use to supply a spinner whose caps they chose.
    pub(super) fn from_spinner(spinner: Option<crate::tty::Spinner>) -> Self {
        Self {
            slot: std::sync::Arc::new(std::sync::Mutex::new(spinner)),
        }
    }

    /// Put the hand-off in front of the session's live sink. `None` in, `None`
    /// out; and with no spinner to yield there is nothing to wrap, so the
    /// caller's own `Arc` comes back rather than a do-nothing layer.
    pub(super) fn wrap(
        &self,
        inner: Option<std::sync::Arc<dyn crate::agentic::LiveOutput>>,
    ) -> Option<std::sync::Arc<dyn crate::agentic::LiveOutput>> {
        let inner = inner?;
        if !self.is_live() {
            return Some(inner);
        }
        Some(std::sync::Arc::new(SpinnerUntilFirstChunk {
            inner,
            slot: self.slot.clone(),
        }))
    }

    /// Is the spinner still covering the call?
    pub(super) fn is_live(&self) -> bool {
        self.slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some()
    }

    #[cfg(test)]
    pub(super) fn slot_for_test(
        &self,
    ) -> std::sync::Arc<std::sync::Mutex<Option<crate::tty::Spinner>>> {
        self.slot.clone()
    }
}

impl Drop for ToolSpinner {
    fn drop(&mut self) {
        yield_row(&self.slot);
    }
}

/// Erase and release the spinner, once. Idempotent by construction: the second
/// caller finds the slot empty. `Spinner::finish` erases synchronously under
/// the stdout lock before returning, which is what makes "yield, then paint"
/// an ordering and not a hope.
fn yield_row(slot: &std::sync::Mutex<Option<crate::tty::Spinner>>) {
    let taken = slot
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take();
    if let Some(spinner) = taken {
        spinner.finish();
    }
}

/// See [`ToolSpinner`]. Every method delegates; only `write` yields first.
struct SpinnerUntilFirstChunk {
    inner: std::sync::Arc<dyn crate::agentic::LiveOutput>,
    slot: std::sync::Arc<std::sync::Mutex<Option<crate::tty::Spinner>>>,
}

impl crate::agentic::LiveOutput for SpinnerUntilFirstChunk {
    fn activity_id(&self) -> Option<&str> {
        self.inner.activity_id()
    }

    fn start(&self, generation: u64) {
        self.inner.start(generation);
    }

    fn write(&self, generation: u64, stream: crate::agentic::LiveOutputStream, chunk: &[u8]) {
        yield_row(&self.slot);
        self.inner.write(generation, stream, chunk);
    }

    fn finish(&self, generation: u64) {
        self.inner.finish(generation);
    }

    fn abandon(&self, generation: u64) {
        self.inner.abandon(generation);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The shared fake sink stays in the parent's test mod (the `find`
    // live-stream tests use it too); a child module may reach it.
    use super::super::tests::RecordingLiveOutput;

    // ── #1727: the tool spinner and its hand-off to the live viewport ─────
    //
    // These drive REAL leased spinners (`LineCaps::Own`, the pattern the
    // `tty::spinner` tests set) because the property under test is who owns
    // the ephemeral row — the arbiter's lease — and a fake spinner would prove
    // nothing about that. Serial on the arbiter for the same reason.

    /// A sink that records, at the moment `write` is called, whether the
    /// spinner slot had ALREADY been yielded. This is the load-bearing order:
    /// the spinner's erase must precede the viewport's first paint or the
    /// erase lands on the viewport's row.
    struct OrderProbe {
        slot: std::sync::Arc<std::sync::Mutex<Option<crate::tty::Spinner>>>,
        slot_empty_at_write: std::sync::Mutex<Vec<bool>>,
        events: std::sync::Mutex<Vec<&'static str>>,
    }

    impl crate::agentic::LiveOutput for OrderProbe {
        fn start(&self, _g: u64) {
            self.events.lock().unwrap().push("start");
        }
        fn write(&self, _g: u64, _s: crate::agentic::LiveOutputStream, _c: &[u8]) {
            self.slot_empty_at_write
                .lock()
                .unwrap()
                .push(self.slot.lock().unwrap().is_none());
            self.events.lock().unwrap().push("write");
        }
        fn finish(&self, _g: u64) {
            self.events.lock().unwrap().push("finish");
        }
        fn abandon(&self, _g: u64) {
            self.events.lock().unwrap().push("abandon");
        }
    }

    fn own_spinner(label: &str) -> crate::tty::Spinner {
        crate::tty::Spinner::start_with_caps(
            crate::tty::LineCaps::Own,
            label,
            crate::tty::Sink::Stdout,
            false,
        )
        .expect("Own yields a spinner")
    }

    /// The row is free again ONLY once the spinner is gone: the arbiter is
    /// one-lease, so a second `Own` start succeeding is the proof.
    fn row_is_free() -> bool {
        crate::tty::Spinner::start_with_caps(
            crate::tty::LineCaps::Own,
            "probe…",
            crate::tty::Sink::Stdout,
            false,
        )
        .is_some()
    }

    /// #1727 — the bug: a child that emits nothing showed NOTHING. `start()`
    /// is bookkeeping on every sink; it must not yield the row, so a silent
    /// child keeps its spinner until the tool returns.
    #[serial_test::serial(tty_arbiter)]
    #[test]
    fn a_silent_child_keeps_the_spinner_until_the_tool_returns() {
        let spinner = ToolSpinner::from_spinner(Some(own_spinner("run_command…")));
        let sink = std::sync::Arc::new(RecordingLiveOutput::default());
        let wrapped = spinner
            .wrap(Some(sink.clone()))
            .expect("a live sink is wrapped, not dropped");
        wrapped.start(1);
        assert!(!row_is_free(), "start() must NOT yield the row");
        assert!(spinner.is_live(), "the spinner covers the silent child");
        drop(wrapped);
        assert!(
            spinner.is_live(),
            "the relay worker's clone of the sink dying does not end the spinner; the FUNNEL does"
        );
        drop(spinner);
        assert!(row_is_free(), "the tool returning frees the row");
        assert_eq!(*sink.events.lock().unwrap(), ["start"], "start delegated");
    }

    /// The first live byte hands the row to the viewport — and the spinner is
    /// gone BEFORE the inner sink paints, never after. Pinned by a probe that
    /// looks at the slot from inside `write`.
    #[serial_test::serial(tty_arbiter)]
    #[test]
    fn the_first_chunk_yields_the_row_before_the_viewport_paints() {
        let spinner = ToolSpinner::from_spinner(Some(own_spinner("run_command…")));
        let probe = std::sync::Arc::new(OrderProbe {
            slot: spinner.slot_for_test(),
            slot_empty_at_write: Default::default(),
            events: Default::default(),
        });
        let wrapped = spinner
            .wrap(Some(
                probe.clone() as std::sync::Arc<dyn crate::agentic::LiveOutput>
            ))
            .unwrap();
        wrapped.start(7);
        wrapped.write(7, crate::agentic::LiveOutputStream::Stdout, b"first");
        wrapped.write(7, crate::agentic::LiveOutputStream::Stderr, b"second");
        wrapped.finish(7);
        assert_eq!(
            *probe.slot_empty_at_write.lock().unwrap(),
            [true, true],
            "the spinner is yielded before EVERY inner write, the first above all"
        );
        assert!(!spinner.is_live(), "yielded on the first chunk");
        assert!(row_is_free(), "…and the lease went with it");
        assert_eq!(
            *probe.events.lock().unwrap(),
            ["start", "write", "write", "finish"],
            "delegation is complete and ordered"
        );
        // Teardown after a yield is a no-op, not a second erase.
        drop(spinner);
    }

    /// `abandon` (cancel / bounded teardown) delegates and never resurrects
    /// or double-finishes the spinner; the funnel's drop still erases.
    #[serial_test::serial(tty_arbiter)]
    #[test]
    fn abandon_delegates_and_the_funnel_still_owns_teardown() {
        let spinner = ToolSpinner::from_spinner(Some(own_spinner("mcp_call…")));
        let sink = std::sync::Arc::new(RecordingLiveOutput::default());
        let wrapped = spinner.wrap(Some(sink.clone())).unwrap();
        wrapped.start(3);
        wrapped.abandon(3);
        assert!(
            spinner.is_live(),
            "abandon is not a yield: no byte was ever painted"
        );
        drop(spinner);
        assert!(row_is_free());
        assert_eq!(*sink.events.lock().unwrap(), ["start", "abandon"]);
    }

    /// A tool that asks the operator (`request_user_input`, a permission
    /// prompt) opens a `PromptWindow` WHILE the tool spinner is live. The
    /// window suspends and holds every live ephemeral; when it closes and the
    /// tool returns, the row must be free again for the next round's
    /// inference spinner — or the model call that follows paints nothing and
    /// a long think reads as a hang (reported 2026-08-16 against #1733).
    #[serial_test::serial(tty_arbiter)]
    #[test]
    fn a_prompt_window_during_the_tool_does_not_keep_the_row_after_it_returns() {
        let spinner = ToolSpinner::from_spinner(Some(own_spinner("request_user_input…")));
        {
            let _window = crate::tty::Terminal::suspend_for_prompt(
                crate::tty::TerminalTaker::PlainCliConfirm,
            );
            // The tool answers; the window closes first (as `ask_question`
            // scopes it), then the tool returns and the funnel drops the
            // spinner.
        }
        drop(spinner);
        assert!(
            row_is_free(),
            "the row must be free once the window is closed and the tool spinner is dropped"
        );
    }

    /// The tighter variant: the window OUTLIVES the tool spinner (a gate that
    /// keeps its window across the tool's return). Even then, once the window
    /// drops the row must be free — the arbiter's `resume` list must not pin
    /// the lease past the window's own life.
    #[serial_test::serial(tty_arbiter)]
    #[test]
    fn a_window_that_outlives_the_spinner_frees_the_row_when_it_drops() {
        let spinner = ToolSpinner::from_spinner(Some(own_spinner("ask…")));
        let window =
            crate::tty::Terminal::suspend_for_prompt(crate::tty::TerminalTaker::PlainCliConfirm);
        drop(spinner);
        drop(window);
        assert!(row_is_free(), "the row must be free once both are gone");
    }

    /// No live sink (a non-streaming tool, or the lean tier) — nothing to
    /// wrap, but the spinner STILL covers the call and drops with the funnel.
    /// This is the `experience_recall` / MCP case from #1727.
    #[serial_test::serial(tty_arbiter)]
    #[test]
    fn a_tool_without_a_live_sink_is_still_covered() {
        let spinner = ToolSpinner::from_spinner(Some(own_spinner("experience_recall…")));
        assert!(
            spinner.wrap(None).is_none(),
            "None in, None out — no phantom sink"
        );
        assert!(!row_is_free(), "covered for the whole call");
        drop(spinner);
        assert!(row_is_free());
    }

    /// When the process may not own a line (pipe, protocol tier) there is no
    /// spinner: wrap is a transparent pass-through, zero bytes, and the sink
    /// is the SAME object — no wrapper layer is added for nothing.
    #[test]
    fn without_a_spinner_wrap_is_a_transparent_pass_through() {
        let spinner = ToolSpinner::from_spinner(None);
        assert!(!spinner.is_live());
        let sink: std::sync::Arc<dyn crate::agentic::LiveOutput> =
            std::sync::Arc::new(RecordingLiveOutput::default());
        let wrapped = spinner.wrap(Some(sink.clone())).unwrap();
        assert!(
            std::sync::Arc::ptr_eq(&wrapped, &sink),
            "no spinner ⇒ the caller's own sink comes back, unwrapped"
        );
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:03 EST | Date: 2026-12-25
