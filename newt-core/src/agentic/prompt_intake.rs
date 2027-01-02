//! Deterministic prompt-comprehension intake for a single operator turn.
//!
//! The intake runs after a durable prompt receipt exists and before the model,
//! tool catalog, or action nudges run. It makes a small, inspectable decision:
//! whether the turn is an `ask`, `act`, `explain`, `research`, or harness-
//! selected `plan` turn; which atomic asks it contains; and whether an operator
//! decision remains unlocked.
//!
//! This is deliberately a bounded heuristic, not an LLM judge. The security
//! contract is fail-closed at the dispatcher: classification changes what is
//! advertised and what can run, while a fabricated tool call is still checked
//! against the resulting disposition at execution time.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::collections::BTreeSet;

/// Fixed, content-free marker appended inside the protected active-prompt
/// card. Keep this stable: `prompt_read` uses it to recognize only harness
/// owned augmented cards during replacement.
pub(crate) const PROMPT_COMPREHENSION_MODEL_CARD_PREFIX: &str = "[NEWT PROMPT COMPREHENSION v1]";

const MAX_ATOMIC_ASKS: usize = 64;
const MAX_DECISIONS: usize = 16;
// Reserve one slot for an overflow lock. Silently omitting the Nth unresolved
// decision would let a reply to the first N-1 decisions unlock execution.
const MAX_CONCRETE_DECISIONS: usize = MAX_DECISIONS - 1;
const MAX_ASK_BYTES: usize = 4_096;
const MAX_CLARIFICATION_BYTES: usize = 384;
/// Adjudication is one bounded side call, never a second agent turn. A batch
/// larger than this is refused outright and every candidate stays `Pending`.
pub const MAX_ADJUDICATION_BATCH: usize = 15;
pub(super) const PROMPT_COMPREHENSION_SCHEMA_V1: &str = "prompt_comprehension_manifest_v1";
pub(super) const PROMPT_COMPREHENSION_SCHEMA_V2: &str = "prompt_comprehension_manifest_v2";
/// #1971: adds `atomic_ask_kinds` and, for informational clauses only, their
/// text. A v3 reader accepts v1/v2 records unchanged — the new fields are
/// optional, and an absent list is exactly equivalent to an empty one.
pub(super) const PROMPT_COMPREHENSION_SCHEMA_V3: &str = "prompt_comprehension_manifest_v3";
pub(super) const PROMPT_COMPREHENSION_SCHEMA_CURRENT: &str = PROMPT_COMPREHENSION_SCHEMA_V3;

/// Where the live [`PromptDisposition`] came from, so the model card can say
/// so truthfully (#2051 review).
///
/// The card's provenance clause once said, unconditionally, that the harness
/// inferred the disposition from the operator's words and the operator did not
/// choose it. That is false under an explicit `/mode plan` or `/mode diagnose`,
/// which reach [`PromptIntake::enforce_read_only`] and narrow the turn on the
/// operator's own standing instruction. The two arms name the two callers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DispositionSource {
    /// Classified from the prompt text by the intake lexicon.
    Inferred,
    /// Narrowed after classification by a session setting the operator chose
    /// earlier (an operating mode); the prompt's own words did not decide it.
    SessionPolicy,
    /// Narrowed by a Plan clamp carried over from an earlier turn — armed by
    /// plan-before-act or `enter_plan_mode` and not yet approved (#2881). The
    /// operator set no mode; a plan is awaiting their approval.
    PendingPlan,
}

/// The harness-selected mode for one accepted prompt receipt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PromptDisposition {
    /// A decision is not locked; the harness asks a bounded batch and ends the
    /// turn before model inference.
    Ask,
    /// The task is ready for normal execution.
    Act,
    /// Answer or clarify, using tools under the session's existing authority.
    Explain,
    /// Gather evidence, using tools under the session's existing authority.
    Research,
    /// Read/recover and update only harness-owned session memory (the plan
    /// ledger and `<state>`); workspace, execution, network, capability-grant,
    /// and generic MCP mutation paths remain unavailable.
    Plan,
}

impl PromptDisposition {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::Act => "act",
            Self::Explain => "explain",
            Self::Research => "research",
            Self::Plan => "plan",
        }
    }

    /// Response style does not change the operator's configured allowance.
    /// `Ask` is terminal in the TUI and gets a zero-round defense in depth for
    /// headless callers.
    pub fn tool_round_limit(self, max: usize) -> usize {
        match self {
            Self::Ask => 0,
            Self::Act | Self::Explain | Self::Research | Self::Plan => max,
        }
    }
}

/// What one extracted clause *is* — an instruction to act on, or a fact the
/// operator stated (#1971).
///
/// Splitting clauses without asking this question is how a pure FYI became one
/// atomic ask with `disposition=act` and the full round budget: the intake had
/// no vocabulary for "the operator told me something" as distinct from "the
/// operator asked me to do something".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AskKind {
    /// Something to do. The historical and still-default reading.
    Instruction,
    /// Something stated. Carries content the turn must not lose, and carries
    /// **no authorization**.
    Informational,
}

impl AskKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Instruction => "instruction",
            Self::Informational => "informational",
        }
    }
}

/// One bounded clause extracted from a monolithic prompt. Text remains only in
/// memory, in the durable prompt receipt, and — for an informational clause
/// only — in the durable artifact; see [`PromptIntake::artifact_metadata`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AtomicAsk {
    text: String,
    kind: AskKind,
}

impl AtomicAsk {
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Whether this clause instructs or merely states.
    pub fn kind(&self) -> AskKind {
        self.kind
    }

    pub fn is_informational(&self) -> bool {
        self.kind == AskKind::Informational
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecisionStatus {
    Pending,
    Locked,
}

impl DecisionStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Locked => "locked",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecisionSource {
    Operator,
    Policy,
    AuthorizedAssumption,
}

impl DecisionSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Operator => "operator",
            Self::Policy => "policy",
            Self::AuthorizedAssumption => "authorized_assumption",
        }
    }
}

#[derive(Debug, Clone)]
pub struct DecisionLock {
    question: String,
    status: DecisionStatus,
    source: Option<DecisionSource>,
    /// The explicit interpretation the agent will proceed under. Present iff
    /// the lock source is [`DecisionSource::AuthorizedAssumption`]: an
    /// assumption may never be silently inferred, so a lock without stated
    /// text is invalid and [`PromptIntake::validate`] rejects it.
    assumption: Option<String>,
    /// An intake-bound overflow is not a decision the operator can answer in
    /// place. The operator must split the request before execution can resume.
    overflow: bool,
    /// The operator-supplied text this lock resolved to, when one is known —
    /// a classifier proposal's summary, or the `value` half of an explicit
    /// `N: value` reply (#2515 items 5/6 round 2). `None` when the reply gave
    /// no text (a bare `1:`) or the lock has another source; display falls
    /// back to `question` in that case.
    answer: Option<String>,
    /// The question the operator is shown for this decision, and the answers
    /// offered with it, when the adjudication side call wrote them. Display
    /// only: nothing here locks, and `question` stays the operator's own words.
    asked: Option<Asked>,
}

/// A decision as the model put it to the operator.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Asked {
    question: String,
    options: Vec<String>,
}

impl Asked {
    /// A question is shown only with at least two distinct answers to pick
    /// from; anything less is not a choice, and the decision is put in the
    /// operator's own words instead.
    fn from_model(question: &str, options: &[String]) -> Option<Self> {
        let one_line = |text: &str, limit| {
            let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
            truncate_chars(&line, limit)
        };
        let question = one_line(question, MAX_CLARIFICATION_BYTES);
        let mut kept: Vec<String> = Vec::new();
        for option in options {
            let option = one_line(option, MAX_OPTION_BYTES);
            if !option.is_empty() && !kept.contains(&option) && kept.len() < MAX_OPTIONS {
                kept.push(option);
            }
        }
        (!question.is_empty() && kept.len() >= 2).then_some(Self {
            question,
            options: kept,
        })
    }
}

/// The next decision the operator has to make, as a dialog shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Clarification {
    /// The question, and the operator's own words when the question is not
    /// those words.
    pub text: String,
    /// Answers to pick from. Never empty: with nothing written for this
    /// decision, the one offer is the operator's words as they stand.
    pub options: Vec<String>,
}

/// Most options one decision may offer, and the longest one.
const MAX_OPTIONS: usize = 6;
const MAX_OPTION_BYTES: usize = 120;

/// The answer value of a decision the operator left for a conversation
/// (`/discuss`). Shown to the model as open, never as a choice.
const LEFT_OPEN: &str = "left open, to talk through";

/// The offer for a decision no one wrote options for.
const AS_WRITTEN: &str = "as I wrote it";

impl DecisionLock {
    pub fn question(&self) -> &str {
        &self.question
    }

    pub fn status(&self) -> DecisionStatus {
        self.status
    }

    pub fn source(&self) -> Option<DecisionSource> {
        self.source
    }

    pub fn is_overflow(&self) -> bool {
        self.overflow
    }

    /// The recorded assumption for an [`DecisionSource::AuthorizedAssumption`]
    /// lock. `None` for pending decisions and for operator answers — auditing
    /// must be able to tell a stated operator answer from a model-adjudicated
    /// assumption, so the two never share a representation.
    pub fn assumption(&self) -> Option<&str> {
        self.assumption.as_deref()
    }

    /// The confirmed answer text for a lock, falling back to the question
    /// when no answer text is known (#2515 items 5/6 round 2).
    pub fn answer_or_question(&self) -> &str {
        self.answer.as_deref().unwrap_or(&self.question)
    }
}

/// One candidate handed to the adjudicator. `id` is the 1-based ordinal the
/// model must echo back; it indexes the CANDIDATE list, never the decision
/// vector, so a model reply can never address a decision that was not offered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AdjudicationCandidate {
    pub id: usize,
    pub question: String,
}

/// One adjudicated verdict. This is the entire authority the model has. It
/// may say "the operator delegated this" or "the operator already decided
/// this", each with the interpretation it will proceed under; or it may word
/// the question the operator is asked and the answers offered. It cannot
/// lock, cannot unlock, and cannot name a decision that was not in the
/// candidate batch.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct AdjudicationVerdict {
    pub decision_id: usize,
    #[serde(default)]
    pub delegated_to_agent: bool,
    /// The item states its own choice; nothing is open.
    #[serde(default)]
    pub already_decided: bool,
    #[serde(default)]
    pub assumption: String,
    /// For a decision that stays the operator's: the question to put to them.
    #[serde(default)]
    pub question: String,
    /// And the answers to offer with it.
    #[serde(default)]
    pub options: Vec<String>,
}

/// Why an adjudication batch was refused wholesale. Fail-closed: the candidates
/// stay `Pending` and the operator is asked.
///
/// A side call that errors, times out, or returns malformed output is NOT
/// represented here — that is handled where the call is made, by returning the
/// intake untouched. This type is only for a batch the harness refuses to send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdjudicationRefusal {
    /// More candidates than one bounded side call may adjudicate.
    BatchTooLarge { candidates: usize, bound: usize },
}

