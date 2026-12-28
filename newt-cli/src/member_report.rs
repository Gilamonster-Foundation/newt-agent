//! What a shepherd member tells its host while it works (#3370).
//!
//! A member is `newt headless --member`: its stdout is discarded and its
//! host reads its stderr one line at a time. Two kinds of line report on it.
//! One is written as each tool call starts ([`MEMBER_ACTIVITY_PREFIX`]).
//! Between tool calls a [`MemberProgress`] is written a few times a second
//! at most: a request waiting on the model, the reply or a tool call
//! arriving, a command's output. Without them a model writing for minutes
//! looked like a hung one.
//!
//! The turn never waits on its host. Every producer here records and
//! returns: a tool start is queued for the one thread that writes these
//! lines, and progress is kept as the latest state, which that thread writes
//! at its own pace. A host that stops reading costs the member lines, never
//! time.

use std::io::Write;
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use newt_core::agentic::live_progress::{decode_text, LiveProgress, Part};
use newt_core::agentic::shepherd::{MemberPhase, MemberProgress, MEMBER_ACTIVITY_PREFIX};
use newt_core::agentic::{LiveHooks, LiveOutput, LiveOutputStream};

/// How often, at most, progress is written. The host's surface redraws four
/// times a second, so more would not be seen.
const PACE: Duration = Duration::from_millis(250);
/// Tool starts waiting for the writer. One more is dropped, not waited for.
const QUEUE: usize = 256;
/// Characters of what is arriving that one report carries.
const CRAWL_KEEP: usize = 400;

/// The member's side of the report. Shared by the turn's hooks and the
/// tool-start observer; the writer thread holds the other end.
pub(crate) struct Report {
    lines: SyncSender<String>,
    state: Arc<Mutex<State>>,
}

/// What the next progress line will say.
#[derive(Default)]
struct State {
    phase: Option<MemberPhase>,
    chars: u64,
    crawl: String,
    /// Something changed since the last progress line was written.
    unsent: bool,
    /// The command whose output is shown: its live-output generation.
    command: Option<u64>,
    /// The newest generation started. A start for an older one is late and
    /// is not shown over the newer.
    newest: u64,
    /// The running command's output cut inside a character, kept for the
    /// rest of the character: one for its stdout, one for its stderr, whose
    /// chunks can arrive between the two halves.
    carry: [Vec<u8>; 2],
}

impl State {
    fn set(&mut self, phase: MemberPhase) {
        if self.phase != Some(phase) {
            self.crawl.clear();
        }
        self.phase = Some(phase);
        self.unsent = true;
    }

    fn push(&mut self, text: &str) {
        self.crawl.push_str(text);
        let excess = self.crawl.chars().count().saturating_sub(CRAWL_KEEP);
        if excess > 0 {
            let cut = self
                .crawl
                .char_indices()
                .nth(excess)
                .map_or(self.crawl.len(), |(at, _)| at);
            self.crawl.drain(..cut);
        }
    }

    /// The progress line due, if anything changed since the last one.
    fn take(&mut self) -> Option<String> {
        let phase = self.phase.filter(|_| self.unsent)?;
        self.unsent = false;
        Some(
            MemberProgress {
                phase,
                chars: self.chars,
                crawl: self.crawl.clone(),
            }
            .line(),
        )
    }
}

impl Report {
    /// Start reporting on this process's stderr.
    pub(crate) fn start() -> Arc<Self> {
        Self::start_on(std::io::stderr())
    }

    fn start_on(out: impl Write + Send + 'static) -> Arc<Self> {
        let (lines, queued) = sync_channel(QUEUE);
        let state = Arc::new(Mutex::new(State::default()));
        let writer = Arc::clone(&state);
        // Detached: it ends when the last handle to the report is dropped,
        // and a member that exits first loses at most its last few lines.
        std::thread::Builder::new()
            .name("newt-member-report".to_string())
            .spawn(move || write_lines(&queued, &writer, out))
            .ok();
        Arc::new(Self { lines, state })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A tool call is starting. What was arriving before it is over, so it
    /// is not reported after the tool's own line.
    pub(crate) fn tool_started(&self, tool: &str) {
        {
            let mut state = self.state();
            state.crawl.clear();
            state.unsent = false;
            state.phase = Some(MemberPhase::Output);
        }
        let _ = self
            .lines
            .try_send(format!("{MEMBER_ACTIVITY_PREFIX}{tool}"));
    }

    /// What this member's turn reports through.
    pub(crate) fn hooks(self: &Arc<Self>) -> LiveHooks {
        LiveHooks {
            progress: Arc::clone(self) as Arc<dyn LiveProgress>,
            output: Arc::clone(self) as Arc<dyn LiveOutput>,
        }
    }
}

impl LiveProgress for Report {
    fn requested(&self) {
        self.state().set(MemberPhase::Waiting);
    }

