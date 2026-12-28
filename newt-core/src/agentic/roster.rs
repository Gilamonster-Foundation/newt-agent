//! The session's member roster (#3334): the data the list under the prompt
//! reads, and the only handle that stops a member.
//!
//! A [`Roster`] holds one [`MemberRow`] per sub-agent the session started. The
//! harness writes every field: a member's activity line comes from its latest
//! tool event or from a phase the member's own process reports (waiting for
//! the model, its reply arriving), never from the model's description of its
//! own progress. What the model writes as it works is kept apart, as the
//! member's crawl ([`Roster::crawl`]), under a heading that says whose it is.
//!
//! Stopping is a request, delivered over a watch channel the member's host
//! awaits beside the turn. Reading the roster never steers a member (Helm
//! invariant I1): [`Roster::rows`] and [`Roster::log`] take `&self` and hand
//! out copies.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::sync::watch;

/// How many ended rows stay visible. Older ones are dropped as members end.
pub const KEEP_ENDED: usize = 3;
/// Lines of harness-written activity kept per member for the read-only view.
pub const LOG_LINES: usize = 400;
/// Characters kept of what is arriving from a member now ([`Roster::crawl`]).
pub const CRAWL_CHARS: usize = 600;
/// A fixed gutter in front of every member line, so no member line can
/// match a harness or operator line (the heading, an operator `you: `).
pub(crate) const MEMBER_GUTTER: &str = "│ ";

/// Where a member is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemberState {
    Running,
    /// Waiting on the operator (a permission or a question).
    Waiting,
    /// Ended by itself; [`MemberRow::outcome`] says how.
    Done,
    Failed,
    /// Ended by the operator's stop.
    Stopped,
}

impl MemberState {
    /// Still occupying a turn, so a stop can reach it.
    #[must_use]
    pub fn is_live(self) -> bool {
        matches!(self, Self::Running | Self::Waiting)
    }

    /// The glyph this state shows, in the list and in committed lines.
    #[must_use]
    pub fn glyph(self) -> &'static str {
        match self {
            Self::Running => "○",
            Self::Waiting => "◆",
            Self::Done => "✓",
            Self::Failed => "✗",
            Self::Stopped => "■",
        }
    }
}

/// `940`, `116.2k`, `1.3M`: a token count in the width a row can spare.
#[must_use]
pub fn fmt_tokens(tokens: u64) -> String {
    match tokens {
        0..=999 => tokens.to_string(),
        1_000..=999_949 => format!("{:.1}k", tokens as f64 / 1_000.0),
        _ => format!("{:.1}M", tokens as f64 / 1_000_000.0),
    }
}

/// One row of the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberRow {
    pub id: u64,
    pub role: String,
    /// The member's model, when the starter knows it.
    pub model: Option<String>,
    /// One harness-written line: the brief's subject, then the latest tool event.
    pub activity: String,
    pub state: MemberState,
    /// How it ended (`complete`, `round_cap`, …). Empty while live.
    pub outcome: String,
    pub tokens: u64,
    /// Characters its model has sent so far, reasoning and reply, as the
    /// member reported them while it worked. The token count is known only
    /// once it ends.
    pub chars: u64,
    started: Duration,
    ended: Option<Duration>,
    /// When anything last arrived from the member, and how many times.
    heard: Duration,
    beats: u64,
}

impl MemberRow {
    /// Time spent so far, frozen once the member ends.
    #[must_use]
    pub fn elapsed(&self, now: Duration) -> Duration {
        self.ended.unwrap_or(now).saturating_sub(self.started)
    }

    /// Time since anything last arrived from the member, frozen once it
    /// ends. A member at work is heard from every few seconds at most; one
    /// that is quiet for long is waiting on something, or stuck.
    #[must_use]
    pub fn quiet(&self, now: Duration) -> Duration {
        self.ended.unwrap_or(now).saturating_sub(self.heard)
    }

    /// How many times the member has been heard from. A surface that shows
    /// a member is alive changes something each time this does, so the
    /// motion on screen is the member's and not a clock's.
    #[must_use]
    pub fn beats(&self) -> u64 {
        self.beats
    }
}