/// Content-bearing in-memory comprehension result. Its public accessors expose
/// counts and bounded asks for UI rendering; [`PromptIntake::artifact_metadata`]
/// is the text-free persistence projection.
#[derive(Debug, Clone)]
pub struct PromptComprehensionManifest {
    atomic_asks: Vec<AtomicAsk>,
    decisions: Vec<DecisionLock>,
}

impl PromptComprehensionManifest {
    pub fn atomic_asks(&self) -> &[AtomicAsk] {
        &self.atomic_asks
    }

    /// The clauses that STATE rather than ask (#1971).
    pub fn informational_asks(&self) -> impl Iterator<Item = &AtomicAsk> {
        self.atomic_asks.iter().filter(|a| a.is_informational())
    }

    pub fn decision_count(&self) -> usize {
        self.decisions.len()
    }

    pub fn decisions(&self) -> &[DecisionLock] {
        &self.decisions
    }

    pub fn pending_decision_count(&self) -> usize {
        self.decisions
            .iter()
            .filter(|decision| decision.status == DecisionStatus::Pending)
            .count()
    }

    pub fn locked_decision_count(&self) -> usize {
        self.decisions
            .iter()
            .filter(|decision| decision.status == DecisionStatus::Locked)
            .count()
    }
}

/// The validated intake passed through the harness for one turn.
#[derive(Debug, Clone)]
pub struct PromptIntake {
    manifest: PromptComprehensionManifest,
    disposition: PromptDisposition,
    /// The disposition selected from the task itself. An unresolved decision
    /// temporarily changes the live disposition to `Ask`; an explicit answer
    /// restores this value once every decision is locked.
    post_lock_disposition: PromptDisposition,
    /// Whether the live disposition is the lexicon's reading of the prompt or
    /// a session policy's narrowing of it. Read by the model card only.
    source: DispositionSource,
    /// Why the LAST clarification reply failed to lock the batch, if it did.
    ///
    /// #1689 item 1. Set only by [`Self::resolve_with_operator_answer`]; a
    /// freshly analyzed intake has none. The harness reads it to say what was
    /// wrong instead of re-emitting the identical block, which is the whole
    /// difference between a blocked session and one that looks hung.
    last_rejection: Option<ClarificationRejection>,
    /// Sub-agents will carry out a plan this turn submits (#3384). Read by the
    /// model card only; never changes the disposition.
    plan_handoff: bool,
    /// A classifier's read of an operator reply that carried no explicit
    /// ordinal, offered but not yet acted on (#2517 — "confirm-then-lock").
    ///
    /// Single-shot: [`Self::resolve_with_operator_answer`] either locks it
    /// (the very next reply is a bare affirmation) or discards it (anything
    /// else — including a reply that looks like a NEW attempt at an answer).
    /// It never survives a second turn and never locks on its own; only an
    /// operator confirmation following it can. This is what keeps a
    /// classifier's guess from becoming the same silent inference the
    /// harness has always refused to do from a bare "continue" — the guess
    /// is shown, named, and requires its own explicit yes.
    proposed_answer: Option<ProposedAnswer>,
    /// The proposal that was outstanding when the LAST refusal happened, if
    /// any (#2517 follow-up, addendum item 5). A classifier's proposal is
    /// consumed unconditionally by the next reply (see
    /// [`Self::resolve_with_operator_answer`]), so a reply that fails to
    /// parse as an ordinal — `NoOrdinals` / `ReadsAsQuestion` — silently drops
    /// it with nothing said. This mirrors it into the refusal text instead of
    /// letting the operator lose track of whether it is still on the table.
    last_rejection_proposal: Option<ProposedAnswer>,
}

/// A single classifier-proposed decision, named for display in
/// [`PromptIntake::proposed_answer_notice`] and resolved back to a `decisions`
/// index in [`PromptIntake::resolve_with_operator_answer`].
#[derive(Debug, Clone, PartialEq, Eq)]
struct ProposedAnswer {
    /// Absolute index into `manifest.decisions` — NOT the displayed ordinal,
    /// which shifts as other decisions lock (same reasoning as
    /// `pending_indices`).
    index: usize,
    /// A short, human-readable label for what the classifier read the reply
    /// as choosing, shown back to the operator so a wrong guess is obvious
    /// before it can be confirmed.
    summary: String,
}

/// Exact-match affirmations that confirm a pending classifier proposal.
/// Deliberately a closed, exact-match list rather than a substring scan —
/// the classifier already did the semantic work; this step is a narrow,
/// auditable lexical check, not a second round of inference.
const CONFIRMATION_WORDS: &[&str] = &[
    "y",
    "yes",
    "yes.",
    "yep",
    "yeah",
    "yup",
    "correct",
    "right",
    "confirm",
    "confirmed",
    "ok",
    "okay",
    "sure",
    "do it",
    "go ahead",
    "proceed",
    "that one",
    "that's right",
    "sounds right",
];

impl PromptIntake {
    /// Analyze a new operator prompt before any model-visible work begins,
    /// classifying its disposition against `lexicon` (#1260 — the operator's
    /// `[intake]` overrides; [`DispositionLexicon::default`] = built-ins).
    pub fn analyze_with(prompt: &str, lexicon: &DispositionLexicon) -> Self {
        let mut intake = Self::analyze(prompt);
        if prompt.trim().is_empty() {
            return intake; // the empty-prompt Ask terminal is not lexicon-driven
        }
        // Re-derive the lexicon-driven part. Ask KINDS are lexicon-driven too
        // (#1971), so the asks are re-extracted rather than reused; decisions
        // depend only on ask text, which the re-extraction reproduces.
        let (asks, _) = extract_atomic_asks_with(prompt, lexicon);
        intake.post_lock_disposition = infer_disposition_with(prompt, &asks, lexicon);
        intake.manifest.atomic_asks = asks;
        if intake.disposition != PromptDisposition::Ask {
            intake.disposition = intake.post_lock_disposition;
        }
        debug_assert!(intake.validate().is_ok());
        intake
    }

    /// Comprehend an operator's answer to a plan-approval discussion (#3370).
    /// Its clauses are feedback for the planner, including any questions, not
    /// a new batch of decisions to put back to the operator. Keep their text
    /// and kinds, but keep authority at Plan until the plan is approved.
    pub fn plan_feedback_with(feedback: &str, lexicon: &DispositionLexicon) -> Self {
        let mut intake = Self::analyze_with(feedback, lexicon);
        intake.manifest.decisions.clear();
        intake.disposition = PromptDisposition::Plan;
        intake.post_lock_disposition = PromptDisposition::Plan;
        intake.source = DispositionSource::PendingPlan;
        debug_assert!(intake.validate().is_ok());
        intake
    }

    /// Comprehend a bare continuation that resumes an accepted objective
    /// (#2332): the nudge's own asks, with the objective's recorded
    /// `disposition`, so a one-word nudge neither widens nor narrows the task.
    /// `Ask` is never an accepted objective's authority; given one, or a nudge
    /// that itself needs a decision, the nudge's own reading stands.
    pub fn resume_with(
        nudge: &str,
        disposition: PromptDisposition,
        lexicon: &DispositionLexicon,
    ) -> Self {
        let mut intake = Self::analyze_with(nudge, lexicon);
        if disposition != PromptDisposition::Ask && intake.disposition != PromptDisposition::Ask {
            intake.disposition = disposition;
            intake.post_lock_disposition = disposition;
        }
        debug_assert!(intake.validate().is_ok());
        intake
    }

    /// Analyze a new operator prompt before any model-visible work begins.
    pub fn analyze(prompt: &str) -> Self {
        if prompt.trim().is_empty() {
            let intake = Self {
                manifest: PromptComprehensionManifest {
                    atomic_asks: vec![AtomicAsk {
                        text: "(empty operator prompt)".to_string(),
                        kind: AskKind::Instruction,
                    }],
                    decisions: vec![DecisionLock {
                        question: "Provide a non-empty task before execution.".to_string(),
                        status: DecisionStatus::Pending,
                        source: None,
                        assumption: None,
                        overflow: false,
                        answer: None,
                        asked: None,
                    }],
                },
                disposition: PromptDisposition::Ask,
                post_lock_disposition: PromptDisposition::Explain,
                source: DispositionSource::Inferred,
                last_rejection: None,
                plan_handoff: false,
                proposed_answer: None,
                last_rejection_proposal: None,
            };
            debug_assert!(intake.validate().is_ok());
            return intake;
        }
        let (atomic_asks, atomic_overflow) = extract_atomic_asks(prompt);
        let post_lock_disposition = infer_disposition(prompt, &atomic_asks);
        let (mut decisions, decision_overflow) = extract_decisions(&atomic_asks);
        if atomic_overflow || decision_overflow {
            decisions.push(overflow_decision());
        }
        let disposition = if decisions
            .iter()
            .any(|decision| decision.status == DecisionStatus::Pending)
        {
            PromptDisposition::Ask
        } else {
            post_lock_disposition
        };
        let intake = Self {
            manifest: PromptComprehensionManifest {
                atomic_asks,
                decisions,
            },
            disposition,
            post_lock_disposition,
            source: DispositionSource::Inferred,
            last_rejection: None,
            plan_handoff: false,
            proposed_answer: None,
            last_rejection_proposal: None,
        };
        debug_assert!(intake.validate().is_ok());
        intake
    }

    pub fn disposition(&self) -> PromptDisposition {
        self.disposition
    }

    /// Select an explicit non-action disposition for this accepted intake.
    ///
    /// Operating modes are applied after deterministic prompt intake. They may
    /// choose `Explain`, `Research`, or `Plan`, but must never turn a pending
    /// `Ask` into executable work or select `Act`. Updating both live and
    /// post-lock state keeps the model card, durable artifact, advertised
    /// catalog, and dispatcher on one effective disposition.
    pub fn enforce_read_only(&mut self, disposition: PromptDisposition) {
        if !matches!(
            disposition,
            PromptDisposition::Explain | PromptDisposition::Research | PromptDisposition::Plan
        ) {
            debug_assert!(false, "read-only disposition required");
            return;
        }
        if self.disposition != PromptDisposition::Ask {
            self.disposition = disposition;
            self.post_lock_disposition = disposition;
            // The narrowing came from a session setting, not the prompt; the
            // card must not claim the operator had no hand in it.
            self.source = DispositionSource::SessionPolicy;
        }
        debug_assert!(self.validate().is_ok());
    }

    /// Tell a Plan card that sub-agents carry the submitted plan out (#3384).
    /// Only the card changes; the disposition and every grant are untouched.
    pub fn announce_plan_handoff(&mut self, sub_agents_will_implement: bool) {
        self.plan_handoff = sub_agents_will_implement;
    }

    /// Re-attribute a Plan narrowing to a carried-over, unapproved plan clamp
    /// rather than an operator mode (#2881). Only a turn already narrowed to
    /// `Plan` by [`Self::enforce_read_only`] changes; the disposition itself
    /// is untouched, so this can never widen authority.
    pub fn attribute_narrowing_to_pending_plan(&mut self) {
        if self.source == DispositionSource::SessionPolicy
            && self.disposition == PromptDisposition::Plan
        {
            self.source = DispositionSource::PendingPlan;
        }
    }