    fn received(&self, part: Part, text: &str) {
        if text.is_empty() {
            return self.heard();
        }
        let mut state = self.state();
        state.set(match part {
            Part::Reasoning => MemberPhase::Thinking,
            Part::Reply => MemberPhase::Writing,
            Part::Call => MemberPhase::Calling,
        });
        state.chars += text.chars().count() as u64;
        state.push(text);
    }

    fn heard(&self) {
        // Heard from, with nothing to show. What the member is doing has not
        // changed, and what it was writing stays on screen.
        self.state().unsent = true;
    }
}

impl LiveOutput for Report {
    fn start(&self, generation: u64) {
        let mut state = self.state();
        if generation >= state.newest {
            state.newest = generation;
            state.command = Some(generation);
            state.carry = Default::default();
        }
    }

    fn write(&self, generation: u64, stream: LiveOutputStream, chunk: &[u8]) {
        let mut state = self.state();
        if state.command == Some(generation) {
            state.set(MemberPhase::Output);
            let carry = match stream {
                LiveOutputStream::Stdout => 0,
                LiveOutputStream::Stderr => 1,
            };
            let text = decode_text(&mut state.carry[carry], chunk);
            state.push(&text);
        }
    }

    fn finish(&self, generation: u64) {
        self.abandon(generation);
    }