/// A member starting or ending, for a surface that shows a member only as
/// committed lines. Carries the row as it stood at that moment, so the line
/// can be written even after the row has left the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RosterEvent {
    Started(MemberRow),
    /// A member ended: its row as it ended, and its harness-written log.
    /// The log travels with the event because the row is not listed once it
    /// has ended, and a reader that drains late must still get the record.
    Ended(MemberRow, Vec<String>),
    /// A line the run writes about a step: that it landed, that an attempt
    /// was not accepted, that it stopped. Member lines say who ran; these
    /// say what came of it, so the scrollback alone reports the run.
    Step(String),
}

/// Where one plan step stands in the run that is carrying it out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepState {
    Pending,
    /// A member is working on it.
    Running {
        attempt: u32,
        of: u32,
    },
    /// The unchanged tree passed its acceptance commands.
    Passed,
    Landed {
        branch: String,
        commit: String,
    },
    Stopped {
        reason: String,
    },
}

/// One plan step as the run sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepRow {
    pub id: String,
    pub title: String,
    pub state: StepState,
}

impl RosterEvent {
    /// The committed line this event is owed: all a plain or piped surface
    /// ever shows of a member.
    #[must_use]
    pub fn line(&self, now: Duration) -> String {
        match self {
            Self::Step(line) => line.clone(),
            Self::Started(row) => format!("{} started: {}", row.role, row.activity),
            Self::Ended(row, _) => format!(
                "{} {} {}: {} · {} · {} tokens",
                row.state.glyph(),
                row.role,
                match row.state {
                    MemberState::Stopped => "stopped",
                    MemberState::Failed => "failed",
                    _ => "ended",
                },
                row.outcome,
                super::fmt_duration(row.elapsed(now)),
                fmt_tokens(row.tokens),
            ),
        }
    }
}

/// How many undrained events are kept. A reader that never drains loses the
/// oldest; the rows themselves are unaffected.
pub const EVENT_BACKLOG: usize = 256;

/// A monotonic clock, injected so the unit tier never reads wall time.
pub type Clock = Arc<dyn Fn() -> Duration + Send + Sync>;

struct Entry {
    row: MemberRow,
    log: VecDeque<String>,
    /// Lines ever logged, so a reader can ask for those after the last it saw
    /// even once the log has wrapped.
    logged: u64,
    /// What is arriving from the member now, under its heading. Kept apart
    /// from `log`: it is not harness-written, it changes several times a
    /// second, and it is not part of the record a member leaves.
    crawl: (String, String),
    stop: watch::Sender<bool>,
}

fn clean_log_line(line: &str) -> String {
    line.chars().filter(|c| !c.is_control()).collect()
}

impl Entry {
    fn available(&self) -> bool {
        self.row.state.is_live() && !*self.stop.borrow()
    }

    fn push_log(&mut self, line: String) {
        if self.log.len() == LOG_LINES {
            self.log.pop_front();
        }
        self.log.push_back(line);
        self.logged += 1;
    }
}

#[derive(Default)]
struct State {
    next_id: u64,
    members: Vec<Entry>,
    events: VecDeque<RosterEvent>,
    /// The steps of the run in progress, in plan order.
    steps: Vec<StepRow>,
    /// The operator asked how the run is going and has not been told yet.
    asked: bool,
}

impl State {
    fn record(&mut self, event: RosterEvent) {
        if self.events.len() == EVENT_BACKLOG {
            self.events.pop_front();
        }
        self.events.push_back(event);
    }
}

/// A read-only view of the host's pending check command.
#[derive(Clone, Default)]
pub struct CheckReader {
    command: Arc<Mutex<Option<String>>>,
}

impl CheckReader {
    /// The pending host request. Reading the projection can never decide a
    /// prompt, cancel work or alter the plan.
    #[must_use]
    pub fn current(&self) -> Option<String> {
        self.command
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

pub(super) struct Checking(CheckReader);

impl Drop for Checking {
    fn drop(&mut self) {
        *self
            .0
            .command
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;
    }
}

/// The runner owns cancellation and mutation. Presenters receive a reader.
pub struct Roster {
    checking: CheckReader,
    clock: Clock,
    state: Mutex<State>,
    /// Set by [`Roster::stop_all`]. A watch, so a run can wait on it while
    /// no member is live to be signalled: during an acceptance command.
    halt: watch::Sender<bool>,
}

impl std::fmt::Debug for Roster {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Roster")
            .field("members", &self.rows())
            .finish_non_exhaustive()
    }
}

impl Roster {
    #[must_use]
    pub fn new(clock: Clock) -> Arc<Self> {
        Arc::new(Self {
            clock,
            checking: CheckReader::default(),
            state: Mutex::default(),
            halt: watch::channel(false).0,
        })
    }