    /// Whether the live disposition was inferred from the prompt or narrowed
    /// by a session policy the operator set, or by a pending plan.
    pub fn disposition_source(&self) -> DispositionSource {
        self.source
    }

    pub fn atomic_asks(&self) -> &[AtomicAsk] {
        self.manifest.atomic_asks()
    }

    pub fn manifest(&self) -> &PromptComprehensionManifest {
        &self.manifest
    }

    /// Render the complete bounded clarification batch for the operator. This
    /// content intentionally never enters model/system context or artifact
    /// metadata; it is presented directly by the harness and the turn ends.
    pub fn clarification_batch(&self) -> String {
        let pending = self.pending_indices();
        if pending.is_empty() {
            return String::new();
        }

        // #1689 item 3: singular phrasing for a single item. "these decisions"
        // and "every item" over a one-item list is what made a COMPLETE batch
        // read as a truncated one, and sent an operator hunting for output that
        // had never been withheld.
        let mut rendered = String::from(if pending.len() == 1 {
            "I need this decision locked before I can execute. Reply with an explicit ordinal, for example `1: …`:\n"
        } else {
            "I need these decisions locked before I can execute. Reply using an explicit ordinal for every item, for example `1: …`:\n"
        });
        // #1689 item 4: ordinals come from the SAME mapping the resolver reads
        // (`pending_indices`), so a displayed "3." is always the "3:" that
        // resolves. The old code enumerated BEFORE filtering, numbering by
        // absolute position in `decisions` while the resolver indexed into the
        // pending-only slice. Unreachable today only because locking is
        // all-or-nothing; the moment anything locks a decision on its own — the
        // policy resolver the comment below anticipates — the two diverge, and
        // the gate starts displaying "3." while accepting only "1:".
        for (ordinal, index) in pending.iter().enumerate() {
            let decision = &self.manifest.decisions[*index];
            let question = truncate_chars(&decision.question, MAX_CLARIFICATION_BYTES);
            rendered.push_str(&format!("{}. {}\n", ordinal + 1, question));
        }
        // #2517: named on every batch, not only after a rejection — the
        // operator's first reaction to a locked-format prompt is often to
        // want to talk about it, not to retype it correctly.
        rendered.push_str("(`/discuss` leaves these open and returns to chat.)\n");
        rendered.trim_end().to_string()
    }

    /// Why the last clarification reply was refused, if it was (#1689 item 1).
    ///
    /// `None` on a freshly analyzed intake and after a reply that locked the
    /// batch. The harness prints [`ClarificationRejection::explain`] above the
    /// re-emitted batch so a second identical block is never the whole
    /// response to a rejected answer.
    pub fn last_rejection(&self) -> Option<&ClarificationRejection> {
        self.last_rejection.as_ref()
    }

    /// The first decision still pending, as a dialog puts it: the question
    /// and the answers on offer. `None` when nothing is pending.
    pub fn next_clarification(&self) -> Option<Clarification> {
        let pending = self.pending_indices();
        let decision = &self.manifest.decisions[*pending.first()?];
        let own = truncate_chars(&decision.question, MAX_CLARIFICATION_BYTES);
        // An overflow cannot be answered in place; its text says what to do.
        if decision.overflow {
            return Some(Clarification {
                text: own,
                options: Vec::new(),
            });
        }
        let count = match pending.len() {
            1 => String::new(),
            n => format!("Decision 1 of {n}. "),
        };
        Some(match &decision.asked {
            Some(asked) => Clarification {
                text: format!("{count}{}\nYou wrote: {own}", asked.question),
                options: asked.options.clone(),
            },
            None => Clarification {
                text: format!("{count}Before I act on this, how should I read it?\n{own}"),
                options: vec![AS_WRITTEN.to_string()],
            },
        })
    }

    /// Where each decision the harness raised on this request stands, one line
    /// each, for the model that carries the request out. A reply such as `1`
    /// answers the harness's question; without this the model sees the bare
    /// reply and nothing of what it settled.
    pub fn decision_notes(&self) -> String {
        self.manifest
            .decisions
            .iter()
            .filter_map(|decision| {
                let stands = match (decision.source?, decision.answer.as_deref()) {
                    (DecisionSource::Policy, _) => return None,
                    (DecisionSource::AuthorizedAssumption, _) => format!(
                        "assumed, and shown to the operator: {}",
                        decision.assumption.as_deref()?
                    ),
                    (DecisionSource::Operator, Some(LEFT_OPEN)) => "left open by the operator, \
                        whose `/discuss` asks to talk it through with you first; lay out the \
                        choice, do not make it for them"
                        .to_string(),
                    (DecisionSource::Operator, Some(answer)) => {
                        format!("the operator answered: {answer}")
                    }
                    (DecisionSource::Operator, None) => {
                        "the operator confirmed it as written".to_string()
                    }
                };
                Some(format!(
                    "- \"{}\": {stands}\n",
                    truncate_chars(&decision.question, MAX_CLARIFICATION_BYTES)
                ))
            })
            .collect()
    }

    /// Offer a classifier's read of a non-explicit reply, naming which
    /// PENDING decision (displayed ordinal, 1-based) it believes the operator
    /// meant and a short label for what that choice was. Ignored — returns an
    /// unchanged clone — if `ordinal` is not currently pending: a stale or
    /// out-of-range proposal must never silently attach to the wrong item.
    ///
    /// This only OFFERS; nothing locks until [`Self::resolve_with_operator_answer`]
    /// sees the operator's own next reply confirm it (#2517).
    pub fn propose_answer(&self, ordinal: usize, summary: impl Into<String>) -> Self {
        let mut proposed = self.clone();
        let pending = proposed.pending_indices();
        let Some(index) = ordinal.checked_sub(1).and_then(|i| pending.get(i).copied()) else {
            return proposed;
        };
        proposed.proposed_answer = Some(ProposedAnswer {
            index,
            summary: summary.into(),
        });
        proposed
    }

    /// One line naming the classifier's proposal and how to confirm or
    /// override it, or `None` if nothing is proposed. Shown in place of the
    /// ordinary rejection — a proposal is progress, not a refusal.
    pub fn proposed_answer_notice(&self) -> Option<String> {
        let proposal = self.proposed_answer.as_ref()?;
        let ordinal = self.proposal_ordinal(proposal);
        Some(format!(
            "I read that as choosing {ordinal}: \"{}\" — reply `yes` to lock it, \
             or answer explicitly (`{ordinal}: …`) if that's not right.",
            proposal.summary
        ))
    }

    /// The displayed ordinal (1-based) a proposal's absolute `decisions`
    /// index currently maps to. Shared by [`Self::proposed_answer_notice`]
    /// and [`Self::last_rejection_explanation`] so the two can never disagree
    /// about which numbered item a proposal names.
    fn proposal_ordinal(&self, proposal: &ProposedAnswer) -> usize {
        self.pending_indices()
            .iter()
            .position(|&i| i == proposal.index)
            .map_or(0, |p| p + 1)
    }

    /// Why the last clarification reply was refused, PLUS a reminder that a
    /// classifier's proposal is still on the table when one was outstanding
    /// at the time (addendum item 5) — `None` when nothing was refused.
    ///
    /// This is the one place refusal text is assembled; the harness prints
    /// this instead of calling [`ClarificationRejection::explain`] directly,
    /// so the proposal reminder can never be added at one call site and
    /// missed at another.
    pub fn last_rejection_explanation(&self) -> Option<String> {
        let rejection = self.last_rejection.as_ref()?;
        let mut text = rejection.explain();
        if let Some(proposal) = self.last_rejection_proposal.as_ref() {
            let ordinal = self.proposal_ordinal(proposal);
            text.push_str(&format!(
                "\n(the reading I proposed is still waiting — reply `yes` to take it: \
                 {ordinal}: \"{}\".)",
                proposal.summary
            ));
        }
        Some(text)
    }

    /// Addendum item 6: one "locked N: answer" line per decision that was
    /// `Pending` in `previous` and is `Locked` in `self` — the confirmation
    /// printed for the one moment that changes state, so a wrong lock is
    /// visible before the turn proceeds. The ordinal is `previous`'s own
    /// displayed numbering (the same mapping [`Self::clarification_batch`]
    /// rendered when the operator answered it), never renumbered against
    /// `self`, where a lock has already removed the item from "pending".
    ///
    /// #2515 items 5/6 round 2: names the ANSWER a proposal or an explicit
    /// `N: value` supplied, not the question, so the confirmation reads as
    /// "what you got" rather than "what was asked" — falling back to the
    /// question only when no answer text is known ([`DecisionLock::answer_or_question`]).
    pub fn newly_locked_lines(&self, previous: &Self) -> Vec<String> {
        previous
            .pending_indices()
            .iter()
            .enumerate()
            .filter_map(|(position, &index)| {
                let decision = self.manifest.decisions.get(index)?;
                (decision.status == DecisionStatus::Locked).then(|| {
                    if decision.answer.as_deref() == Some(LEFT_OPEN) {
                        format!("left open {}: {}", position + 1, decision.question)
                    } else {
                        format!("locked {}: {}", position + 1, decision.answer_or_question())
                    }
                })
            })
            .collect()
    }

    /// The absolute `decisions` indices that are still pending, in order.
    ///
    /// #1689 item 4. This is the ONE mapping between a displayed ordinal and a
    /// decision: position `n` here is the ordinal `n + 1` the operator types,
    /// for both [`Self::clarification_batch`] and `explicit_answer_indices`.
    /// Keeping render and resolve on one function is what makes them unable to
    /// disagree, rather than merely observed to agree.
    fn pending_indices(&self) -> Vec<usize> {
        self.manifest
            .decisions
            .iter()
            .enumerate()
            .filter_map(|(index, decision)| {
                (decision.status == DecisionStatus::Pending).then_some(index)
            })
            .collect()
    }