    fn abandon(&self, generation: u64) {
        let mut state = self.state();
        if state.command == Some(generation) {
            state.command = None;
        }
    }
}

/// The writer: each queued line as it comes, and the latest progress at
/// most every [`PACE`]. Each line goes out in one write, so another writer
/// on the same stderr cannot land inside it. Returns once every handle to
/// the report is gone and everything queued is written.
fn write_lines(queued: &Receiver<String>, state: &Mutex<State>, mut out: impl Write) {
    let mut put = |line: String| {
        let _ = out.write_all(format!("{line}\n").as_bytes());
        let _ = out.flush();
    };
    loop {
        let closed = match queued.recv_timeout(PACE) {
            Ok(line) => {
                put(line);
                false
            }
            Err(RecvTimeoutError::Timeout) => false,
            Err(RecvTimeoutError::Disconnected) => true,
        };
        let due = state.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(line) = due {
            put(line);
        }
        if closed {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A writer the test reads back.
    #[derive(Clone, Default)]
    struct Captured(Arc<Mutex<Vec<u8>>>);

    impl Write for Captured {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// Everything a report wrote once its producers are done, with the
    /// writer run on this thread.
    fn written(drive: impl FnOnce(&Report)) -> Vec<String> {
        let (lines, queued) = sync_channel(QUEUE);
        let report = Report {
            lines,
            state: Arc::new(Mutex::new(State::default())),
        };
        drive(&report);
        let state = Arc::clone(&report.state);
        drop(report);
        let out = Captured::default();
        write_lines(&queued, &state, out.clone());
        let bytes = out.0.lock().unwrap().clone();
        String::from_utf8(bytes)
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// Bytes that show nothing are the member heard from, not a change in
    /// what it is doing: a keep-alive while the model thinks leaves it
    /// thinking, and leaves its reasoning on screen.
    #[test]
    fn a_chunk_that_shows_nothing_leaves_the_phase_and_the_crawl() {
        let lines = written(|report| {
            report.requested();
            report.received(Part::Reasoning, "I need to read lib.rs");
            report.heard();
            report.received(Part::Reply, "");
        });
        let progress = MemberProgress::parse(&lines[0]).unwrap();
        assert_eq!(progress.phase, MemberPhase::Thinking);
        assert_eq!(progress.crawl, "I need to read lib.rs");

        let waiting = written(|report| {
            report.requested();
            report.heard();
        });
        let progress = MemberProgress::parse(&waiting[0]).unwrap();
        assert_eq!(
            progress.phase,
            MemberPhase::Waiting,
            "a keep-alive is not a reply"
        );
    }

    #[test]
    fn a_tool_start_is_its_own_line_and_ends_what_was_arriving() {
        let lines = written(|report| {
            report.requested();
            report.received(Part::Reply, "I will read it");
            report.tool_started("read_file");
        });
        assert_eq!(lines, ["newt-activity: read_file"]);
    }

    /// A tool call the model is writing is its own phase, counted with the
    /// rest of what the model sent and shown as it is written.
    #[test]
    fn a_tool_call_being_written_is_reported_as_one() {
        let lines = written(|report| {
            report.requested();
            report.received(Part::Reply, "Next:");
            report.received(Part::Call, "write_file ");
            report.received(Part::Call, "{\"path\":");
        });
        let progress = MemberProgress::parse(&lines[0]).unwrap();
        assert_eq!(progress.phase, MemberPhase::Calling);
        assert_eq!(progress.chars, 5 + 11 + 8);
        assert_eq!(progress.crawl, "write_file {\"path\":");
    }

    /// Progress is the latest state, not a log of every piece: a model
    /// sending a hundred pieces between two reports costs one line.
    #[test]
    fn progress_is_coalesced_and_carries_the_last_of_the_reply() {
        let lines = written(|report| {
            report.requested();
            for piece in ["think", "ing", " hard"] {
                report.received(Part::Reasoning, piece);
            }
            report.received(Part::Reply, "café");
        });
        assert_eq!(lines.len(), 1, "{lines:?}");
        let progress = MemberProgress::parse(&lines[0]).unwrap();
        assert_eq!(progress.phase, MemberPhase::Writing);
        assert_eq!(progress.chars, "thinking hard".len() as u64 + 4);
        assert_eq!(progress.crawl, "café", "the reasoning was the last phase's");
    }

    /// The line stays one line whatever the model writes, and a long reply
    /// is carried by its end.
    #[test]
    fn a_reply_of_any_shape_stays_one_bounded_line() {
        let lines = written(|report| {
            report.received(Part::Reply, &"x".repeat(CRAWL_KEEP));
            report.received(Part::Reply, "\nlast\r\nwords\u{1b}[2K");
        });
        assert_eq!(lines.len(), 1, "{lines:?}");
        let progress = MemberProgress::parse(&lines[0]).unwrap();
        assert_eq!(progress.crawl.chars().count(), CRAWL_KEEP);
        assert!(progress.crawl.ends_with("\nlast\r\nwords\u{1b}[2K"));
    }

    /// A command's output is shown for the command that is running, and
    /// nothing a finished or abandoned one writes later is: not even one
    /// whose start arrives late, after a newer command's.
    #[test]
    fn only_the_running_commands_output_is_reported() {
        let lines = written(|report| {
            report.start(1);
            report.write(1, LiveOutputStream::Stdout, b"Compiling newt-core\n");
            report.abandon(1);
            report.write(1, LiveOutputStream::Stdout, b"late\n");
        });
        assert_eq!(lines.len(), 1, "{lines:?}");
        let progress = MemberProgress::parse(&lines[0]).unwrap();
        assert_eq!(progress.phase, MemberPhase::Output);
        assert_eq!(progress.crawl, "Compiling newt-core\n");

        let lines = written(|report| {
            report.start(3);
            report.start(2);
            report.abandon(2);
            report.write(3, LiveOutputStream::Stdout, b"Checking newt-core\n");
        });
        let progress = MemberProgress::parse(&lines[0]).unwrap();
        assert_eq!(progress.crawl, "Checking newt-core\n");
    }

    /// A character the pipe cut between two chunks arrives whole, even
    /// with the other stream's output between its halves.
    #[test]
    fn a_character_cut_between_chunks_of_output_arrives_whole() {
        let bytes = "café\n".as_bytes();
        let lines = written(|report| {
            report.start(1);
            report.write(1, LiveOutputStream::Stdout, &bytes[..4]);
            report.write(1, LiveOutputStream::Stderr, b"warning: x\n");
            report.write(1, LiveOutputStream::Stdout, &bytes[4..]);
        });
        let progress = MemberProgress::parse(&lines[0]).unwrap();
        assert_eq!(progress.crawl, "cafwarning: x\né\n");
    }

    /// The host is never waited for: with the queue full, a tool start is
    /// dropped and the call returns. Run on a thread under the hang guard, so
    /// a regression to a waiting send fails here instead of hanging the suite.
    #[test]
    fn a_host_that_stops_reading_costs_lines_never_time() {
        let (lines, queued) = sync_channel(1);
        let report = Report {
            lines,
            state: Arc::new(Mutex::new(State::default())),
        };
        let (done, returned) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            report.tool_started("read_file");
            report.tool_started("grep");
            let _ = done.send(());
        });
        newt_core::test_guard::recv_guarded(&returned, "two tool starts with the host not reading");
        drop(queued);
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:03 EST | Date: 2026-12-25