    #[must_use]
    pub fn check_reader(&self) -> CheckReader {
        self.checking.clone()
    }

    pub(super) fn check_in_flight(&self, command: &str) -> Checking {
        // Preserve subsequent lines and make control bytes visible. Showing
        // only the first line could hide part of a multi-line check.
        let safe = crate::redact_secrets(command).escape_debug().to_string();
        *self
            .checking
            .command
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(safe);
        Checking(self.check_reader())
    }

    /// A roster on the process's monotonic clock.
    #[must_use]
    pub fn monotonic() -> Arc<Self> {
        let origin = std::time::Instant::now();
        Self::new(Arc::new(move || origin.elapsed()))
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The roster clock's reading, for [`MemberRow::elapsed`].
    #[must_use]
    pub fn now(&self) -> Duration {
        (self.clock)()
    }

    /// Register a member and return the handle its host reports through.
    pub fn start(self: &Arc<Self>, role: &str, model: Option<&str>, activity: &str) -> Member {
        // The halt is read under the lock `stop_all` sets it under. A member
        // is therefore either started already stopped, or is on the list
        // `stop_all` signals: no halt falls between the two and misses it.
        let mut state = self.lock();
        let (stop, stopped) = watch::channel(*self.halt.borrow());
        state.next_id += 1;
        let id = state.next_id;
        let row = MemberRow {
            id,
            role: role.to_string(),
            model: model.map(str::to_string),
            activity: one_line(activity),
            state: MemberState::Running,
            outcome: String::new(),
            tokens: 0,
            chars: 0,
            started: self.now(),
            ended: None,
            heard: self.now(),
            beats: 0,
        };
        state.record(RosterEvent::Started(row.clone()));
        state.members.push(Entry {
            row,
            log: VecDeque::new(),
            logged: 0,
            crawl: (String::new(), String::new()),
            stop,
        });
        Member {
            roster: Arc::clone(self),
            id,
            stopped,
        }
    }

    /// Append one line to member `id`'s log as written, for a line the
    /// harness writes on a member's behalf (the operator's words to it).
    pub fn record(&self, id: u64, line: &str) {
        let line = clean_log_line(line);
        self.update(id, |entry| {
            entry.push_log(line);
        });
    }

    /// Enqueue an operator line and record only successful deliveries.
    /// Hold the same lock as stop and finish, so a shutdown cannot slip
    /// between admission and delivery or a reply precede the operator in
    /// the log. The callback must only enqueue, never wait for an answer.
    pub(super) fn deliver(&self, id: u64, line: &str, enqueue: impl FnOnce() -> bool) -> bool {
        let line = clean_log_line(line);
        let mut state = self.lock();
        let Some(entry) = state
            .members
            .iter_mut()
            .find(|e| e.row.id == id && e.available())
        else {
            return false;
        };
        if !enqueue() {
            return false;
        }
        entry.push_log(line);
        true
    }

    /// A copy of every row, oldest first.
    #[must_use]
    pub fn rows(&self) -> Vec<MemberRow> {
        self.lock().members.iter().map(|e| e.row.clone()).collect()
    }

    /// Take every start and end since the last call, oldest first.
    pub fn drain_events(&self) -> Vec<RosterEvent> {
        self.lock().events.drain(..).collect()
    }

    /// Remove member `id` and its start/end events, as if it was never
    /// started. Used when a launch fails after `start` registered the row,
    /// so no trace of the refused member is left.
    pub fn forget(&self, id: u64) {
        let mut state = self.lock();
        state.members.retain(|entry| entry.row.id != id);
        state.events.retain(|event| match event {
            RosterEvent::Started(row) | RosterEvent::Ended(row, _) => row.id != id,
            RosterEvent::Step(_) => true,
        });
    }

    /// What is arriving from member `id` now, if anything: its heading
    /// ([`MemberPhase::crawl_label`](super::shepherd::MemberPhase::crawl_label))
    /// and its last lines, oldest first. The model's words or a command's
    /// output, cleaned for a terminal; never part of [`Roster::log`].
    #[must_use]
    pub fn crawl(&self, id: u64) -> Option<(String, Vec<String>)> {
        let state = self.lock();
        let entry = state.members.iter().find(|e| e.row.id == id)?;
        let (label, text) = &entry.crawl;
        (!text.trim().is_empty())
            .then(|| (label.clone(), text.lines().map(str::to_string).collect()))
    }

    /// The harness-written activity log of member `id`, oldest line first.
    #[must_use]
    pub fn log(&self, id: u64) -> Vec<String> {
        self.lock()
            .members
            .iter()
            .find(|e| e.row.id == id)
            .map(|e| e.log.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// The lines logged for member `id` after the first `seen` ever logged,
    /// and the count to pass next time. A reader that falls more than
    /// [`LOG_LINES`] behind misses the lines that wrapped away.
    #[must_use]
    pub fn log_since(&self, id: u64, seen: u64) -> (Vec<String>, u64) {
        let state = self.lock();
        let Some(entry) = state.members.iter().find(|e| e.row.id == id) else {
            return (Vec::new(), seen);
        };
        let fresh = usize::try_from(entry.logged.saturating_sub(seen)).unwrap_or(usize::MAX);
        let skip = entry.log.len().saturating_sub(fresh);
        (entry.log.iter().skip(skip).cloned().collect(), entry.logged)
    }

    /// A worker is unavailable the moment a stop is requested, including
    /// while its host still holds the row during shutdown.
    pub(super) fn available_state(&self, id: u64) -> Option<MemberState> {
        self.lock()
            .members
            .iter()
            .find(|e| e.row.id == id && e.available())
            .map(|e| e.row.state)
    }

    /// Ask member `id` to stop. `true` when a live member received the request.
    pub fn stop(&self, id: u64) -> bool {
        let state = self.lock();
        let live = state
            .members
            .iter()
            .find(|e| e.row.id == id && e.row.state.is_live());
        if let Some(entry) = live {
            // A dropped receiver means the host is already gone; the row's
            // `Drop` has recorded that, so there is nothing left to stop.
            let _ = entry.stop.send(true);
        }
        live.is_some()
    }

    /// Ask every live member to stop and halt the run that starts them.
    /// Returns how many members received the request.
    pub fn stop_all(&self) -> usize {
        self.stop_where(|_| true)
    }

    /// The shepherd run's cancel; durable members are the operator's and
    /// outlive it.
    pub fn stop_run(&self) -> usize {
        self.stop_where(|row| super::flock::durable_name(&row.role).is_none())
    }

    /// Ask live members matching `stops` to stop and halt the run that
    /// starts them. Returns how many members received the request.
    fn stop_where(&self, stops: impl Fn(&MemberRow) -> bool) -> usize {
        let state = self.lock();
        self.halt.send_replace(true);
        state
            .members
            .iter()
            .filter(|e| e.row.state.is_live() && stops(&e.row))
            .map(|e| {
                let _ = e.stop.send(true);
            })
            .count()
    }

    /// Set by [`stop_all`](Self::stop_all); a runner starts no member while it holds.
    #[must_use]
    pub fn halted(&self) -> bool {
        *self.halt.borrow()
    }

    /// Resolves when [`stop_all`](Self::stop_all) has been called, at once
    /// if it already was. One arm of a `select!` around work no member is
    /// doing, so the operator's stop ends that work too.
    pub async fn halt(&self) {
        // The sender lives in `self`, so the wait cannot fail.
        let _ = self.halt.subscribe().wait_for(|halted| *halted).await;
    }

    /// Clear the halt before a new run and drop the previous run's rows.
    pub fn reset(&self) {
        let mut state = self.lock();
        self.halt.send_replace(false);
        state.members.retain(|e| e.row.state.is_live());
        state.steps.clear();
        state.asked = false;
    }

    /// The steps the run now starting will carry out, `(id, title)` in plan
    /// order. Each begins [`StepState::Pending`].
    pub fn set_steps(&self, steps: impl IntoIterator<Item = (String, String)>) {
        self.lock().steps = steps
            .into_iter()
            .map(|(id, title)| StepRow {
                id,
                title: one_line(&title),
                state: StepState::Pending,
            })
            .collect();
    }

    /// Record where step `id` now stands. A step the run was not told about
    /// is added, so a caller that skipped [`set_steps`](Self::set_steps)
    /// still gets a truthful, if untitled, report.
    pub fn step(&self, id: &str, state: StepState) {
        let mut guard = self.lock();
        match guard.steps.iter_mut().find(|step| step.id == id) {
            Some(step) => step.state = state,
            None => guard.steps.push(StepRow {
                id: id.to_string(),
                title: id.to_string(),
                state,
            }),
        }
    }

    /// The run's steps, in plan order.
    #[must_use]
    pub fn steps(&self) -> Vec<StepRow> {
        self.lock().steps.clone()
    }

    /// `step 2 of 3` for step `id`, or the id itself when the run was not
    /// told its steps.
    #[must_use]
    pub fn place(&self, id: &str) -> String {
        let state = self.lock();
        match state.steps.iter().position(|step| step.id == id) {
            Some(index) => format!("step {} of {}", index + 1, state.steps.len()),
            None => id.to_string(),
        }
    }

    /// Commit one line about the run to every surface (see
    /// [`RosterEvent::Step`]).
    pub fn announce(&self, line: impl Into<String>) {
        self.lock().record(RosterEvent::Step(line.into()));
    }

    /// What the run is doing, in a few words, for the `main` row: how many
    /// steps have landed and what the one in hand is on. `None` when no run
    /// has named its steps.
    #[must_use]
    pub fn headline(&self) -> Option<String> {
        let state = self.lock();
        if state.steps.is_empty() {
            return None;
        }
        let total = state.steps.len();
        let landed = state
            .steps
            .iter()
            .filter(|step| matches!(step.state, StepState::Landed { .. }))
            .count();
        let passed = state
            .steps
            .iter()
            .filter(|step| step.state == StepState::Passed)
            .count();
        let mut line = format!("{landed} of {total} landed");
        if passed > 0 {
            line.push_str(&format!(" · {passed} passed with no change"));
        }
        for (index, step) in state.steps.iter().enumerate() {
            match &step.state {
                StepState::Running { attempt, of } => {
                    line.push_str(&format!(" · step {}: attempt {attempt} of {of}", index + 1));
                }
                StepState::Stopped { .. } => {
                    line.push_str(&format!(" · step {} stopped", index + 1));
                }
                StepState::Pending | StepState::Passed | StepState::Landed { .. } => {}
            }
        }
        Some(line)
    }

    /// The run's status, written by the harness from what it holds: one
    /// headline, then a line per step with where it landed, who has it now,
    /// or why it stopped. No model is asked, so this is available whatever
    /// the members and the backend are doing. Empty when no run has named
    /// its steps.
    #[must_use]
    pub fn status(&self) -> Vec<String> {
        let Some(headline) = self.headline() else {
            return Vec::new();
        };
        let now = self.now();
        let state = self.lock();
        let live = state
            .members
            .iter()
            .map(|e| &e.row)
            .find(|row| row.state.is_live() && super::flock::durable_name(&row.role).is_none());
        let mut lines = vec![format!("shepherd: {headline}.")];
        for (index, step) in state.steps.iter().enumerate() {
            let (mark, detail) = match &step.state {
                StepState::Pending => ("☐", String::new()),
                StepState::Running { .. } => (
                    "→",
                    live.map_or_else(String::new, |row| {
                        format!(
                            " — {}: {}, {}",
                            row.role,
                            row.activity,
                            super::fmt_duration(row.elapsed(now))
                        )
                    }),
                ),
                StepState::Passed => ("✓", " — passed with no change".to_string()),
                StepState::Landed { branch, commit } => ("✓", format!(" — `{branch}` @ {commit}")),
                StepState::Stopped { reason } => ("✗", format!(" — {}", one_line(reason))),
            };
            lines.push(format!("  {mark} {}. {}{detail}", index + 1, step.title));
        }
        lines
    }

    /// The operator asked how the run is going (they typed at the prompt
    /// while it ran). The run answers at its next tick.
    pub fn ask(&self) {
        self.lock().asked = true;
    }

    /// Whether a question is waiting, clearing it.
    pub fn take_ask(&self) -> bool {
        std::mem::take(&mut self.lock().asked)
    }

    /// Apply `change` to member `id`, then keep only the newest
    /// [`KEEP_ENDED`] ended rows: a list that only grows stops being short.
    fn update(&self, id: u64, change: impl FnOnce(&mut Entry)) {
        let mut state = self.lock();
        let mut ended = None;
        if let Some(entry) = state.members.iter_mut().find(|e| e.row.id == id) {
            let was_live = entry.row.state.is_live();
            change(entry);
            if was_live && !entry.row.state.is_live() {
                ended = Some((entry.row.clone(), entry.log.iter().cloned().collect()));
            }
        }
        if let Some((row, log)) = ended {
            state.record(RosterEvent::Ended(row, log));
        }
        let ended = state
            .members
            .iter()
            .filter(|e| !e.row.state.is_live())
            .count();
        let mut drop_n = ended.saturating_sub(KEEP_ENDED);
        state.members.retain(|e| {
            let drop = drop_n > 0 && !e.row.state.is_live();
            drop_n -= usize::from(drop);
            !drop
        });
    }
}

/// A cloneable way to write to one member's row from another task: a durable
/// member's host reads its answers on a task of its own (#3569) while the
/// [`Member`] itself waits for a stop.
#[derive(Clone)]
pub struct MemberLog {
    roster: Arc<Roster>,
    id: u64,
}

impl MemberLog {
    /// A durable member's answer: untrusted text, so it is made safe for a
    /// terminal as the crawl is, and each line is logged under a heading
    /// that says whose words they are.
    pub fn say(&self, text: &str) {
        const ANSWER_CHARS: usize = 16_384;
        let text = member_text(text);
        // Reserve a line each for the speaker and the omission count. Keep a
        // prefix on a character boundary even when one line fills the budget.
        let mut lines = 0;
        let cut = text
            .char_indices()
            .enumerate()
            .find_map(|(count, (byte, ch))| {
                if count == ANSWER_CHARS || lines == LOG_LINES - 2 {
                    return Some(byte);
                }
                lines += usize::from(ch == '\n');
                None
            })
            .unwrap_or(text.len());
        let omitted = text[cut..].chars().count();
        let now = self.roster.now();
        self.roster.update(self.id, |entry| {
            entry.push_log("── member said ──".into());
            for line in text[..cut].lines() {
                entry.push_log(format!("{MEMBER_GUTTER}{line}"));
            }
            if omitted > 0 {
                entry.push_log(format!("… {omitted} chars omitted"));
            }
            heard(&mut entry.row, now);
        });
    }

    /// Show what the member is doing now, without logging it.
    pub fn activity(&self, activity: &str) {
        self.roster
            .update(self.id, |entry| entry.row.activity = one_line(activity));
    }
}

/// A started member's reporting handle. Dropping it without
/// [`finish`](Self::finish) records a failure, so a row can never stay live
/// after its host has gone.
pub struct Member {
    roster: Arc<Roster>,
    id: u64,
    stopped: watch::Receiver<bool>,
}

impl Member {
    #[must_use]
    pub fn id(&self) -> u64 {
        self.id
    }

    /// Record one harness-written line and make it the row's activity.
    pub fn note(&self, line: &str) {
        let line = one_line(line);
        let now = self.roster.now();
        self.roster.update(self.id, |entry| {
            entry.push_log(line.clone());
            entry.row.activity = line;
            // A tool call starting ends whatever was arriving before it.
            entry.crawl = (String::new(), String::new());
            heard(&mut entry.row, now);
        });
    }

    /// Something arrived from the member that says nothing to show: it is
    /// alive.
    pub fn heard(&self) {
        let now = self.roster.now();
        self.roster
            .update(self.id, |entry| heard(&mut entry.row, now));
    }

    /// What the member reported between tool calls: the row's activity (or
    /// `None` to leave it), the characters its model has sent so far, and what is
    /// arriving now under its heading. Nothing reaches the log: the crawl is
    /// not harness-written, and it changes several times a second.
    pub fn progress(&self, activity: Option<&str>, chars: u64, label: &str, crawl: &str) {
        let now = self.roster.now();
        let crawl = crawl_text(crawl);
        self.roster.update(self.id, |entry| {
            if let Some(activity) = activity {
                entry.row.activity = one_line(activity);
            }
            entry.row.chars = chars;
            entry.crawl = (one_line(label), crawl);
            heard(&mut entry.row, now);
        });
    }

    /// Append one line to the member's log without changing its activity:
    /// its brief, or its closing message. Kept as written apart from control
    /// characters, so indentation in a diff survives.
    pub fn record(&self, line: &str) {
        self.roster.record(self.id, line);
    }

    /// A handle other tasks can write this member's row through.
    #[must_use]
    pub fn log_handle(&self) -> MemberLog {
        MemberLog {
            roster: Arc::clone(&self.roster),
            id: self.id,
        }
    }

    /// See [`MemberLog::say`].
    pub fn say(&self, text: &str) {
        self.log_handle().say(text);
    }

    /// The model the member ran on, as the member itself reported it. A row
    /// starts with the model its seat was configured for, if any; what ran
    /// is the better fact once it is known.
    pub fn set_model(&self, model: &str) {
        if !model.is_empty() {
            self.roster
                .update(self.id, |entry| entry.row.model = Some(model.to_string()));
        }
    }

    /// Set the member's cumulative token count.
    pub fn set_tokens(&self, tokens: u64) {
        self.roster
            .update(self.id, |entry| entry.row.tokens = tokens);
    }

    /// Mark the member as waiting on the operator, or running again.
    pub fn set_waiting(&self, waiting: bool) {
        self.roster.update(self.id, |entry| {
            if entry.row.state.is_live() {
                entry.row.state = if waiting {
                    MemberState::Waiting
                } else {
                    MemberState::Running
                };
            }
        });
    }

    /// Whether the operator has asked this member to stop.
    #[must_use]
    pub fn stop_requested(&self) -> bool {
        *self.stopped.borrow()
    }

    /// Resolves when the operator asks this member to stop. Never resolves
    /// otherwise, so it is safe as one arm of a `select!`.
    pub async fn stopped(&mut self) {
        if self.stopped.wait_for(|stop| *stop).await.is_err() {
            std::future::pending::<()>().await;
        }
    }

    /// End the member. `state` must not be a live state; a live one is
    /// recorded as [`MemberState::Failed`].
    pub fn finish(self, state: MemberState, outcome: &str) {
        self.end(state, outcome);
    }

    fn end(&self, state: MemberState, outcome: &str) {
        let now = self.roster.now();
        self.roster.update(self.id, |entry| {
            if entry.row.state.is_live() {
                entry.row.state = if state.is_live() {
                    MemberState::Failed
                } else {
                    state
                };
                entry.row.outcome = one_line(outcome);
                entry.row.ended = Some(now);
                // Nothing is arriving from a member that has ended.
                entry.crawl = (String::new(), String::new());
            }
        });
    }
}

impl Drop for Member {
    fn drop(&mut self) {
        self.end(MemberState::Failed, "ended without a result");
    }
}

fn heard(row: &mut MemberRow, now: Duration) {
    if row.state.is_live() {
        row.heard = now;
        row.beats += 1;
    }
}

/// Clean member text before either a live crawl or a durable answer displays it.
fn member_text(text: &str) -> String {
    let text: String = crate::tty::width::strip_ansi(text)
        .replace("\r\n", "\n")
        .chars()
        .map(|c| match c {
            '\r' => '\n',
            '\t' => ' ',
            c => c,
        })
        .filter(|c| *c == '\n' || !c.is_control())
        .collect();
    crate::notes_scan::neutralize_for_display(&text).into_owned()
}

/// The live crawl shows the most recent characters while a member works.
fn crawl_text(text: &str) -> String {
    let kept: Vec<char> = member_text(text).chars().collect();
    kept[kept.len().saturating_sub(CRAWL_CHARS)..]
        .iter()
        .collect()
}

/// Collapse `text` to its first non-blank line with control characters removed,
/// so no model-influenced string can break a row.
fn one_line(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control())
        .collect()
}

#[cfg(test)]
#[path = "roster_tests.rs"]
mod tests;

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 16:40 EST | Date: 2026-12-27