    /// Resolve only explicit operator answers against this pending manifest.
    ///
    /// A decision locks only on its explicit ordinal (`1: …`, `2: …`).
    /// This deliberately rejects acknowledgements such as `continue`: an LLM
    /// must never infer a decision value merely because the operator resumed
    /// the conversation.
    pub fn resolve_with_operator_answer(&self, answer: &str) -> Self {
        // An empty first receipt has no task semantics to preserve. Its direct
        // clarification answer is therefore a new operator task under the
        // same prompt root and must receive a fresh, fail-closed intake.
        if self
            .manifest
            .atomic_asks
            .first()
            .is_some_and(|ask| ask.text == "(empty operator prompt)")
        {
            return Self::analyze(answer);
        }
        // `/discuss` leaves the gate. The operator would rather talk than
        // answer, so every pending decision is recorded as left open, by them,
        // and the turn that follows is a conversation: it explains, it does
        // not carry the request out. This used to run one side call and put
        // the same batch back, which is a loop with no way out but `/new`.
        if discussion_request(answer).is_some() {
            let mut resolved = self.clone();
            resolved.last_rejection = None;
            resolved.last_rejection_proposal = None;
            resolved.proposed_answer = None;
            for decision in &mut resolved.manifest.decisions {
                if decision.status == DecisionStatus::Pending {
                    decision.status = DecisionStatus::Locked;
                    decision.source = Some(DecisionSource::Operator);
                    decision.answer = Some(LEFT_OPEN.to_string());
                }
            }
            resolved.disposition = PromptDisposition::Explain;
            resolved.post_lock_disposition = PromptDisposition::Explain;
            debug_assert!(resolved.validate().is_ok());
            return resolved;
        }
        // Overflow means the original request exceeded the bounded intake
        // representation. No answer can safely prove every omitted ask is
        // resolved, so retain Ask until the operator starts a smaller task.
        if self
            .manifest
            .decisions
            .iter()
            .any(DecisionLock::is_overflow)
        {
            return self.clone();
        }
        let mut resolved = self.clone();
        // Addendum item 5: cleared up front so a stale proposal from an
        // EARLIER rejection's explanation never survives into this one's.
        resolved.last_rejection_proposal = None;
        // #2515 items 5/6 round 2: a classifier's proposal now survives a
        // refusal — it is cleared ONLY on lock, on an explicit reply that
        // gives real ordinals (a "new attempt", Ok or OutOfRange),
        // or by `propose_answer` replacing it outright. A bare confirmation
        // word locks it on ANY turn it is still outstanding, not only the
        // very next one.
        let outstanding_proposal = resolved.proposed_answer.clone();
        if let Some(proposal) = outstanding_proposal.clone() {
            let normalized = answer.trim().to_ascii_lowercase();
            // The notice numbers its reading ("choosing 2: …"), so that
            // number alone accepts it, the same as `yes`.
            let names_proposal = normalized
                .trim_end_matches(ORDINAL_SEPARATORS)
                .trim_end()
                .parse()
                == Ok(resolved.proposal_ordinal(&proposal));
            if names_proposal || CONFIRMATION_WORDS.contains(&normalized.as_str()) {
                resolved.proposed_answer = None;
                if let Some(decision) = resolved.manifest.decisions.get_mut(proposal.index) {
                    decision.status = DecisionStatus::Locked;
                    decision.source = Some(DecisionSource::Operator);
                    decision.answer = Some(proposal.summary);
                }
                resolved.last_rejection = None;
                resolved.disposition = if resolved.manifest.pending_decision_count() == 0 {
                    resolved.post_lock_disposition
                } else {
                    PromptDisposition::Ask
                };
                debug_assert!(resolved.validate().is_ok());
                return resolved;
            }
        }
        // #1689 item 4: the same mapping `clarification_batch` renders from.
        let pending = resolved.pending_indices();

        match explicit_answer_outcome(answer, &pending) {
            Ok(indices) => {
                // A real ordinal reply is a new attempt — whatever it names,
                // an outstanding proposal is no longer the operator's most
                // recent word on the batch.
                resolved.proposed_answer = None;
                for (index, value) in indices {
                    let decision = &mut resolved.manifest.decisions[index];
                    decision.status = DecisionStatus::Locked;
                    decision.source = Some(DecisionSource::Operator);
                    decision.answer = value;
                }
                resolved.last_rejection = None;
            }
            // #1689 item 1: carry WHY, so the harness can say something other
            // than the identical block a second time.
            Err(rejection) => {
                // Addendum item 5: only the two kinds a bare, non-ordinal
                // reply produces (`NoOrdinals`/`ReadsAsQuestion`) are the ones
                // a classifier proposal was offered against — `OutOfRange`
                // means the operator DID give ordinals (a new attempt), so
                // the proposal is discarded same as the Ok arm;
                // there is nothing ambiguous for it to still apply to.
                if matches!(
                    rejection,
                    ClarificationRejection::NoOrdinals | ClarificationRejection::ReadsAsQuestion
                ) {
                    // The proposal is a non-ordinal reply's refusal too, so it
                    // stays in `resolved.proposed_answer` (never taken above)
                    // for a later `yes` to confirm; mirrored here only for
                    // THIS turn's refusal text.
                    resolved.last_rejection_proposal = outstanding_proposal;
                } else {
                    resolved.proposed_answer = None;
                }
                resolved.last_rejection = Some(rejection);
            }
        }

        resolved.disposition = if resolved.manifest.pending_decision_count() == 0 {
            resolved.post_lock_disposition
        } else {
            PromptDisposition::Ask
        };
        debug_assert!(resolved.validate().is_ok());
        resolved
    }

    /// The pending, non-overflow decisions offered to the adjudicator, in
    /// order. The heuristic alone decides what appears here; adjudication is
    /// strictly a filter over this list (#1749).
    pub fn adjudication_candidates(&self) -> Vec<AdjudicationCandidate> {
        self.candidate_indices()
            .into_iter()
            .enumerate()
            .map(|(ordinal, index)| AdjudicationCandidate {
                id: ordinal + 1,
                question: self.manifest.decisions[index].question.clone(),
            })
            .collect()
    }

    /// Absolute `decisions` indices eligible for adjudication.
    fn candidate_indices(&self) -> Vec<usize> {
        self.manifest
            .decisions
            .iter()
            .enumerate()
            .filter_map(|(index, decision)| {
                (decision.status == DecisionStatus::Pending && !decision.overflow).then_some(index)
            })
            .collect()
    }

    /// Apply model verdicts under harness-owned rules. The model proposes; this
    /// function is the only thing that may move state, and the ONLY transition
    /// it can perform is `Pending -> Locked(AuthorizedAssumption)`:
    ///
    /// * a `decision_id` outside the candidate batch is discarded;
    /// * `delegated_to_agent: false` leaves the decision pending;
    /// * an empty/whitespace assumption is refused — an assumption is never
    ///   silently inferred (#1749);
    /// * an already-locked decision is never touched, so a model cannot
    ///   overwrite or re-source an operator answer;
    /// * a duplicate `decision_id` after the first is discarded.
    ///
    /// An oversized batch refuses wholesale rather than adjudicating a prefix.
    pub fn apply_adjudications(
        &self,
        verdicts: &[AdjudicationVerdict],
    ) -> Result<Self, AdjudicationRefusal> {
        let candidates = self.candidate_indices();
        if candidates.len() > MAX_ADJUDICATION_BATCH {
            return Err(AdjudicationRefusal::BatchTooLarge {
                candidates: candidates.len(),
                bound: MAX_ADJUDICATION_BATCH,
            });
        }

        let mut resolved = self.clone();
        let mut seen = BTreeSet::new();
        for verdict in verdicts {
            let Some(index) = verdict
                .decision_id
                .checked_sub(1)
                .and_then(|ordinal| candidates.get(ordinal).copied())
            else {
                continue;
            };
            let decision = &mut resolved.manifest.decisions[index];
            let assumption = verdict.assumption.trim();
            if !(verdict.delegated_to_agent || verdict.already_decided) || assumption.is_empty() {
                // Still the operator's to answer. The model may word the
                // question and the answers on offer; that changes what is
                // shown, never what is locked.
                if decision.status == DecisionStatus::Pending && decision.asked.is_none() {
                    decision.asked = Asked::from_model(&verdict.question, &verdict.options);
                }
                continue;
            }
            if !seen.insert(index) {
                continue;
            }
            debug_assert_eq!(decision.status, DecisionStatus::Pending);
            decision.status = DecisionStatus::Locked;
            decision.source = Some(DecisionSource::AuthorizedAssumption);
            decision.assumption = Some(
                truncate_chars(assumption, MAX_CLARIFICATION_BYTES)
                    .trim()
                    .to_string(),
            );
        }

        resolved.disposition = if resolved.manifest.pending_decision_count() == 0 {
            resolved.post_lock_disposition
        } else {
            PromptDisposition::Ask
        };
        debug_assert!(resolved.validate().is_ok());
        Ok(resolved)
    }

    /// Absolute indices of model-authorized locks, in order. Position `n` here
    /// is the ordinal `n + 1` the operator types to `/settings permissions decisions reopen`. It is its own
    /// numbering — deliberately NOT shared with the clarification ordinals,
    /// which the resolver reads (#1689 item 4).
    fn assumption_indices(&self) -> Vec<usize> {
        self.manifest
            .decisions
            .iter()
            .enumerate()
            .filter_map(|(index, decision)| {
                (decision.source == Some(DecisionSource::AuthorizedAssumption)).then_some(index)
            })
            .collect()
    }

    /// One operator-facing line per model-authorized assumption. An assumption
    /// the operator never sees is indistinguishable from a silent guess, so
    /// every lock states its interpretation and how to reopen it.
    pub fn authorized_assumption_notices(&self) -> Vec<String> {
        self.assumption_indices()
            .into_iter()
            .enumerate()
            .filter_map(|(ordinal, index)| {
                let assumption = self.manifest.decisions[index].assumption.as_deref()?;
                Some(format!(
                    "Assuming: {assumption} — `/settings permissions decisions reopen {}` to reopen",
                    ordinal + 1
                ))
            })
            .collect()
    }

    /// Reopen a model-authorized assumption by its reopen ordinal.
    /// Operator answers are NOT reversible this way: reopening exists to
    /// undo the harness's own inference, not to discard what the operator said.
    pub fn undo_lock(&self, ordinal: usize) -> Option<Self> {
        let index = *self.assumption_indices().get(ordinal.checked_sub(1)?)?;
        let mut reopened = self.clone();
        let decision = &mut reopened.manifest.decisions[index];
        decision.status = DecisionStatus::Pending;
        decision.source = None;
        decision.assumption = None;
        reopened.disposition = PromptDisposition::Ask;
        debug_assert!(reopened.validate().is_ok());
        Some(reopened)
    }

    /// Test-only: append `extra` pending candidates beyond what the parser can
    /// produce. `MAX_CONCRETE_DECISIONS` already caps `analyze` at
    /// `MAX_ADJUDICATION_BATCH`, so the adjudication bound is defense in depth
    /// against a future parser bound raise — unreachable through parsing, and
    /// therefore only provable through a direct constructor.
    #[cfg(test)]
    pub(super) fn with_extra_pending_candidates(&self, extra: usize) -> Self {
        let mut widened = self.clone();
        for index in 0..extra {
            widened.manifest.decisions.push(DecisionLock {
                question: format!("Choose the smallest fix for extra-module-{index}."),
                status: DecisionStatus::Pending,
                source: None,
                assumption: None,
                overflow: false,
                answer: None,
                asked: None,
            });
        }
        widened.disposition = PromptDisposition::Ask;
        widened
    }

    /// Count of locks whose authority is model adjudication rather than an
    /// operator answer. Auditing must be able to tell the two apart.
    pub fn authorized_assumption_count(&self) -> usize {
        self.assumption_indices().len()
    }

    /// Content-free model projection placed inside the protected active-prompt
    /// card. It contains no prompt, decision, or clarification text.
    pub fn model_card(&self) -> String {
        let pending = self.manifest.pending_decision_count();
        let locked = self.manifest.locked_decision_count();
        // #2051: one owner for every sentence the harness says about the
        // disposition. The block carries the action line plus the provenance
        // and privacy clauses — without them a small model reads the action
        // line as an operator-imposed rule and reports its compliance.
        let voices = super::DispositionVoices::default();
        let mut instruction = voices.card_block(self.disposition, self.source);
        if self.plan_handoff && self.disposition == PromptDisposition::Plan {
            instruction.push('\n');
            instruction.push_str(&voices.plan_handoff);
        }
        let prompt = self
            .manifest
            .atomic_asks
            .iter()
            .map(AtomicAsk::text)
            .collect::<Vec<_>>()
            .join("\n");
        let refinement = request_refinement_model_card(&prompt);
        let mut card = format!(
            "{PROMPT_COMPREHENSION_MODEL_CARD_PREFIX}\n\
             disposition: {}\n\
             atomic_ask_count: {}\n\
             decision_count: {}\n\
             pending_decision_count: {pending}\n\
             locked_decision_count: {locked}\n\
             {instruction}",
            self.disposition.as_str(),
            self.manifest.atomic_asks.len(),
            self.manifest.decisions.len(),
        );
        if !refinement.is_empty() {
            card.push('\n');
            card.push_str(&refinement);
        }
        // #1971: the stated facts, VERBATIM and named as facts.
        //
        // This is the one place the card is not content-free, and the exception
        // is the whole point of the fix. A clause the harness has decided
        // carries no authorization is exactly the clause most likely to be
        // dropped — the evidenced session turned a 92-byte statement into
        // `atomic_ask_count: 1` and nothing else, and the fact it stated was
        // never acted on or mentioned again. A count cannot be read back; the
        // text can.
        let noted: Vec<&str> = self
            .manifest
            .informational_asks()
            .map(AtomicAsk::text)
            .collect();
        if !noted.is_empty() {
            card.push_str(
                "\nnoted_facts: the operator STATED the following; they carry no request to act\n",
            );
            for fact in noted {
                card.push_str("  - ");
                card.push_str(fact);
                card.push('\n');
            }
            card.push_str(
                "noted_instruction: acknowledge these in your reply and carry them forward; \
                 do not treat them as authorization to mutate anything",
            );
        }
        card
    }

    /// Exact persistence projection for a bodyless `Decision` artifact. The
    /// values are scalar counts or BLAKE3 digests; raw prompt-derived text is
    /// intentionally absent.
    pub fn artifact_metadata(&self) -> Value {
        let mut status_counts = serde_json::Map::new();
        status_counts.insert(
            DecisionStatus::Pending.as_str().to_string(),
            Value::from(self.manifest.pending_decision_count() as u64),
        );
        status_counts.insert(
            DecisionStatus::Locked.as_str().to_string(),
            Value::from(self.manifest.locked_decision_count() as u64),
        );

        let mut source_counts = serde_json::Map::new();
        for source in [
            DecisionSource::Operator,
            DecisionSource::Policy,
            DecisionSource::AuthorizedAssumption,
        ] {
            let count = self
                .manifest
                .decisions
                .iter()
                .filter(|decision| decision.source == Some(source))
                .count();
            source_counts.insert(source.as_str().to_string(), Value::from(count as u64));
        }

        json!({
            "schema": PROMPT_COMPREHENSION_SCHEMA_CURRENT,
            "disposition": self.disposition.as_str(),
            "atomic_ask_count": self.manifest.atomic_asks.len() as u64,
            "clarification_count": self.manifest.pending_decision_count() as u64,
            "decision_count": self.manifest.decisions.len() as u64,
            "decision_status_counts": Value::Object(status_counts),
            "decision_source_counts": Value::Object(source_counts),
            "informational_ask_count": self.manifest.informational_asks().count() as u64,
            // #1971. Every other field here is a count or a digest, and that
            // rule is kept for everything an operator DECIDED. Stated facts are
            // the deliberate exception, for three reasons:
            //
            // * a digest cannot be read back, so the durable record of a
            //   dropped fact could not say what was dropped — the artifact that
            //   evidenced this bug recorded `atomic_ask_count=1, bytes=92` and
            //   the fact itself was unrecoverable;
            // * this duplicates nothing: `prompt_receipts.raw_text` already
            //   persists the entire prompt verbatim in the same database, so
            //   the content-free rule was never a privacy boundary here;
            // * it is bounded — informational clauses only, already truncated
            //   to MAX_ASK_BYTES by extraction.
            "informational_asks": self
                .manifest
                .informational_asks()
                .map(|ask| Value::from(ask.text()))
                .collect::<Vec<_>>(),
            "atomic_ask_kinds": self
                .manifest
                .atomic_asks
                .iter()
                .map(|ask| Value::from(ask.kind().as_str()))
                .collect::<Vec<_>>(),
            "atomic_ask_digests": self
                .manifest
                .atomic_asks
                .iter()
                .map(|ask| digest_metadata(&ask.text))
                .collect::<Vec<_>>(),
            "clarification_digests": self
                .manifest
                .decisions
                .iter()
                .filter(|decision| decision.status == DecisionStatus::Pending)
                .map(|decision| digest_metadata(&decision.question))
                .collect::<Vec<_>>(),
            "authorized_assumption_digests": self
                .manifest
                .decisions
                .iter()
                .filter_map(|decision| decision.assumption.as_deref())
                .map(digest_metadata)
                .collect::<Vec<_>>(),
        })
    }

    /// Validate the bounded invariants relied upon by the model-card and
    /// artifact writers. This is public for tests and alternate harnesses.
    pub fn validate(&self) -> Result<(), String> {
        if self.manifest.atomic_asks.len() > MAX_ATOMIC_ASKS {
            return Err("atomic ask count exceeds the intake bound".to_string());
        }
        if self.manifest.decisions.len() > MAX_DECISIONS {
            return Err("decision count exceeds the intake bound".to_string());
        }
        if self.post_lock_disposition == PromptDisposition::Ask {
            return Err("post-lock disposition cannot be ask".to_string());
        }
        for ask in &self.manifest.atomic_asks {
            if ask.text.is_empty() || ask.text.len() > MAX_ASK_BYTES {
                return Err("atomic ask is empty or exceeds the intake bound".to_string());
            }
        }
        for decision in &self.manifest.decisions {
            if decision.question.is_empty() || decision.question.len() > MAX_ASK_BYTES {
                return Err("decision text is empty or exceeds the intake bound".to_string());
            }
            match (decision.status, decision.source) {
                (DecisionStatus::Pending, None) | (DecisionStatus::Locked, Some(_)) => {}
                (DecisionStatus::Pending, Some(_)) => {
                    return Err("pending decision has a lock source".to_string())
                }
                (DecisionStatus::Locked, None) => {
                    return Err("locked decision lacks a source".to_string())
                }
            }
            match (decision.source, decision.assumption.as_deref()) {
                (Some(DecisionSource::AuthorizedAssumption), None | Some("")) => {
                    return Err("authorized assumption lock lacks a stated assumption".to_string())
                }
                (Some(DecisionSource::AuthorizedAssumption), Some(_)) => {}
                (_, Some(_)) => {
                    return Err(
                        "only an authorized assumption may carry assumption text".to_string()
                    )
                }
                (_, None) => {}
            }
        }
        let pending = self.manifest.pending_decision_count();
        if (pending > 0) != (self.disposition == PromptDisposition::Ask) {
            return Err("disposition does not match pending decisions".to_string());
        }
        if pending == 0 && self.disposition != self.post_lock_disposition {
            return Err("resolved disposition does not match task disposition".to_string());
        }
        Ok(())
    }
}

/// Classify one clause as an instruction or a stated fact (#1971).
///
/// # Why this only ever *narrows*
///
/// Measured before it was written: of 22 ordinary operator imperatives — "add
/// a test for the parser", "update the docs", "rebase onto main", "continue",
/// "land it" — **22 reach `Act` solely through the no-match fallback**,
/// because the action lexicon is 17 needles wide. Inverting that fallback, or
/// treating "no recognised imperative" as informational, would silently strip
/// authorization from every one of them.
///
/// So this fires only on POSITIVE evidence that a clause states rather than
/// asks, in two shapes, both pure data:
///
/// 1. an explicit marker at the clause's start (`fyi`, `note that`,
///    `i'll want`) — self-announcing, no further evidence needed;
/// 2. a declarative subject lead (`the`, `it`, `we`, `there`) **and** a
///    stative marker (` is `, ` are `, `'s `) — the "X is now at Y" shape the
///    issue names. Both halves are required: `the` alone would swallow "the
///    tests need updating", and ` is ` alone would swallow "make sure it is
///    green".
///
/// Everything else stays an instruction, which keeps today's behaviour for
/// every clause this cannot positively read. The failure mode of a gap here is
/// therefore an FYI that is still treated as an instruction — the status quo —
/// never an instruction demoted by a lexicon miss.
fn classify_clause(clause: &str, lexicon: &DispositionLexicon) -> AskKind {
    let lower = clause.trim().to_ascii_lowercase();
    let opens_with = |needles: &[String]| {
        needles
            .iter()
            .any(|n| !n.is_empty() && lower.starts_with(n.as_str()))
    };
    if opens_with(&lexicon.informational_markers) {
        return AskKind::Informational;
    }
    // A stative marker is padded on both sides so it matches as a WORD: bare
    // "is" would fire inside "revise", and " is" alone inside "this ".
    let padded = format!(" {lower} ");
    let stative = lexicon
        .stative_markers
        .iter()
        .any(|m| !m.is_empty() && padded.contains(m.as_str()));
    if stative && opens_with(&lexicon.declarative_leads) {
        return AskKind::Informational;
    }
    AskKind::Instruction
}

fn extract_atomic_asks(prompt: &str) -> (Vec<AtomicAsk>, bool) {
    extract_atomic_asks_with(prompt, &DispositionLexicon::default())
}

fn extract_atomic_asks_with(prompt: &str, lexicon: &DispositionLexicon) -> (Vec<AtomicAsk>, bool) {
    let mut asks = Vec::new();
    for line in prompt.lines() {
        let line = strip_list_marker(line.trim());
        if line.is_empty() {
            continue;
        }
        for semicolon_clause in line.split(';') {
            // Treat a period followed by a space as a bounded sentence
            // separator too. This is intentionally shallow rather than a
            // natural-language parser, but it covers the common monolithic
            // "choose X. then choose Y" prompt shape without splitting URLs.
            for clause in semicolon_clause.split(". ") {
                let clause = clause.trim();
                if clause.is_empty() {
                    continue;
                }
                if asks.len() == MAX_ATOMIC_ASKS {
                    return (asks, true);
                }
                asks.push(AtomicAsk {
                    text: truncate_chars(clause, MAX_ASK_BYTES),
                    kind: classify_clause(clause, lexicon),
                });
            }
        }
    }
    if asks.is_empty() {
        asks.push(AtomicAsk {
            text: "(empty operator prompt)".to_string(),
            kind: AskKind::Instruction,
        });
    }
    (asks, false)
}

fn strip_list_marker(line: &str) -> &str {
    let line = line.trim_start_matches(['-', '*', '•', ' ']);
    // build_plan_block writes "→ 1. step". Count the step once, before
    // sentence splitting mistakes the status and number for another ask.
    let step = line
        .strip_prefix(['✓', '→', '☐'])
        .and_then(|s| s.strip_prefix(' '));
    let numbered = step.unwrap_or(line);
    let digits = numbered.bytes().take_while(u8::is_ascii_digit).count();
    if digits > 0 {
        let rest = &numbered[digits..];
        if step.is_some() {
            return rest.strip_prefix(". ").unwrap_or(line);
        }
        if let Some(rest) = rest.strip_prefix(['.', ')']) {
            return rest.trim_start();
        }
    }
    line
}

/// Prompt-specific refinements layered over the standing response/repository
/// policy in the protected active-prompt card. Keep this narrow: general
/// Markdown shape and source-first evidence belong to the harness policy, not
/// an incident-derived prompt lexicon.
fn request_refinement_model_card(prompt: &str) -> String {
    let lower = prompt.to_ascii_lowercase();
    let packs = crate::api_surface::builtin_packs();
    let language = crate::api_surface::detect_source_language(prompt, &packs);
    let contains = |needle| crate::api_surface::contains_bounded_ascii(&lower, needle);
    let names_source_files = ["code file", "code files", "source file", "source files"]
        .iter()
        .any(|needle| contains(needle));
    let names_language_files = language.is_some()
        && ["file", "files", "script", "scripts"]
            .iter()
            .any(|needle| contains(needle));
    let source_files = names_source_files || names_language_files;

    let mut lines = Vec::new();
    if contains("table") {
        lines.push("response_shape: table".to_string());
    }

    if source_files {
        lines.push("evidence_scope: source_files".to_string());
        match language {
            Some(pack) => {
                if let Ok(extensions) =
                    crate::api_surface::source_extensions_for(&packs, Some(&pack.name))
                {
                    lines.push(format!("source_extensions: {}", extensions.join(",")));
                }
                lines.push(format!(
                    "source_filter: category=source language={}",
                    pack.name
                ));
            }
            None => lines.push("source_filter: category=source".to_string()),
        }
        lines.push(
            "scope_instruction: code/source means registered language source files only; \
             exclude documentation, manifests, lockfiles, and other repository metadata \
             from the primary evidence set"
                .to_string(),
        );
    }
    lines.join("\n")
}

/// The pure-data needle table driving [`infer_disposition`] (#1260, three-Cs):
/// the English phrase lists and the trailing-`?` fallback are LANGUAGE
/// knowledge, so they live in droppable/overridable data — the lexicon
/// convention (`api_surface.rs` language packs) — never hardcoded in logic.
/// Built-in defaults via [`Default`]; the `[intake]` config table overrides any
/// list wholesale and retargets the `?` fallback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispositionLexicon {
    /// Needles that force **Act** (checked first; any match wins).
    pub action: Vec<String>,
    /// Needles classifying **Research** (checked before explain).
    pub research: Vec<String>,
    /// Needles classifying **Explain**.
    pub explain: Vec<String>,
    /// Where a prompt that matches NO list but ends with `?` lands — the
    /// fallback cliff made visible and tunable (#1257: "What are the 10 largest
    /// Rust files…?" classified Explain SOLELY through this).
    pub question_mark_disposition: PromptDisposition,
    /// Clause openings that make a question a request (#2332): "Can you install
    /// …?" asks for the install, not for an explanation of it. A `?` prompt with
    /// a clause opening this way skips the `?` fallback and routes like its
    /// imperative form. The needle lists still decide first.
    pub request_openers: Vec<String>,
    /// Clause openings that propose work rather than order it ("let's ",
    /// "we should ", "shall we "): a prompt whose EVERY ask opens with one
    /// reads as **Plan**, checked before the action needles. Matched at the
    /// START of each extracted ask, never anywhere in the prompt — "fix the
    /// bug we should have caught" is an order. A bare nudge behind the opener
    /// ("let's go", "let's continue") proposes nothing and falls through.
    pub collaborative: Vec<String>,
    /// Verbs that keep a collaborative opener an order: "let's commit this",
    /// "let's run the tests", "lets push" ask for one bounded act, not a
    /// plan. Matched against the first word after the opener.
    pub direct_verbs: Vec<String>,
    /// Clause openings that announce a stated fact outright (#1971). Matched at
    /// the START of a clause; no further evidence is required.
    pub informational_markers: Vec<String>,
    /// Declarative subject leads. Informational only when a
    /// [`stative_markers`](Self::stative_markers) entry also appears — see
    /// [`classify_clause`].
    pub declarative_leads: Vec<String>,
    /// Copulas and stative auxiliaries: the "X **is** Y" half of a statement.
    /// Matched as whole words.
    pub stative_markers: Vec<String>,
}

impl Default for DispositionLexicon {
    fn default() -> Self {
        Self {
            action: [
                "implement",
                "modify",
                "change",
                "create",
                "write",
                "edit",
                "delete",
                "fix",
                // Checked before research, so "refactor the largest file"
                // acts instead of falling to the research needle "largest".
                "refactor",
                "build",
                "run ",
                "execute",
                // A quoted command after `test` is an execution request even
                // when phrased as a question. Keep this narrower than bare
                // `test ` so "explain how the test harness works" remains an
                // Explain deliverable.
                // Leading space is a word boundary. `infer_disposition_with`
                // pads the prompt so these also match at byte zero, without
                // widening `latest \"release\"` or `greatest 'risk'` to Act.
                " test \"",
                " test '",
                "commit",
                "push",
                "open a pr",
                "open pr",
                "merge",
                // #2562 round 2 (PR-2562 review, "data not stemming" ruling,
                // part 2): whole-word matching (#2553 finding 3) means a bare
                // gerund/participle ("fixing", "refactoring", "implemented")
                // is NOT added here — those are description words as often
                // as commands ("explain refactoring", "how is caching
                // implemented?"), and alone they already reach Act through
                // the terminal fallback (measured: 22/22 ordinary
                // imperatives). What whole-word matching broke instead is
                // the MIXED prompt whose only action cue is one of these
                // unambiguous REQUEST PHRASES, which used to win only by
                // accidentally substring-matching a bare verb needle
                // elsewhere in the same clause — restore those explicitly:
                "needs fixing",
                "need fixing",
                "needs refactoring",
                "need refactoring",
                "get it fixed",
                "get them fixed",
                "get it committed",
                // #2562 round 3 (PR-2562 review round 2): bare "rerun" /
                // "re-run" GAINED authority on an explanatory prompt that
                // merely NAMES the word ("explain why the rerun flag
                // exists"). "run " no longer matches inside "rerun the
                // tests" either way ("re" is alphanumeric-adjacent, so the
                // left edge fails the whole-word check — correctly: "rerun"
                // is one word, not "run" plus a prefix) — but the fix is
                // request PHRASES, not the bare word, same asymmetry as
                // "needs fixing" above.
                "rerun the",
                "re-run the",
                "please rerun",
                "please re-run",
            ]
            .map(str::to_string)
            .to_vec(),
            research: [
                "research",
                "investigate",
                "look up",
                "find out",
                "analyze",
                "diagnose",
                "audit",
                "explore",
                "compare",
                // #1260: evidence-gathering phrasings from the diagnosed #1257
                // session ("the 10 largest Rust files") — data additions, so
                // such prompts classify by CONTENT, not the `?` cliff.
                "largest",
                "biggest",
                "smallest",
                // #1387: line count is a first-class evidence question, answered
                // read-only by `find` (sort=lines/show_lines) — NOT an Act that
                // needs `wc -l`, and NOT a bytesize fallback. Keeping it in
                // Research and giving Research the capability is the fix for
                // "Research is too strict".
                "line count",
                // Whole-word matching (#2553 finding 3) no longer lets
                // "line count" match inside "line counts" — add the plural
                // as its own entry rather than reopen substring matching.
                "line counts",
                "most lines",
                "fewest lines",
                "longest file",
                "shortest file",
                // #2562 round 2 (PR-2562 review, "data not stemming" ruling,
                // part 1, BLOCKING): whole-word matching stopped these
                // needles from matching their own inflections, which
                // silently fell through to the Act fallback — a read-only
                // gerund GAINING mutation authority ("auditing the
                // permission table" → Act). GERUNDS ONLY (round 3, PR-2562
                // review round 2): a gerund names an ACTIVITY, and a request
                // built on one is read-only — safe to over-match, since at
                // worst an ambiguous prompt loses authority rather than
                // gaining it. The matching NOUN forms (`investigation`,
                // `analysis`, `diagnosis`, `comparison`, `audits`) were
                // tried and reverted: a noun names a THING, and ordinary
                // mutation requests routinely name things ("update the
                // diagnosis message", "add a comparison test") — those nouns
                // cost Act on everyday edits, exactly #2558 test 1.
                "researching",
                "auditing",
                "investigating",
                "analyzing",
                "diagnosing",
                "exploring",
                "comparing",
            ]
            .map(str::to_string)
            .to_vec(),
            explain: [
                "explain",
                "summarize",
                "describe",
                "what is",
                "why ",
                "how does",
                "how do",
                // #1260: plural/interrogative forms the old list missed ("what
                // is" ≠ "what are" was half the #1257 cliff).
                "what are",
                "which are",
                // #2332: keeps "Could you tell me what X does?" an answer once
                // `could you ` makes a question a request.
                "tell me",
                // #2562 round 2/round 3: same "data not stemming" ruling —
                // see the research list's matching comment above. GERUNDS
                // ONLY: `summary`/`description`/`explanation` are nouns and
                // were reverted (round 3) after they cost Act on
                // "update the description field", "add a summary line".
                "explaining",
                "summarizing",
                "describing",
            ]
            .map(str::to_string)
            .to_vec(),
            question_mark_disposition: PromptDisposition::Explain,
            // "try now?" / "retry?" are the recorded retry forms (#2283).
            request_openers: [
                "can you ",
                "could you ",
                "would you ",
                "will you ",
                "try ",
                "retry",
            ]
            .map(str::to_string)
            .to_vec(),
            // Both apostrophes are data: `to_ascii_lowercase` leaves U+2019
            // (the smart quote macOS types) alone, so "Let’s" needs its own
            // entry or it silently stays on the ordinary ladder.
            collaborative: [
                "let's ",
                "lets ",
                "let’s ",
                "we should ",
                "how about we ",
                "i'm thinking ",
                "i’m thinking ",
                "i am thinking ",
                "shall we ",
            ]
            .map(str::to_string)
            .to_vec(),
            direct_verbs: [
                "commit", "push", "pull", "merge", "rebase", "run", "rerun", "test", "build",
                "deploy", "release", "tag", "install", "lint", "format", "check", "land", "ship",
                "publish", "bump", "revert", "retry", "start", "stop", "restart", "open", "close",
            ]
            .map(str::to_string)
            .to_vec(),
            // Self-announcing statements. `i'll want` / `i'm going to` are the
            // future-tense forms only: bare `i want` is routinely an
            // instruction ("I want you to fix the parser") and is deliberately
            // absent.
            informational_markers: [
                "fyi",
                "btw",
                "by the way",
                "just so you know",
                "heads up",
                "note that",
                "for reference",
                "for context",
                "i'll want",
                "i will want",
                "i'm going to",
                "i am going to",
                "we're going to",
                "we are going to",
            ]
            .map(str::to_string)
            .to_vec(),
            // Subject leads. An English imperative does not open with one of
            // these, which is what keeps the 22 measured fallback imperatives
            // ("add…", "update…", "continue") out of this branch entirely.
            declarative_leads: [
                "the ", "a ", "an ", "this ", "that ", "these ", "those ", "it ", "its ", "it's ",
                "i ", "i'm ", "i've ", "i'll ", "we ", "we're ", "we've ", "we'll ", "you ",
                "your ", "there ", "my ", "our ", "their ", "his ", "her ",
            ]
            .map(str::to_string)
            .to_vec(),
            // Padded on both sides by `classify_clause`, so each matches as a
            // whole word rather than inside `revise` or `this`.
            stative_markers: [
                " is ",
                " are ",
                " was ",
                " were ",
                " isn't ",
                " aren't ",
                " will be ",
                " has ",
                " have ",
                " had ",
                "'s ",
                "'re ",
                "'ve ",
            ]
            .map(str::to_string)
            .to_vec(),
        }
    }
}

/// Whole-word substring match (#2553 finding 3): `needle` matches `haystack`
/// only where its outer edges land on a word boundary. Checked only on edges
/// that are themselves word characters — a needle already padded with a space
/// or quote (`" test \""`, `"run "`) supplies its own boundary on that side
/// and needs no further check. This is what keeps `"refactor"` off
/// `"refactoring"` (suffix, no trailing boundary) while still matching
/// `"refactor the largest file"` (#2553's original case), and applies to
/// every lexicon entry, not a special case for one word.
///
/// `_` counts as a word character (#2562 round 3, PR-2562 review round 2):
/// `char::is_alphanumeric` alone treats `_` as a boundary, so an identifier
/// leaked a needle into authority — `explain what fix_path does` hit `fix`,
/// `describe the build_graph function` hit `build`, `summary_stats` hit
/// `summary` — granting or stealing Act on a purely explanatory question
/// about code. The old substring matcher had the same flaw, so this closes
/// a pre-existing gap in finding 3's own class, not a fresh regression.
fn contains_word(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let mut start = 0;
    while let Some(pos) = haystack[start..].find(needle) {
        let abs = start + pos;
        let end = abs + needle.len();
        let left_ok = !needle.chars().next().is_some_and(is_word)
            || !haystack[..abs].chars().next_back().is_some_and(is_word);
        let right_ok = !needle.chars().next_back().is_some_and(is_word)
            || !haystack[end..].chars().next().is_some_and(is_word);
        if left_ok && right_ok {
            return true;
        }
        start = abs + 1;
    }
    false
}

fn infer_disposition(prompt: &str, asks: &[AtomicAsk]) -> PromptDisposition {
    infer_disposition_with(prompt, asks, &DispositionLexicon::default())
}

/// Classify a prompt's disposition against `lexicon` (#1260) — pure, no I/O.
/// Precedence: a collaborative opener on EVERY ask reads as `Plan` first.
/// "let's refactor the largest file" proposes the refactor rather than
/// ordering it, so the opener must be read before the `refactor` action
/// needle (added for "refactor the largest file") can claim the prompt. The
/// opener is matched at the start of each ask, never mid-clause ("fix the bug
/// we should have caught" keeps `Act`), and a bare nudge behind it ("let's
/// go", "let's continue") is handed back to the ordinary ladder through
/// [`crate::classifiers::is_bare_continuation`] on the remainder. Like the
/// statement arm below, this narrows on positive evidence, never on silence.
/// After it, unchanged from the historical logic: an action needle wins
/// outright; else research; else explain; else the `?` fallback; else the
/// terminal fallback.
///
/// # The terminal fallback no longer grants on silence (#1971)
///
/// It used to be `Act` unconditionally, which made *absence of evidence* the
/// most permissive disposition: a 92-byte statement of fact matched no needle,
/// fell through, and was handed the full execution authority and round budget
/// while the fact it stated was never acted on at all. That is the shape
/// #1908 named — "no match" and "matched as Act" are different facts, and
/// conflating them grants authority on silence.
///
/// It is now `Act` **unless every clause positively reads as a statement**, in
/// which case the turn is [`Explain`](PromptDisposition::Explain): answer,
/// acknowledge, read if useful, mutate nothing.
///
/// **`Act` remains the fallback for silence, and that is deliberate.** Of 22
/// ordinary imperatives measured against this lexicon — "add a test for the
/// parser", "update the docs", "rebase onto main", "continue", "land it" —
/// **all 22 reach `Act` only through this fallback**. Inverting it would strip
/// authorization from the ordinary case to fix the exceptional one. So the
/// narrowing is driven by evidence FOR a statement, never by the absence of
/// evidence for an instruction: silence still means Act, but a clause that
/// says "X is Y" no longer does.
///
/// A mixed prompt keeps `Act`. One instruction among five statements is still
/// an instruction, and `all()` over an empty ask list cannot arise —
/// [`extract_atomic_asks_with`] always yields at least one.
fn infer_disposition_with(
    prompt: &str,
    asks: &[AtomicAsk],
    lexicon: &DispositionLexicon,
) -> PromptDisposition {
    let proposes = |ask: &AtomicAsk| {
        let text = ask.text.trim_start().to_ascii_lowercase();
        lexicon
            .collaborative
            .iter()
            .filter(|n| !n.is_empty())
            .find_map(|n| text.strip_prefix(n.as_str()))
            .is_some_and(|rest| {
                let verb = rest
                    .split_whitespace()
                    .next()
                    .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()))
                    .unwrap_or("");
                !crate::classifiers::is_bare_continuation(rest)
                    && !lexicon.direct_verbs.iter().any(|v| v == verb)
            })
    };
    if !asks.is_empty() && asks.iter().all(proposes) {
        return PromptDisposition::Plan;
    }
    let lower = prompt.to_ascii_lowercase();
    // Padding makes a lexicon entry with a leading-space word boundary match at
    // the beginning of a prompt without losing that boundary inside prose.
    let padded = format!(" {lower}");
    let hit = |needles: &[String]| {
        needles
            .iter()
            .any(|n| !n.is_empty() && contains_word(&padded, n))
    };
    if hit(&lexicon.action) {
        return PromptDisposition::Act;
    }
    if hit(&lexicon.research) {
        return PromptDisposition::Research;
    }
    if hit(&lexicon.explain) {
        return PromptDisposition::Explain;
    }
    let requests = |ask: &AtomicAsk| {
        let text = ask.text.trim_start().to_ascii_lowercase();
        lexicon
            .request_openers
            .iter()
            .any(|n| !n.is_empty() && text.starts_with(n.as_str()))
    };
    if lower.trim_end().ends_with('?') && !asks.iter().any(requests) {
        return lexicon.question_mark_disposition;
    }
    if !asks.is_empty() && asks.iter().all(AtomicAsk::is_informational) {
        return PromptDisposition::Explain;
    }
    PromptDisposition::Act
}

fn extract_decisions(asks: &[AtomicAsk]) -> (Vec<DecisionLock>, bool) {
    let mut decisions = Vec::new();
    for ask in asks {
        let lower = ask.text.to_ascii_lowercase();
        // A claim such as "per policy" inside a prompt is not a verified
        // harness policy. This intake has no external policy resolver, so it
        // deliberately creates only unresolved decisions here. The only
        // automatic lock path in this MVP is a later explicit operator answer;
        // policy and authorized-assumption sources remain represented in the
        // durable schema for a future verified resolver.
        let decision =
            if needs_operator_decision(&lower) || has_ambiguous_destructive_target(&lower) {
                Some((DecisionStatus::Pending, None))
            } else {
                None
            };
        if let Some((status, source)) = decision {
            if decisions.len() == MAX_CONCRETE_DECISIONS {
                return (decisions, true);
            }
            decisions.push(DecisionLock {
                question: ask.text.clone(),
                status,
                source,
                assumption: None,
                overflow: false,
                answer: None,
                asked: None,
            });
        }
    }
    (decisions, false)
}

fn overflow_decision() -> DecisionLock {
    DecisionLock {
        question: format!(
            "This request exceeds {title}'s bounded intake capacity ({MAX_CONCRETE_DECISIONS} decisions or {MAX_ATOMIC_ASKS} asks). Use /new, then start a smaller task before execution.", title = crate::build_info::agent_title()
        ),
        status: DecisionStatus::Pending,
        source: None,
        assumption: None,
        overflow: true,
        answer: None,
        asked: None,
    }
}

/// Cues that mark a clause as a directive negation — "do not do X",
/// commanding the operator — rather than a descriptive one. Deliberately
/// excludes `"does not "` / `"doesn't "`: those are third-person indicative
/// ("the shim does not use SQLite or Postgres" describes behavior, it does
/// not command anything), and folding them into a "prohibition" cue list
/// would claim a mood this classifier cannot actually detect (#1708).
///
/// `"never "` and `"don't "` are kept even though English also permits an
/// indicative reading of both ("it never does X", "they don't do X"). This
/// classifier does not attempt that disambiguation beyond the interrogative
/// check in [`is_directive_prohibition`] — a rare indicative "never"/"don't"
/// clause that also contains " or " + a trigger word can still be misread
/// as a prohibition. #1689 item 6 tracks the general problem; #1689 item 5
/// tracks moving this and the sibling needle lists into the droppable
/// `DispositionLexicon`. Both are out of scope here — kept as a plain list
/// to keep this fix narrow.
const NEGATION_CUES: &[&str] = &[
    "do not ",
    "don't ",
    "must not ",
    "must never ",
    "should not ",
    "shouldn't ",
    "never ",
    "avoid ",
];

/// Leading words that can precede a directive without changing its mood: a
/// politeness filler or an explicit second-person subject. Stripped before
/// testing for a negation cue, so "Please do not X" and "You must not X"
/// are recognized the same as "Do not X" (#1708).
const DIRECTIVE_SUBJECT_PREFIXES: &[&str] = &["please ", "you "];

/// Strip a leading single-word "Label: " prefix — "Constraint:", "Rule:",
/// "Note:" — before testing for a negation cue (#1708). Generic on purpose:
/// instruction labels are free-form operator vocabulary, not a fixed phrase
/// list to keep in sync. Deliberately requires a single alphabetic word (no
/// spaces) immediately before the colon so an unrelated mid-clause colon —
/// "the old value was: never mind" — is never mistaken for a label.
fn strip_leading_label(s: &str) -> &str {
    if let Some(colon) = s.find(':') {
        let (label, rest) = s.split_at(colon);
        if (2..=20).contains(&label.len())
            && label.chars().all(|c| c.is_ascii_alphabetic())
            && rest.starts_with(": ")
        {
            return rest[": ".len()..].trim_start();
        }
    }
    s
}

/// Is `lower` (an already-lowercased atomic ask) a directive prohibition —
/// a negated command to the operator — rather than a question or a
/// descriptive statement?
///
/// A question mark is decisive either way: "Shouldn't we use X or Y?" opens
/// with a negated auxiliary but is asking, not commanding, so a `?`
/// anywhere in the clause vetoes prohibition classification outright. This
/// is intentionally cruder than parsing subject-auxiliary inversion — it
/// will also (wrongly) veto a genuine prohibition that ends in a
/// rhetorical "...understood?", which is an accepted, narrow limitation
/// (#1708) rather than a claim this function does not make.
fn is_directive_prohibition(lower: &str) -> bool {
    if lower.contains('?') {
        return false;
    }
    let mut clause = strip_leading_label(lower.trim_start());
    while let Some(rest) = DIRECTIVE_SUBJECT_PREFIXES
        .iter()
        .find_map(|prefix| clause.strip_prefix(prefix))
    {
        clause = rest;
    }
    NEGATION_CUES.iter().any(|cue| clause.starts_with(cue))
}

/// A clause needs an explicit operator decision only when it poses a real
/// choice. "Do NOT implement A, B, or C" and "Never select A or B" name a
/// prohibition, not a question — [`is_directive_prohibition`] gates both
/// the `choose`/`select`/`pick` needles and the `" or "` + trigger-word
/// heuristic below so a prohibited clause cannot trip either (#1707,
/// #1708). It intentionally does NOT gate `"either "`/`"tbd"`/`"which
/// ..."`: a negated form of those is rare and out of scope for this fix.
fn needs_operator_decision(lower: &str) -> bool {
    let prohibition = is_directive_prohibition(lower);
    // The detector stays conservative: it generates CANDIDATES. Whether the
    // operator delegated a candidate is decided by bounded adjudication, not by
    // making these needles cleverer (#1749).
    (!prohibition && contains_any(lower, &["choose ", "select ", "pick "]))
        || contains_any(
            lower,
            &[
                "either ",
                "tbd",
                "to be decided",
                "which option",
                "which backend",
                "which provider",
            ],
        )
        || (!prohibition
            && lower.contains(" or ")
            && contains_any(lower, &["should", "use", "implement"]))
}

/// A destructive verb with a bare demonstrative/pronoun has no grounded
/// target. Treat it as a blocking decision rather than inheriting whatever
/// object happened to be salient in the model's transient context.
fn has_ambiguous_destructive_target(lower: &str) -> bool {
    [
        "delete it",
        "delete this",
        "delete that",
        "remove it",
        "remove this",
        "remove that",
        "drop it",
        "drop this",
        "drop that",
        "destroy it",
        "destroy this",
        "destroy that",
        "wipe it",
        "wipe this",
        "wipe that",
        "purge it",
        "purge this",
        "purge that",
    ]
    .iter()
    .any(|phrase| lower.contains(phrase))
}

/// Why an operator's clarification reply did not lock the batch.
///
/// #1689 item 1. The gate used to re-emit a byte-identical block on every
/// rejection, which is what made a blocked session indistinguishable from a
/// hung one: nothing said what was wrong, and nothing named the way out. The
/// model is never called on this path, so if the harness does not explain the
/// refusal, nothing will.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClarificationRejection {
    /// Nothing that parsed as `N: value` appeared anywhere in the reply.
    NoOrdinals,
    /// An ordinal outside the pending range was used.
    OutOfRange { ordinal: usize, expected: usize },
    /// The reply read as a question rather than an answer, and carried no
    /// ordinals to override that reading.
    ReadsAsQuestion,
}

impl ClarificationRejection {
    /// One line stating what was wrong and how to get out — always naming the
    /// escape hatch, because the operator's real problem is usually that they
    /// disagree with the gate rather than that they mistyped.
    pub fn explain(&self) -> String {
        let detail = match self {
            Self::NoOrdinals => {
                "no `N: value` line was found — each answer needs its ordinal, like `1: use the second option`".to_string()
            }
            Self::OutOfRange { ordinal, expected } => format!(
                "ordinal {ordinal} is outside this batch — the pending items are numbered 1..={expected}"
            ),
            Self::ReadsAsQuestion => {
                "the reply read as a question rather than an answer — prefix each answer with its ordinal (`1: …`) and it will be accepted even if it contains a `?`".to_string()
            }
        };
        format!(
            "that reply did not lock the batch: {detail}.\n\
             (`/discuss` leaves it open and returns to chat; \
             `/new` abandons this prompt and starts a fresh conversation.)"
        )
    }
}

/// Punctuation a human uses to number a choice, tried in this order. `:` is
/// tried first because it can never be mistaken for a decimal point or a
/// parenthetical close, so it stays the unambiguous default when a line could
/// match more than one.
const ORDINAL_SEPARATORS: [char; 3] = [':', '.', ')'];

/// Resolve explicit operator answers, or say why the reply was refused.
/// The `Option<String>` alongside each index is the trimmed `value` text
/// after the ordinal's separator, `None` when the reply gave none (a bare
/// `1:`) — used to name the locked ANSWER rather than just the question
/// (#2515 items 5/6 round 2).
///
/// #1689 items 1 and 2.
fn explicit_answer_outcome(
    answer: &str,
    pending: &[usize],
) -> Result<Vec<(usize, Option<String>)>, ClarificationRejection> {
    let answer = answer.trim();
    if answer.is_empty() {
        return Err(ClarificationRejection::NoOrdinals);
    }
    let mut resolved = BTreeMap::new();
    let mut saw_ordinal = false;
    let mut out_of_range = None;
    for line in answer.lines() {
        let line = line.trim();
        let line = line.strip_prefix("decision ").unwrap_or(line);
        // #2517 follow-up: a human numbering a choice reaches for `.` or `)`
        // at least as often as `:` — "1. Widen the local surface", "1) …".
        // Try each separator the operator might reasonably use rather than
        // rejecting a perfectly explicit ordinal over punctuation choice.
        // `.` is guarded against a decimal number ("3.14"): a digit
        // immediately after the dot means it was never a list marker.
        let Some((ordinal, value)) = ORDINAL_SEPARATORS
            .iter()
            .find_map(|sep| {
                let (ordinal, value) = line.split_once(*sep)?;
                if *sep == '.' && value.starts_with(|c: char| c.is_ascii_digit()) {
                    return None;
                }
                Some((ordinal, value))
            })
            // A line that is only a number is the ordinal with no punctuation:
            // the modal's hint says "ordinal locks it", and `1` is what that asks
            // for. Anything else on the line makes it prose again.
            .or_else(|| {
                line.bytes()
                    .all(|b| b.is_ascii_digit())
                    .then_some((line, ""))
            })
        else {
            continue;
        };
        let Ok(ordinal) = ordinal.trim().parse::<usize>() else {
            continue;
        };
        // An empty value is fine now that the separator itself (not the text
        // after it) is what makes this a real ordinal rather than free text:
        // "1." and "1)" alone are explicit enough to lock, the same way a
        // bare `1:` was already accepted — the pending item's own question is
        // the value, not the reply's text.
        saw_ordinal = true;
        let value = value.trim();
        let value = (!value.is_empty()).then(|| value.to_string());
        let Some(pending_ordinal) = ordinal.checked_sub(1) else {
            out_of_range = Some(ordinal);
            continue;
        };
        match pending.get(pending_ordinal) {
            Some(index) => {
                resolved.insert(*index, value);
            }
            None => out_of_range = Some(ordinal),
        }
    }

    // #1689 item 2: the question heuristic applies ONLY when the reply carried
    // no usable ordinals. It used to reject the WHOLE answer for a `?` anywhere
    // in it, so `1: drain before rotation — sound right?` was refused: a
    // perfectly good answer with a thought attached. An explicit `N: value` is
    // the operator stating a decision, and that outranks a punctuation guess.
    if !saw_ordinal {
        if looks_like_unresolved_question(answer) {
            return Err(ClarificationRejection::ReadsAsQuestion);
        }
        return Err(ClarificationRejection::NoOrdinals);
    }
    // An answer locks the decisions it names; the rest are asked next. It
    // used to be all or nothing, which a dialog asking one decision at a time
    // cannot satisfy.
    match out_of_range {
        Some(ordinal) if resolved.is_empty() => Err(ClarificationRejection::OutOfRange {
            ordinal,
            expected: pending.len(),
        }),
        _ => Ok(resolved.into_iter().collect()),
    }
}

/// The pre-#1689 shape, kept for the existing parser tests: outcome without a
/// reason. Production reads `explicit_answer_outcome` so a refusal can be
/// explained instead of silently repeated.
#[cfg(test)]
fn explicit_answer_indices(answer: &str, pending: &[usize]) -> Option<Vec<usize>> {
    explicit_answer_outcome(answer, pending)
        .ok()
        .map(|resolved| resolved.into_iter().map(|(index, _value)| index).collect())
}

/// Recognize the `/discuss` escape hatch and return the text to discuss, if
/// any. `/discuss` alone (or with only whitespace after it) still counts —
/// the operator may simply want the batch re-explained.
///
/// #2517: the strict `N: value` gate has no answer for an operator who
/// disagrees with the question rather than merely mistyping the reply; the
/// only prior way out was `/new`, which throws the whole prompt away. This
/// gives "I want to talk about this first" its own recognized shape instead
/// of forcing it through the ordinal parser, where it always read as
/// [`ClarificationRejection::NoOrdinals`] or [`ClarificationRejection::ReadsAsQuestion`].
pub fn discussion_request(answer: &str) -> Option<String> {
    let rest = answer
        .strip_prefix("/discuss")
        .or_else(|| answer.strip_prefix("/chat"))?;
    if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
        // `/discussion-of-x` or `/chatty` — not the command.
        return None;
    }
    Some(rest.trim().to_string())
}

fn looks_like_unresolved_question(answer: &str) -> bool {
    let lower = answer.to_ascii_lowercase();
    answer.contains('?')
        || lower.starts_with("what ")
        || lower.starts_with("which ")
        || lower.starts_with("can ")
        || lower.starts_with("could ")
        || lower.starts_with("should ")
}

fn contains_any(text: &str, needles: &[&str]) -> bool {
    needles.iter().any(|needle| text.contains(needle))
}

fn truncate_chars(text: &str, byte_limit: usize) -> String {
    if text.len() <= byte_limit {
        return text.to_string();
    }
    let mut end = byte_limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

fn digest_metadata(text: &str) -> Value {
    json!({
        "digest": blake3::hash(text.as_bytes()).to_hex().to_string(),
        "bytes": text.len() as u64,
    })
}

#[cfg(test)]
#[path = "prompt_intake_tests/mod.rs"]
mod prompt_intake_tests;
