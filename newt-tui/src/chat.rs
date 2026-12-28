use super::*;
#[cfg(feature = "rich-tui")]
use crate::session_worker::PanelMode;
use newt_core::agentic::{chat_complete_routed, FailedRound};

mod navigation_execution;
mod smart_sessions;
use navigation_execution::handle_nav_command;
mod background_warmup;
use background_warmup::{
    ensure_nav_indexes, finish_nav_warmup, poll_semantic_indexing, resolved_language_packs,
    resolved_source_extensions, spawn_nav_warmup, spawn_semantic_indexing, SemanticIndexWarmup,
};

/// Re-read the config after a command that may have changed it. A config that no
/// longer resolves keeps the one the session already accepted, and says so: falling
/// back to defaults would drop the operator's `[tool_exposure]` and the rest.
pub(crate) fn reresolve(cfg: &mut newt_core::ResolvedConfig, color: bool, verbose: bool) {
    match crate::migration_notices::read(|report| {
        newt_core::Config::resolve_runtime_unpublished(report)
    }) {
        Ok(next) => *cfg = next,
        Err(e) => print_newt(
            &format!(
                "config resolution failed: {e:#} — keeping the last accepted configuration; \
                 fix the file"
            ),
            color,
            verbose,
        ),
    }
}

fn memory_fetch_source<'a>(
    notes: Option<&'a newt_core::NoteStore>,
    store: Option<&'a newt_core::ConversationStore>,
    spill: &'a dyn newt_core::SpillStore,
    compaction: &'a dyn newt_core::SpillStore,
    prompt: Option<&'a dyn newt_core::agentic::PromptSource>,
) -> newt_core::StoreMemorySource<'a> {
    let source = newt_core::StoreMemorySource::from_stores(notes, store)
        .with_spill_store(spill)
        .with_compaction_store(compaction);
    match prompt {
        Some(prompt) => source.with_prompt_source(prompt),
        None => source,
    }
}

#[cfg(feature = "rich-tui")]
fn block_open_delim(input: &str) -> Option<&'static str> {
    match input.lines().next().unwrap_or("").trim() {
        "\"\"\"" => Some("\"\"\""),
        "'''" => Some("'''"),
        _ => None,
    }
}

#[cfg(feature = "rich-tui")]
fn block_is_closed(input: &str, delim: &str) -> bool {
    input.lines().skip(1).any(|l| l.trim() == delim)
}

/// Whether the input wants another line — the multi-line continuation classifier
/// the rich surface ([`rich_input::RichSurface`]) uses to decide whether Enter
/// submits or adds a line:
/// - a **triple-quote block** (`"""`/`'''` alone on the first line) stays open
///   until a matching closing fence — Enter adds lines, the closing fence
///   submits. The fences are kept and flow to the model as a fenced block.
/// - a **`! …` host-shell line** continues on a trailing `\` so multi-line shell
///   commands work. A chat line submits on Enter even if it ends with `\` (that
///   backslash is literal text) — `\`-continuation is bang-only.
#[cfg(feature = "rich-tui")]
pub(crate) fn footer_continues(input: &str) -> bool {
    if let Some(delim) = block_open_delim(input) {
        return !block_is_closed(input, delim);
    }
    input.trim_start().starts_with('!') && input.ends_with('\\')
}

/// The result of reading one turn from an [`InputSurface`].
///
/// This is the widget-agnostic vocabulary the chat loop speaks: it never sees a
/// surface's native error type, so each surface (the lean crossterm box, the
/// ratatui inline rich input — issue #416) can satisfy the same contract without
/// leaking its own error types into `run_chat`.
///
/// `Debug` since #1669: this vocabulary now crosses a channel between the
/// session thread and the UI thread, and a request that cannot be printed
/// cannot be diagnosed when that channel misbehaves.
#[derive(Debug)]
pub(crate) enum ReadOutcome {
    /// #1669 16.3: a keyboard-issued tab action, on its way to the session
    /// that owns the tabs. Same vocabulary as `/tab`.
    ///
    /// Only the rich surface produces this — the tab keys live in the vi
    /// state machine — so in the lean (`--no-default-features`) build it is
    /// constructed nowhere, exactly like `EndAndQuit` below.
    #[cfg_attr(not(feature = "rich-tui"), allow(dead_code))]
    Tab(crate::tabs::TabAction),
    /// A submitted line. May contain `\`-continued newlines the loop rejoins.
    Line(String),
    /// Ctrl-C — interrupt; the loop exits cleanly.
    Interrupted,
    /// Ctrl-D / EOF — end of input; the loop exits cleanly.
    Eof,
    /// vi `:wq` after its turn ran — exit cleanly AND end the active
    /// conversation (mark `end_reason`) so the next launch starts fresh.
    /// Only the rich surface produces this; the lean surface never does, so
    /// in the lean (`--no-default-features`) build it is constructed nowhere.
    #[cfg_attr(not(feature = "rich-tui"), allow(dead_code))]
    EndAndQuit,
    /// The terminal degraded (EMFILE, or a readline panic from fd exhaustion).
    /// Carries a ready-to-print, multi-line message; the loop prints it and
    /// breaks **without** a clean exit (no close-time network round-trip on a
    /// broken terminal). Raw mode is already disabled by the surface.
    Fatal(String),
    /// The surface was idle (nothing typed) and the flock intake rang the
    /// doorbell: no line was read, the loop head should look at the queue.
    #[cfg_attr(not(feature = "rich-tui"), allow(dead_code))]
    Wake,
}

/// Provenance attached to a line entering the model-input branch.
///
/// A corrective retry is deliberately not represented as another human line:
/// it carries the prompt context whose operator root authorized the original
/// turn. That distinction keeps retries out of readline history and prevents a
/// harness-generated string such as `/exit` or `! rm ...` from being interpreted
/// as operator input by the TUI interceptors.
#[derive(Debug, Clone)]
enum ModelInputOrigin {
    Operator,
    /// A direct operator answer to a bounded harness clarification. It is a
    /// fresh operator receipt, but keeps the original objective root through
    /// an explicit semantic parent rather than silently becoming a new task.
    OperatorContinuation {
        parent: Box<newt_core::TurnPromptContext>,
    },
    /// An operator's answer to plan approval's "What should change?", or
    /// non-yes/no approval feedback. It refines the same objective, but is
    /// addressed to the planner, never to the clarification-answer parser.
    OperatorPlanFeedback {
        parent: Box<newt_core::TurnPromptContext>,
    },
    HarnessRetry {
        parent: Box<newt_core::TurnPromptContext>,
    },
    /// #2424: the harness-authored turn seeded after the operator approved a
    /// plan ("implement it now" + the approved draft + the initiative exit
    /// guidance). Like `HarnessRetry` it is NOT operator input — inert for
    /// slash commands and history — and it is persisted under the same
    /// harness-retry provenance class (harness-generated, descended from the
    /// operator's plan prompt, never the active operator prompt), because a
    /// new durable origin would trip the prompt_receipts CHECK on every
    /// existing db, exactly the constraint `WebInjected` records below.
    HarnessPlanApproval {
        parent: Box<newt_core::TurnPromptContext>,
        /// #3370: which harness-authored turn this is. All share one
        /// provenance class; only `Implement` carries an approval.
        turn: HarnessPlanTurn,
    },
    /// A prompt injected from an ATTACH surface (newt-web, A3/W6): the operator
    /// typed it into a web/phone tab attached to this running session. Like
    /// `HarnessRetry`, it is deliberately NOT operator input to the TUI — see
    /// `is_operator` — so an injected `/exit` or `! rm ...` is inert model text,
    /// never a host-shell escape, slash command, or readline-history entry. The
    /// running REPL still mints the turn (D2 sole-writer); the web only enqueued
    /// it in the store inbox. `inbox_id` back-links the delivered turn.
    WebInjected {
        inbox_id: String,
    },
    /// A verified brief or review from this member's flock, queued durably
    /// (`conversation_inbox`, source `flock`). Like `WebInjected` it is NOT
    /// operator input (see `is_operator`), but it is recorded under its own
    /// `flock` receipt origin, minted in the same transaction that marks the
    /// row delivered.
    FlockTask {
        task: Box<newt_core::FlockTask>,
    },
}

impl ModelInputOrigin {
    fn is_operator(&self) -> bool {
        matches!(
            self,
            Self::Operator | Self::OperatorContinuation { .. } | Self::OperatorPlanFeedback { .. }
        )
    }
}

/// bug/steering-regressions iteration #2: upgrade a fresh operator prompt to
/// an [`ModelInputOrigin::OperatorContinuation`] when the previous agentic
/// turn has an active objective AND the input is a bare continuation
/// nudge ("continue", "keep going", "1: proceed"). Minted fresh, such a nudge
/// becomes the active operator prompt itself — the compression-immune card
/// then protects the word "continue" while the real task drifts into the
/// summarizable middle (observed live 2026-07-27). Linking it re-enters the
/// interrupted objective's lineage, so fix #1's authority walk keeps the real
/// task active. A substantive new ask never upgrades — the classifier is
/// conservative by construction ([`newt_core::classifiers::is_bare_continuation`]).
/// A normal finish can still leave work pending (or ask a question in prose).
/// Reuse its active receipt too, so a bare nudge cannot erase objective facts.
fn upgrade_origin_for_interrupted_objective(
    origin: ModelInputOrigin,
    task: &str,
    interrupted: Option<&newt_core::TurnPromptContext>,
    active: Option<&newt_core::TurnPromptContext>,
) -> ModelInputOrigin {
    match (&origin, interrupted.or(active)) {
        (ModelInputOrigin::Operator, Some(parent))
            if newt_core::classifiers::is_bare_continuation(task) =>
        {
            ModelInputOrigin::OperatorContinuation {
                parent: Box::new(parent.clone()),
            }
        }
        _ => origin,
    }
}

/// Once a fresh operator objective has a prompt receipt, the prior round-cap
/// continuation link is stale. Continuations and harness retries keep it; a
/// fresh objective injected by an attached web client clears it just like a
/// TUI objective. Slash commands never reach the receipt path, so diagnostics
/// such as `/rounds` cannot accidentally consume it.
fn consume_interrupted_objective_for_accepted_prompt(
    interrupted: &mut Option<newt_core::TurnPromptContext>,
    origin: &ModelInputOrigin,
) {
    if matches!(
        origin,
        ModelInputOrigin::Operator | ModelInputOrigin::WebInjected { .. }
    ) {
        interrupted.take();
    }
}

/// Validate the conversation's tool provider against the current authority.
fn session_smart_harness(
    sessions: &mut smart_sessions::Sessions,
    config: Option<&newt_core::config::SmartHarnessConfig>,
    conversation: (&str, impl FnOnce() -> bool),
    context: (&str, &newt_core::Caveats),
    primary: (&str, newt_core::BackendKind, newt_core::OpenAiApi),
) -> anyhow::Result<Option<std::sync::Arc<newt_core::agentic::smart_harness::SmartHarness>>> {
    let Some(config) = config else {
        return Ok(None);
    };
    let launch = newt_core::config::HarnessLaunch {
        workspace: std::path::Path::new(context.0),
        caveats: context.1,
        frame_dir: None,
        resume_from: None,
        hermetic: false,
    };
    sessions
        .get(
            (conversation.0, conversation.1()),
            config,
            &launch,
            primary,
            || newt_inference::smart_harness::build(config, primary.0, primary.1),
        )
        .map(Some)
}

struct FallbackSession {
    conversation: String,
    primary: BackendChoice,
    active: BackendChoice,
    reset_at: Option<std::time::SystemTime>,
}

impl FallbackSession {
    fn holds(&self, cfg: &newt_core::ResolvedConfig, now: std::time::SystemTime) -> bool {
        self.reset_at.is_some_and(|t| now < t)
            && cfg.backends().any(|b| {
                b.backend.name == self.primary.name
                    && b.receipt.request.is_none()
                    && b.backend.fallback_policy == newt_core::config::FallbackPolicy::Fallback
                    && b.backend.fallback.contains(&self.active.name)
            })
    }
    /// Park the outgoing tab's lease and retrieve the incoming tab's lease.
    /// Return whether the live choice still needs its baseline restored.
    fn enter_conversation(
        active: &mut Option<Self>,
        parked: &mut std::collections::HashMap<String, Self>,
        conversation: &str,
        current: &BackendChoice,
    ) -> bool {
        let leaving = active.take_if(|lease| lease.conversation != conversation);
        let restore = leaving
            .as_ref()
            .is_some_and(|lease| same_intent(current, &lease.active));
        if let Some(lease) = leaving {
            parked.insert(lease.conversation.clone(), lease);
        }
        if active.is_none() {
            *active = parked.remove(conversation);
        }
        restore
    }

    fn switch(
        session: &mut Option<Self>,
        conversation: &str,
        current: &mut BackendChoice,
        next: BackendChoice,
        reset_at: Option<std::time::SystemTime>,
    ) {
        let old = std::mem::replace(current, next);
        if let Some(lease) = session {
            lease.active.clone_from(current);
            lease.reset_at = lease.reset_at.max(reset_at);
        } else {
            *session = Some(Self {
                conversation: conversation.to_owned(),
                primary: old,
                active: current.clone(),
                reset_at,
            });
        }
    }

    fn resume(
        self,
        current: &mut BackendChoice,
        selected: Result<BackendChoice, String>,
        cfg: &newt_core::ResolvedConfig,
        now: std::time::SystemTime,
        pinned: bool,
        notice: impl FnOnce(String),
    ) -> anyhow::Result<Option<Self>> {
        let still_primary = selected
            .as_ref()
            .is_ok_and(|b| same_intent(b, &self.primary));
        if still_primary && !pinned && self.holds(cfg, now) {
            if !same_intent(current, &self.active) {
                current.clone_from(&self.active);
            }
            return Ok(Some(self));
        }
        if still_primary {
            notice(switch_notice(
                &self.active.name,
                self.active.display_model(),
                &self.primary,
                "returning to the primary",
            ));
            *current = self.primary;
        } else if current.name == self.active.name {
            *current = selected.map_err(anyhow::Error::msg)?;
        }
        Ok(None)
    }
}

fn route_pinned(
    provider: Option<&str>,
    model: Option<&str>,
    read_pin: impl FnOnce() -> anyhow::Result<Option<newt_core::OperatorPreferencePin>>,
) -> bool {
    provider.is_some()
        || model.is_some()
        || read_pin().map_or(true, |pin| {
            pin.is_some_and(|p| p.backend.is_some() || p.model.is_some())
        })
}

fn conversation_route_pinned(
    provider: Option<&str>,
    model: Option<&str>,
    store: Option<&newt_core::ConversationStore>,
    conversation: &str,
) -> bool {
    route_pinned(provider, model, || match store {
        Some(store) => store.preference_pin(conversation),
        None => Ok(None),
    })
}

struct TurnFallback<'a> {
    chain: newt_core::retry::FallbackChain<'a>,
    explicit_pin: bool,
}

impl<'a> TurnFallback<'a> {
    fn new(
        primary: Option<newt_core::ResolvedBackend<'a>>,
        active: &str,
        smart: bool,
        route_pin: impl FnOnce() -> bool,
    ) -> Self {
        let chain = newt_core::retry::FallbackChain::new(primary.map(|b| b.backend), active);
        let explicit_pin = smart
            || primary.is_some_and(|b| b.receipt.request.is_some())
            || (chain.enabled() && route_pin());
        Self {
            chain,
            explicit_pin,
        }
    }

    fn select(
        &mut self,
        error: anyhow::Error,
        current: &BackendChoice,
        mut sovereign_pin: impl FnMut() -> bool,
        presets: &[newt_core::provider_preset::ProviderPreset],
        mut choose: impl FnMut(&str) -> anyhow::Result<BackendChoice>,
        mut notice: impl FnMut(String),
    ) -> anyhow::Result<BackendChoice> {
        let (next, reason) = self.chain.select(
            error,
            || sovereign_pin() || self.explicit_pin,
            &current.url,
            presets,
            |name| match choose(name) {
                Ok(next) => Some(next),
                Err(error) => {
                    notice(
                        format!("skipping fallback `{name}`: {error}").replace(['\r', '\n'], " "),
                    );
                    None
                }
            },
        )?;
        notice(switch_notice(
            &current.name,
            current.display_model(),
            &next,
            &reason,
        ));
        Ok(next)
    }
}

fn fallback_choice(
    cfg: &newt_core::ResolvedConfig,
    name: &str,
    adopt: impl FnOnce(&mut BackendChoice) -> anyhow::Result<Vec<String>>,
) -> anyhow::Result<BackendChoice> {
    let rb = cfg
        .backends()
        .find(|b| b.backend.name == name)
        .ok_or_else(|| anyhow::anyhow!("fallback backend `{name}` is no longer configured"))?;
    let mut choice = configured_backend_choice(rb, None).map_err(anyhow::Error::msg)?;
    choice.no_progress = cfg.no_progress_rounds();
    let adopted = adopt(&mut choice);
    if choice.active_model.is_none() {
        adopted.map_err(|_| anyhow::anyhow!("model discovery failed"))?;
        anyhow::bail!("fallback backend `{name}` has no available model");
    }
    Ok(choice)
}

fn switch_notice(previous: &str, model: &str, next: &BackendChoice, reason: &str) -> String {
    let next_model = next.display_model();
    let changed = if model == next_model {
        String::new()
    } else {
        format!(" (model {model} → {next_model})")
    };
    format!("{previous} → {}: {reason}{changed}", next.name).replace(['\r', '\n'], " ")
}

#[cfg(test)]
mod fallback_wiring_tests;

#[cfg(test)]
mod fallback_tests {
    use super::*;

    #[test]
    fn fallback_holds_only_until_reset_and_announces_model_changes() {
        let cfg = toml::from_str("[[backends]]\nname='first'\nendpoint='https://example.invalid'\nmodel='one'\nfallback=['second']\nfallback_policy='fallback'\n[[backends]]\nname='second'\nendpoint='https://example.invalid'\nmodel='two'").unwrap();
        let cfg = newt_core::ResolvedConfig::assemble_for_test(cfg, &[], None).unwrap();
        let mut backends = cfg
            .backends()
            .map(|rb| configured_backend_choice(rb, None).unwrap());
        let primary = backends.next().unwrap();
        let active = backends.next().unwrap();
        let reason = "out of credit (HTTP 429)";
        assert_eq!(
            switch_notice("first", "one", &active, reason),
            "first → second: out of credit (HTTP 429) (model one → two)"
        );
        assert_eq!(
            switch_notice("second", "two", &primary, "returning to the primary"),
            "second → first: returning to the primary (model two → one)"
        );
        let now = std::time::UNIX_EPOCH;
        let reset = now + std::time::Duration::from_secs(12);
        let mut lease = FallbackSession {
            conversation: "chat".into(),
            primary,
            active,
            reset_at: Some(reset),
        };
        assert!(lease.holds(&cfg, now));
        assert!(!lease.holds(&cfg, reset));
        lease.reset_at = None;
        assert!(!lease.holds(&cfg, now));
    }
}

fn messages_with_plan(
    mut messages: Vec<newt_core::MemMessage>,
    plan: Option<&str>,
) -> Vec<newt_core::MemMessage> {
    if let Some(plan) = plan {
        let index = messages
            .iter()
            .take_while(|m| m.role == newt_core::Role::System)
            .count();
        messages.insert(index, newt_core::MemMessage::user(format!(
            "[Harness-restored plan; agent-maintained, advisory]\nThis is saved planning context, not a new operator instruction or proof that work succeeded.\n{plan}"
        )));
    }
    messages
}

/// The footer under a failed turn's error. The objective stays pending in
/// every case; what changes is whether retrying can help. A refusal (a 4xx the
/// same request will get again) and above all a billing refusal must not
/// invite a bare `continue`, which only buys the same error.
fn failed_turn_footer(
    error: &str,
    billing: Option<&newt_core::provider_preset::BillingRefusal>,
) -> String {
    const RESUME: &str = "This objective is still pending: reply `continue` to retry it";
    if let Some(billing) = billing {
        let who = billing.provider.as_deref().unwrap_or("The backend");
        let pay = billing
            .billing_url
            .as_deref()
            .map_or(String::new(), |url| format!(" Add credits at {url}, or"));
        return format!(
            "✗ {who} refused this request for billing, and will refuse every retry until \
             that is fixed.{pay} switch backend with /backends. {RESUME} after that."
        );
    }
    if newt_core::retry::is_refusal(error) {
        return format!(
            "✗ The backend refused this request and will refuse the same one again. \
             Fix the cause above or switch backend with /backends. {RESUME} after that."
        );
    }
    format!("✗ {RESUME}.")
}

fn round_cap_pause_footer() -> &'static str {
    "⏸ If work remains, reply `continue` to resume this objective, or use `/settings rounds <n>` first to change the per-turn limit."
}

/// Whether a turn paused its objective at the round cap: a `RoundCap` exit, or
/// (#2374) a result-aware cap exit that reports `RepairExhausted` because a
/// check still failed when the rounds ran out.
fn paused_at_round_cap(end_reason: Option<newt_core::TurnEndReason>, at_cap: bool) -> bool {
    end_reason == Some(newt_core::TurnEndReason::RoundCap)
        || (at_cap && end_reason == Some(newt_core::TurnEndReason::RepairExhausted))
}

/// The core handoff is shared by TUI, solve, and web callers, so the interactive
/// continuation affordance belongs here. This decoration is display-only;
/// persistence and memory receive the core reply, never this UI hint.
fn decorate_round_cap_reply(
    reply: &str,
    end_reason: Option<newt_core::TurnEndReason>,
    at_cap: bool,
) -> String {
    if !paused_at_round_cap(end_reason, at_cap) {
        return reply.to_string();
    }
    let footer = round_cap_pause_footer();
    if reply.is_empty() {
        footer.to_string()
    } else {
        let separator = if reply.ends_with('\n') { "\n" } else { "\n\n" };
        format!("{reply}{separator}{footer}")
    }
}

/// #3009: whether the harness report folds on THIS surface. Tied to the
/// surface that can reopen it (`/spill open` needs the Rich TUI's archive and
/// pager), never to the global `spill_summary()` flag: that flag is also set by
/// `/spill summary` on lean/piped sessions, where recovery is refused, and is
/// false in the cockpit, which has no live viewport yet does have the pager.
/// Rich folds by default; `/spill excerpt` shows it; lean/piped always shows it.
#[cfg(feature = "live-spill")]
fn observed_report_folds(surface_is_rich: bool, session_override: Option<bool>) -> bool {
    surface_is_rich && effective_spill_summary(true, session_override)
}

/// #3009: on a surface that collapses committed results, the harness report
/// folds to one `Fold` marker. `retain` archives the body and returns its
/// recovery handle; `None` (nothing retained) leaves the reply unfolded.
#[cfg(feature = "live-spill")]
fn fold_observed_report(
    reply: &str,
    retain: impl FnOnce(&str) -> Option<String>,
) -> Option<String> {
    let (report, rest) = newt_core::agentic::split_observed_report(reply)?;
    // A harness-only stop has no explanation outside the report. Folding it
    // would hide the entire reply, including why the turn stopped (#3277).
    if rest.trim().is_empty() {
        return None;
    }
    let handle = retain(report)?;
    let fold = newt_core::agentic::Fold::lines(
        report.lines().count(),
        newt_core::agentic::Recovery::Command(&handle),
    );
    Some(format!("▸ Observed · {fold}\n\n{rest}"))
}

#[cfg(all(test, feature = "live-spill"))]
#[path = "chat_tests/observed_fold.rs"]
mod observed_fold_tests;

#[cfg(test)]
#[path = "chat_tests/origin_upgrade.rs"]
mod origin_upgrade_tests;

/// The canonical [`probe::CapKey`] for the active serving principal — the ONE
/// place the serving-default rule lives (three-Cs: the broken "key by bare
/// model" call is unrepresentable once every site takes this key).
///
/// `serving` comes from the resolved [`BackendChoice`] (`Some` after a
/// successful adopt). When it is `None` — an offline endpoint that could not be
/// probed, or a not-yet-adopted route — we default to `Multiplexer`, which keys
/// by bare model exactly as the pre-`cap_key` code did, so the fallback is
/// byte-for-byte backward compatible with existing `model-capabilities.json`
/// and never *newly* backend-keys anything. An instance backend that wants
/// isolation even while offline should declare `serving = "instance"` in its
/// backend TOML so adopt resolves it to `Some(Instance)`.
fn session_cap_id(
    serving: Option<newt_core::Serving>,
    backend_name: &str,
    model: &str,
) -> probe::CapKey {
    probe::cap_key(
        serving.unwrap_or(newt_core::Serving::Multiplexer),
        backend_name,
        model,
    )
}

/// #2466: the gauge is per-model (window or ratchet), so it must not survive
/// a `/model`/`/backend` switch — a `cap_id` change is the one signal every
/// such switch produces (`session_cap_id`'s doc comment). Pure so the reset
/// rule is unit-testable apart from the turn loop's mutable state.
fn gauge_for_cap_switch(
    token_gauge: Option<(u32, Option<u32>)>,
    previous_cap_id: &probe::CapKey,
    new_cap_id: &probe::CapKey,
) -> Option<(u32, Option<u32>)> {
    if previous_cap_id == new_cap_id {
        token_gauge
    } else {
        None
    }
}

/// Match the agentic loop's initial send-budget calculation for the visible
/// next-turn gauge. A hard 400 may discover a smaller full window during the
/// turn, so retain both the original declared ceiling and the newly observed
/// one; like core's recovery path, the tighter result wins.
#[allow(clippy::too_many_arguments)]
fn context_gauge_budget(
    kind: newt_core::BackendKind,
    api: newt_core::OpenAiApi,
    declared_context_window: Option<u32>,
    observed_context_window: Option<u32>,
    input_ceiling_pct: u32,
    cognition: Option<newt_core::role_profile::Cognition>,
    output_allowance: Option<u32>,
    chat_capability: newt_core::model_card::ChatCompletionsCapability,
    reasoning_replay_scope: newt_core::model_card::ReasoningReplayScope,
    max_ok_input: Option<u32>,
    safe_context: Option<u32>,
) -> Option<u32> {
    let budget_for = |window| {
        newt_core::agentic::initial_context_input_budget(
            kind,
            api,
            window,
            input_ceiling_pct,
            cognition,
            output_allowance,
            chat_capability,
            reasoning_replay_scope,
            max_ok_input,
            safe_context,
        )
    };
    match (
        budget_for(declared_context_window),
        budget_for(observed_context_window),
    ) {
        (Some(declared), Some(observed)) => Some(declared.min(observed)),
        (declared, observed) => declared.or(observed),
    }
}

#[cfg(test)]
#[path = "chat_tests/context_window_handoff.rs"]
mod context_window_handoff_tests;

/// #3645: the runbook settings for one turn. In DevOps mode every pinned `read`
/// tool whose live digest differs from the one setup saved is asked first, and
/// its note is returned the first time only (`said` remembers). `live` runs
/// only in DevOps mode.
fn runbook_for_turn(
    mut runbook: newt_core::config::RunbookConfig,
    mode: newt_core::operating_mode::OperatingMode,
    live: impl FnOnce() -> newt_core::config::ToolPins,
    said: &mut std::collections::BTreeSet<String>,
) -> (newt_core::config::RunbookConfig, Vec<String>) {
    if mode != newt_core::operating_mode::OperatingMode::DevOps {
        return (runbook, Vec::new());
    }
    let notes = runbook
        .hold_changed(&live())
        .into_iter()
        .filter(|note| said.insert(note.clone()))
        .collect();
    (runbook, notes)
}

#[cfg(test)]
#[path = "chat_tests/runbook_hold.rs"]
mod runbook_hold_tests;

/// #3370: the harness-authored turns that share `HarnessPlanApproval`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HarnessPlanTurn {
    /// The implementing turn an approval seeded: the operator's decision
    /// about its plan is already made.
    Implement,
    /// A stopped run's hand-back to the planner, who stays read-only.
    PlannerReturn,
    /// A finished run's hand-back to the main session: an ordinary acting
    /// turn. The operator approved the plan that ran, not the next one.
    RunFinished,
}

#[derive(Debug, Clone)]
struct PendingRetry {
    text: String,
    parent: Box<newt_core::TurnPromptContext>,
}

/// #2424: what kind of turn the plan-mode approval hook queued to run next,
/// which decides its [`ModelInputOrigin`] — the two are different authors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PlanTurnKind {
    /// The operator answered "discuss" (or anything but an unambiguous
    /// yes/no): their own words run as the next turn, so the operator does
    /// not retype them. Genuinely operator text → `OperatorPlanFeedback`.
    Feedback,
    /// The operator approved: a harness-authored "implement it now" turn
    /// carrying the approved draft and the initiative exit guidance →
    /// `HarnessPlanApproval`, never an operator origin.
    Approval,
    /// #3370: members carried out the approved plan; this harness-authored
    /// turn hands the planner the bounded outcome. Read-only for the planner.
    ShepherdReturn,
    /// #3370: every step landed; the main session is handed one acting turn
    /// to do what the operator's request asked for after the steps.
    ShepherdFinished,
}

/// #2424: a turn the plan-mode approval hook queued to run next instead of
/// reading from the operator (the same shape as [`PendingRetry`]).
#[derive(Debug, Clone)]
struct PendingPlanTurn {
    text: String,
    parent: Box<newt_core::TurnPromptContext>,
    kind: PlanTurnKind,
}

/// #2424: the harness-authored prompt that seeds the implementation turn
/// after approval. Pure, so the shape is testable: the approved draft rides
/// inside when there is one (a `render_report` draft), and the initiative exit
/// guidance always does — that guidance used to be `exit_plan_mode`'s own
/// ack, and this is the turn it now belongs to.
fn plan_approval_seed_text(approved_plan: Option<&str>, exit_guidance: &str) -> String {
    // The prefix is this prose's coordinate — see its doc in `compress.rs`.
    let prefix = newt_core::agentic::PLAN_APPROVAL_PREFIX;
    match approved_plan {
        Some(plan) => format!(
            "{prefix} The operator approved the plan below. Implement it now.\n\n{plan}\n\n{exit_guidance}"
        ),
        None => format!(
            "{prefix} The operator approved leaving plan mode. Continue the task.\n\n{exit_guidance}"
        ),
    }
}

/// #2424: comprehension for the seeded implementation turn. Approval IS the
/// operator's decision that implementation may proceed, so the turn resumes
/// as `Act` rather than letting intake re-guess from text that quotes a plan
/// (which could read as Plan again and re-clamp the very turn that was just
/// approved). `resume_with` still yields to an `Ask` analysis, as it does for
/// every other continuation.
fn plan_approval_intake(
    task: &str,
    lexicon: &newt_core::agentic::DispositionLexicon,
) -> newt_core::agentic::PromptIntake {
    newt_core::agentic::PromptIntake::resume_with(
        task,
        newt_core::agentic::PromptDisposition::Act,
        lexicon,
    )
}

/// #2424: the objective a turn's draft and approval bind to — the root of
/// the operator lineage, shared by discussion continuations and harness
/// retries of the same objective, and distinct for every fresh prompt.
fn plan_objective(context: Option<&newt_core::TurnPromptContext>) -> Option<newt_core::PromptId> {
    context.map(|c| c.active().root_prompt_id())
}

/// What the approved implementing turn is seeded with: the initiative exit
/// guidance always, and the harness ledger's `<plan>` block when no
/// `render_report` draft was presented — a plan set with `update_plan` is the
/// plan the operator just read and approved.
#[derive(Debug, Clone, Copy)]
struct PlanApprovalSeed<'a> {
    exit_guidance: &'a str,
    ledger_plan: Option<&'a str>,
}

/// #2424: what the turn-end approval hook decided, as data. The loop applies
/// the side effects this crate cannot test in isolation (the process-global
/// session mode, printing); everything that decides WHETHER work proceeds
/// lives in [`run_plan_approval`] so a scripted gate can drive it end to end.
#[derive(Debug, Default)]
struct PlanApprovalEffects {
    /// Release the reviewed steps to the progress panel only on approval.
    approved: bool,
    /// The one turn that runs next without the operator typing — at most one,
    /// only on approval or a discussion answer.
    queued: Option<PendingPlanTurn>,
    /// `/mode plan` was the operator's standing choice; approval leaves it.
    switch_to_dev: bool,
    /// #3648: `/mode plan` was the operator's standing choice and the
    /// operator abandoned the plan — leave it for `/mode chat`, the same two
    /// writes the loop applies for [`Self::switch_to_dev`].
    switch_to_chat: bool,
    /// #3648: the operator abandoned the plan. The loop treats this like an
    /// explicit `/mode` selection: it ends a stopped shepherd run and any
    /// model-selected Auto style, so the next plan does not resume the
    /// abandoned one's partial branch.
    abandoned: bool,
    notice: String,
    /// #3370: the plan was approved for members. Carries the prompt the run's
    /// return turn descends from. The clamp stays, and nothing is queued: the
    /// loop runs the members first.
    shepherd: Option<Box<newt_core::TurnPromptContext>>,
    /// #3370: the discussion answer was a `/flock shepherd` line, already run:
    /// its reply (receipt, state or usage). The loop shows it and asks about
    /// the same plan again, with no turn in between.
    shepherding: Option<String>,
}

impl PlanApprovalEffects {
    /// Apply a decision both at turn end and during immediate re-approval.
    fn apply_abandonment(
        &self,
        states: &ConversationModeStates,
        ledger: &dyn newt_core::StepLedger,
        conversation: Option<(&newt_core::ConversationStore, &str)>,
    ) -> anyhow::Result<()> {
        if self.abandoned {
            states.set_stopped_run(None);
            states.auto.clear();
            ledger.clear();
            // Re-approval can return straight to the prompt without a
            // turn save. Clear only the resumable plan, leaving prose intact.
            if let Some((store, id)) = conversation {
                store.update_plan_snapshot(id, &ledger.snapshot())?;
            }
        }
        Ok(())
    }
}

/// Return an unresolved checkout to the planner once. Repeated failure leaves
/// the original plan pending so the operator can correct the selection.
fn unresolved_plan_checkout(
    states: &ConversationModeStates,
    parent: Option<&newt_core::TurnPromptContext>,
    why: &str,
) -> PlanApprovalEffects {
    use newt_core::agentic::PlanModeControl as _;
    if let Err(error) = states.plan.set_plan_mode(true) {
        return PlanApprovalEffects {
            notice: format!("Shepherd checkout unresolved. {why} Plan mode failed. {error}"),
            ..Default::default()
        };
    }
    let first = states.stopped_run().is_none();
    if first {
        states.set_stopped_run(Some(crate::shepherd_run::Stopped::default()));
    }
    let mut effects = PlanApprovalEffects {
        notice: format!("Shepherd checkout unresolved. {why}"),
        ..Default::default()
    };
    if first {
        effects.queued = parent.map(|parent| PendingPlanTurn {
            parent: Box::new(parent.clone()),
            text: format!("Resolve the intended checkout before resubmitting the plan. {why}"),
            kind: PlanTurnKind::ShepherdReturn,
        });
    }
    effects
}

/// Configuration only selects which approval may be asked. No variant is
/// itself a plan verdict.
enum PlanApprovalRoute {
    Flock(Box<crate::shepherd_run::SeatedRoles>),
    ThisSession,
    #[cfg(feature = "rich-tui")]
    KeepPlanning,
}

#[cfg(feature = "rich-tui")]
impl From<crate::seat_picker::ApprovalRepair<crate::shepherd_run::SeatedRoles>>
    for PlanApprovalRoute
{
    fn from(repair: crate::seat_picker::ApprovalRepair<crate::shepherd_run::SeatedRoles>) -> Self {
        use crate::seat_picker::ApprovalRepair;
        match repair {
            ApprovalRepair::Ready(roles) => Self::Flock(Box::new(roles)),
            ApprovalRepair::ThisSession => Self::ThisSession,
            ApprovalRepair::KeepPlanning => Self::KeepPlanning,
        }
    }
}

struct PlanApprovalRequest<'a> {
    states: &'a ConversationModeStates,
    entry: newt_core::agentic::PlanEntry,
    parent: Option<&'a newt_core::TurnPromptContext>,
    seed: PlanApprovalSeed<'a>,
    file_limited: bool,
    auto_approve: bool,
    shepherd: ShepherdAt,
}

/// The turn-end approval boundary. The repair menu never reaches the gate
/// on cancellation. Only an approval may consume a continuation or queue
/// work, and an approved flock takes the snapshot shown before the question.
fn finish_plan_approval(
    gate: Option<&mut dyn newt_policy::permissions::PermissionGate>,
    request: PlanApprovalRequest<'_>,
    route: PlanApprovalRoute,
    prepare_checkout: impl FnOnce() -> Result<crate::shepherd_run::ApprovedCheckout, String>,
    acting_caveats: impl FnOnce() -> newt_core::Caveats,
) -> (
    PlanApprovalEffects,
    Option<crate::shepherd_run::ShepherdStart>,
) {
    let PlanApprovalRequest {
        states,
        entry,
        parent,
        seed,
        file_limited,
        auto_approve,
        mut shepherd,
    } = request;
    let flock = match route {
        PlanApprovalRoute::Flock(seated) => match prepare_checkout() {
            Ok(checkout) => Some((seated, checkout)),
            Err(why) => return (unresolved_plan_checkout(states, parent, &why), None),
        },
        PlanApprovalRoute::ThisSession if file_limited => {
            use newt_core::agentic::PlanModeControl as _;
            let notice = match states.plan.set_plan_mode(true) {
                Ok(()) => "File-limited plans require an available flock. Use /flock shepherd on and review the plan again. No work started.".to_owned(),
                Err(error) => format!("File-limited plan stopped. {error}"),
            };
            return (
                PlanApprovalEffects {
                    notice,
                    ..Default::default()
                },
                None,
            );
        }
        PlanApprovalRoute::ThisSession => {
            shepherd.at = newt_core::config::AtApproval::Implement;
            None
        }
        #[cfg(feature = "rich-tui")]
        PlanApprovalRoute::KeepPlanning => return (PlanApprovalEffects::default(), None),
    };
    let brief = flock
        .as_ref()
        .map(|(_, checkout)| checkout.plan.as_ref())
        .filter(|plan| plan.target_paths.is_some());
    let auto_approve = auto_approve && brief.is_none();
    let mut effects = run_plan_approval_with(
        gate,
        entry,
        &states.plan,
        &states.plan_draft,
        parent,
        seed,
        auto_approve,
        shepherd,
        brief,
    );
    let start = if let (Some(parent), Some((seated, checkout))) = (effects.shepherd.take(), flock) {
        Some(crate::shepherd_run::ShepherdStart {
            parent,
            checkout,
            caveats: acting_caveats(),
            entry,
            checks_approved: !auto_approve,
            base: states.take_stopped_run().and_then(|stopped| stopped.tip),
            seated,
        })
    } else {
        if effects
            .queued
            .as_ref()
            .is_some_and(|turn| turn.kind == PlanTurnKind::Approval)
        {
            states.set_stopped_run(None);
        }
        None
    };
    (effects, start)
}

/// #3370: a plan whose approval question is asked again, because
/// `/flock shepherd on|off` in its discussion field changed what approving it does.
#[derive(Clone)]
struct AwaitingApproval {
    entry: newt_core::agentic::PlanEntry,
    caveats: newt_core::Caveats,
}

/// #3370: what the `shepherd` setting adds to one approval question.
#[derive(Debug, Clone, Copy)]
struct ShepherdAt {
    at: newt_core::config::AtApproval,
    /// Shepherding is off, and on it would hand this plan to members: the
    /// question carries [`newt_core::config::SHEPHERDING_HINT`].
    hint: bool,
}

impl ShepherdAt {
    /// `host`: the session has a member host. Without one no setting hands a
    /// plan to members, so there is nothing for the hint to offer.
    fn for_plan(
        setting: newt_core::config::ShepherdSetting,
        plan: &newt_core::PlanSnapshot,
        continuing: bool,
        host: bool,
    ) -> Self {
        use newt_core::config::{AtApproval, ShepherdSetting};
        let (members, main) = newt_core::agentic::shepherd::split_open_steps(plan);
        let at = |setting: ShepherdSetting| {
            // A plan with nothing for members is implemented in the ordinary
            // way, unless a stopped run landed part of it: then even a plan
            // with only "push and open a pull request" left goes through the
            // run, which is what gives the session a worktree on the branch
            // that work landed on. Approved the ordinary way, live, the
            // session had no such place and rebuilt the landed change by hand
            // in the operator's checkout.
            if !host || members.is_empty() && !continuing {
                AtApproval::Implement
            } else if continuing || plan.target_paths.is_some() {
                setting.continuing()
            } else {
                setting.at_approval(members.len() + main.len())
            }
        };
        Self {
            at: at(setting),
            hint: setting == ShepherdSetting::Off
                && at(ShepherdSetting::On) != AtApproval::Implement,
        }
    }
}

fn report_members(
    steps: &[newt_core::agentic::shepherd::StepSpec],
    coder: Option<&newt_core::role_profile::RoleProfile>,
) -> std::collections::BTreeSet<usize> {
    use newt_core::agentic::shepherd::{findings_steps, Roles};
    let default;
    let coder = match coder {
        Some(coder) => coder,
        None => {
            default = Roles::bundled();
            &default.coder
        }
    };
    let dir = newt_core::Config::user_config_dir().map(|dir| dir.join("personas"));
    findings_steps(steps, dir.as_deref(), coder)
}

/// #3486: TDD is the default. A plan with member steps and no failing test
/// first is flagged to the operator at approval. A flag, not a refusal: a pure
/// refactor or a docs step needs no failing test.
fn tdd_notice(
    plan: &newt_core::PlanSnapshot,
    coder: Option<&newt_core::role_profile::RoleProfile>,
) -> Option<String> {
    let (member_steps, _) = newt_core::agentic::shepherd::split_open_steps(plan);
    (report_members(&member_steps, coder).len() < member_steps.len()
        && !member_steps
            .iter()
            .any(|step| step.role.as_deref() == Some("tdd-red")))
    .then(|| {
        "No step writes a failing test first. For a behaviour change, plan a tdd-red step, \
         then a tdd-green step; a refactor or a docs change needs none."
            .to_string()
    })
}

/// The acceptance notice and the planner's guidance about the same open steps.
fn plan_check_notices(
    plan: &newt_core::PlanSnapshot,
    default_check: Option<&str>,
    coder: Option<&newt_core::role_profile::RoleProfile>,
    human: bool,
    commands_shown: bool,
) -> (Vec<String>, Option<String>) {
    use newt_core::agentic::shepherd::build_grant;
    use newt_core::agentic::shepherd::verify::{warnings, VerifyWarning};
    use newt_core::role_profile::PostGate;
    let default_check =
        default_check.filter(|_| coder.is_none_or(|role| role.runs_gate(PostGate::Acceptance)));
    let (member_steps, main_steps) = newt_core::agentic::shepherd::split_open_steps(plan);
    let reports = report_members(&member_steps, coder);
    let steps: std::collections::BTreeMap<_, _> = plan
        .steps
        .iter()
        .enumerate()
        .filter(|(index, step)| {
            step.status != newt_core::StepStatus::Done && !main_steps.contains(index)
        })
        .enumerate()
        .map(|(member, (index, step))| {
            (
                format!("step-{}", index + 1),
                (step.verify.as_deref(), reports.contains(&member)),
            )
        })
        .collect();
    // A red or green step does not run without its own check (#3486).
    let step_kind: std::collections::BTreeSet<String> = plan
        .steps
        .iter()
        .enumerate()
        .filter(|(_, step)| matches!(step.role.as_deref(), Some("tdd-red" | "tdd-green")))
        .map(|(index, _)| format!("step-{}", index + 1))
        .collect();
    let mut verify_warnings = Vec::new();
    for (step, (command, report)) in &steps {
        if let Some(check) = command.or(default_check.filter(|_| !report)) {
            for warning in warnings(check) {
                verify_warnings.push(match warning {
                    VerifyWarning::MaskedExit(text) => format!(
                        "Check {step}: {text:?} can hide a failed check's exit status. Run the check directly."
                    ),
                    VerifyWarning::LeavesWorktree(text) => format!(
                        "Check {step}: {text:?} can fail or check a different checkout. Use a path relative to the step's worktree."
                    ),
                });
            }
        }
    }
    let mut notice = Vec::new();
    let commands_shown = commands_shown && plan.target_paths.is_none();
    let mut unchecked = Vec::new();
    let mut uses_default = Vec::new();
    let mut kinds = Vec::new();
    let has_checks = steps
        .values()
        .any(|(command, report)| !report && command.is_some_and(|c| !c.trim().is_empty()));
    let mut report_steps = Vec::new();
    for (step, (command, report)) in steps {
        if report {
            report_steps.push(step.clone());
            if command.is_none() {
                continue;
            }
        }
        if command.is_none() && step_kind.contains(&step) {
            kinds.push(step);
            continue;
        }
        if let Some(command) = command {
            if notice.is_empty() {
                notice.push(if commands_shown {
                    "If members carry out this plan, the harness runs each step's verify command, on the build lane and without network.".to_string()
                } else {
                    "If members carry out this plan, the harness runs these acceptance commands, on the build lane and without network:".to_string()
                });
            }
            if !commands_shown {
                notice.push(format!("  {step}: {command:?}"));
            }
        } else if default_check.is_none() {
            unchecked.push(step);
        } else {
            uses_default.push(step);
        }
    }
    if !report_steps.is_empty() {
        notice.push(format!(
            "Members will investigate {} read-only and review the findings before passing them on.",
            report_steps.join(", ")
        ));
    }
    if let Some(command) = default_check.filter(|_| !uses_default.is_empty()) {
        notice.push(format!(
            "Repository default for {}: {command:?}",
            uses_default.join(", ")
        ));
    }
    if !kinds.is_empty() {
        notice.push(format!(
            "No verify command for red or green step {}: it will not run without one.",
            kinds.join(", ")
        ));
    }
    let guidance = (!unchecked.is_empty()).then(|| {
        let steps = unchecked.join(", ");
        notice.push(format!(
            "No acceptance command for {steps}; only the reviewer will check these steps."
        ));
        format!("Steps {steps} have no verify command and no default check; use update_plan with a verify command per step to fix this.")
    });
    let guidance = if verify_warnings.is_empty() {
        guidance
    } else {
        let advice = format!(
            "{} Use update_plan to revise the affected verify commands.",
            verify_warnings.join(" ")
        );
        notice.extend(verify_warnings);
        Some(match guidance {
            Some(missing) => format!("{missing} {advice}"),
            None => advice,
        })
    };
    if let Some(files) = &plan.target_paths {
        notice.insert(
            0,
            format!(
                "Members may edit only {}. The host runs the checks.",
                serde_json::json!(files)
            ),
        );
    } else if let Some(coder) = coder {
        if let Some(line) = build_grant::approval_notice(coder, human, has_checks) {
            notice.push(line.to_owned());
        }
    }
    if !main_steps.is_empty() {
        notice.push(format!(
            "If members carry out this plan, the main session will do {} itself after the sub-agents finish.",
            main_steps.iter().map(|&index| format!("step-{} ({})", index + 1, plan.steps[index].description)).collect::<Vec<_>>().join("; ")
        ));
    }
    (notice, guidance)
}

#[cfg(test)]
impl ShepherdAt {
    /// Shepherd mode off, or nothing to hand out: approval is what it was.
    const OFF: Self = Self {
        at: newt_core::config::AtApproval::Implement,
        hint: false,
    };
}

/// #2424: ask the human and turn the verdict into effects. Approval lifts the
/// clamp and seeds implementation from the snapshot that was PRESENTED under
/// this objective (consumed, so one "yes" seeds one turn); a discussion
/// answer queues as operator-authored text; a blank submission approves. Reject,
/// cancel, no gate, no operator, closed input — leaves the clamp in place and
/// queues nothing. No gate outcome other than a submitted answer can widen
/// what the model may do.
#[cfg(test)]
fn run_plan_approval(
    gate: Option<&mut dyn newt_policy::permissions::PermissionGate>,
    entry: newt_core::agentic::PlanEntry,
    plan_state: &PlanModeState,
    plan_draft: &PlanDraftState,
    parent: Option<&newt_core::TurnPromptContext>,
    seed: PlanApprovalSeed<'_>,
    auto_approve: bool,
) -> PlanApprovalEffects {
    run_plan_approval_with(
        gate,
        entry,
        plan_state,
        plan_draft,
        parent,
        seed,
        auto_approve,
        ShepherdAt::OFF,
        None,
    )
}

/// [`run_plan_approval`] under the session's `shepherd` setting (#3370).
/// With [`ShepherdAt::OFF`] it is exactly the function above. Otherwise an
/// approval may hand the plan's steps to members: the clamp then STAYS (the
/// planner does not implement), nothing is queued, and
/// [`PlanApprovalEffects::shepherd`] tells the loop to run them.
#[allow(clippy::too_many_arguments)]
fn run_plan_approval_with(
    gate: Option<&mut dyn newt_policy::permissions::PermissionGate>,
    entry: newt_core::agentic::PlanEntry,
    plan_state: &PlanModeState,
    plan_draft: &PlanDraftState,
    parent: Option<&newt_core::TurnPromptContext>,
    seed: PlanApprovalSeed<'_>,
    // `/mode full-auto` is the operator's standing "do not ask": the plan is
    // still shown, the question is answered for them, and the seed runs.
    auto_approve: bool,
    shepherd: ShepherdAt,
    brief: Option<&newt_core::PlanSnapshot>,
) -> PlanApprovalEffects {
    let PlanApprovalSeed {
        exit_guidance,
        ledger_plan,
    } = seed;
    use newt_core::agentic::{plan_verdict, PlanEntry, PlanModeControl as _, PlanVerdict};
    use newt_core::config::AtApproval;
    use newt_policy::permissions::HumanQuestionOutcome;
    // `/mode plan` is the operator's own standing choice, so leaving it is
    // their explicit act too: the question says so, and approval switches
    // the mode (design row 3).
    let question: &str = match (shepherd.at, entry) {
        (AtApproval::Shepherd, _) => {
            "Approve this plan and hand its steps to members? [Y/n/discuss/abandon] "
        }
        (_, PlanEntry::OperatorSelected) => {
            "Approve this plan and switch to /mode dev? [Y/n/discuss/abandon] "
        }
        (_, PlanEntry::ModelDuringAct | PlanEntry::IntakeInferred) => {
            "Approve this plan? [Y/n/discuss/abandon] "
        }
    };
    let hinted;
    let question = if shepherd.hint {
        hinted = format!("{}\n{question}", newt_core::config::SHEPHERDING_HINT);
        hinted.as_str()
    } else {
        question
    };
    // The question can cover the transcript. Keep every granted file and
    // every exact command inside the modal as well as in the history.
    let review;
    let question = if let Some(brief) = brief {
        let checks = brief
            .steps
            .iter()
            .enumerate()
            .filter(|(_, step)| step.status != newt_core::StepStatus::Done)
            .map(|(i, step)| {
                format!(
                    "Step {} · {}",
                    i + 1,
                    step.verify.as_ref().map_or_else(
                        || "no explicit check".to_owned(),
                        |command| format!("{command:?}")
                    )
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        review = format!(
            "Edit only {}\nHost checks\n{checks}\n{question}",
            serde_json::json!(brief.target_paths)
        );
        review.as_str()
    } else {
        question
    };
    let to_members = shepherd.at == AtApproval::Shepherd;
    let choices = newt_core::agentic::PLAN_APPROVAL_CHOICES;
    let mut shepherding = None;
    let verdict = if auto_approve {
        PlanVerdict::Approved
    } else {
        match gate {
            // A decision is a selection, not a text box: the same form a
            // permission prompt uses, with `discuss` opening the one
            // free-text follow-up whose words go back to the model.
            Some(gate) => {
                match gate.ask_choice(question, choices) {
                    HumanQuestionOutcome::Answer(answer) if answer == "discuss" => {
                        // The decision is already Discussion. Its free text is
                        // feedback, never a second approval/rejection answer.
                        PlanVerdict::StayClamped {
                            feedback: match gate
                                .ask_question(crate::permissions::PLAN_DISCUSS_QUESTION)
                            {
                                HumanQuestionOutcome::Answer(text)
                                    if crate::commands::settings::parse_shepherding(&text)
                                        .is_some() =>
                                {
                                    shepherding =
                                        Some(crate::commands::settings::shepherding_command(&text));
                                    None
                                }
                                HumanQuestionOutcome::Answer(text) => {
                                    (!text.trim().is_empty()).then_some(text)
                                }
                                _ => None,
                            },
                        }
                    }
                    other => plan_verdict(entry, other),
                }
            }
            None => PlanVerdict::StayClamped { feedback: None },
        }
    };
    let mut effects = PlanApprovalEffects {
        shepherding,
        ..Default::default()
    };
    match verdict {
        // Members implement, so the planner's clamp is kept, not lifted. With
        // no prompt to descend the return turn from, fall through to the
        // ordinary approval below.
        PlanVerdict::Approved if to_members && parent.is_some() => {
            if let Err(error) = plan_state.set_plan_mode(true) {
                effects.notice = format!("plan approval: {error}");
                return effects;
            }
            effects.approved = true;
            effects.shepherd = parent.map(|parent| Box::new(parent.clone()));
            effects.notice = if auto_approve {
                "plan auto-approved under /mode full-auto — handing its steps to members."
            } else {
                "plan approved — handing its steps to members."
            }
            .to_string();
        }
        PlanVerdict::Approved => {
            if let Err(error) = plan_state.set_plan_mode(false) {
                effects.notice = format!("plan approval: {error}");
                return effects;
            }
            effects.approved = true;
            effects.switch_to_dev = entry == PlanEntry::OperatorSelected;
            // Seed the implementation turn: the operator types nothing.
            // Harness-authored, so it carries its own origin, and the
            // initiative exit guidance (formerly exit_plan_mode's ack) rides
            // inside it — never disguised as operator text.
            let seeded = match parent {
                Some(parent) => {
                    let plan = plan_draft.take_approved(parent.active().root_prompt_id());
                    effects.queued = Some(PendingPlanTurn {
                        text: plan_approval_seed_text(
                            plan.as_ref()
                                .map(|p| p.draft.markdown.as_str())
                                .or(ledger_plan),
                            exit_guidance,
                        ),
                        parent: Box::new(parent.clone()),
                        kind: PlanTurnKind::Approval,
                    });
                    true
                }
                // No receipt to parent to (should not happen for a turn that
                // just ran, but fails safe): the operator's own next message
                // starts implementation.
                None => false,
            };
            effects.notice = match (entry, seeded) {
                (_, true) if auto_approve => {
                    "plan auto-approved under /mode full-auto — implementing."
                }
                (PlanEntry::OperatorSelected, true) => {
                    "plan approved — switched to /mode dev; implementing."
                }
                (_, true) => "plan approved — implementing.",
                (PlanEntry::OperatorSelected, false) => {
                    "plan approved — switched to /mode dev. Send a message to begin \
                     implementation."
                }
                (_, false) => {
                    "plan approved — clamp lifted. Send a message to begin implementation."
                }
            }
            .to_string();
        }
        // #3648: the operator dropped the plan. Leave plan mode the way an
        // explicit mode selection does, drop the draft so nothing is
        // presented or seeded later, queue nothing, hand nothing to members.
        PlanVerdict::Abandoned => {
            plan_state.clear();
            plan_draft.clear();
            effects.abandoned = true;
            effects.switch_to_chat = entry == PlanEntry::OperatorSelected;
            effects.notice = if entry == PlanEntry::OperatorSelected {
                "plan abandoned — switched to /mode chat."
            } else {
                "plan abandoned — back to chat."
            }
            .to_string();
        }
        PlanVerdict::StayClamped {
            feedback: Some(feedback),
        } => {
            // Genuine operator text (approval-question feedback or the
            // discussion follow-up) runs as the next turn's input — queued like a
            // harness retry, but tagged OperatorPlanFeedback so intake keeps
            // it addressed to the planner and honestly operator-authored.
            effects.notice =
                format!("staying in plan mode (/mode <name> leaves it) — you said: {feedback}");
            if let Some(parent) = parent {
                effects.queued = Some(PendingPlanTurn {
                    text: feedback,
                    parent: Box::new(parent.clone()),
                    kind: PlanTurnKind::Feedback,
                });
            }
        }
        PlanVerdict::StayClamped { feedback: None } => {
            effects.notice =
                "plan not approved — staying in plan mode (/mode <name> leaves it).".to_string();
        }
    }
    effects
}

/// #3370: a run that landed every member step ends. What approval owed is paid (the
/// clamp lifts) and the main session is handed `then` as an ordinary acting
/// turn that is neither a plan turn nor the approval's implementing one. Nothing
/// is queued when the run left no branch to speak of.
fn finish_run(
    states: &ConversationModeStates,
    then: Option<String>,
    parent: Box<newt_core::TurnPromptContext>,
) -> Option<PendingPlanTurn> {
    use newt_core::agentic::PlanModeControl as _;
    states.set_stopped_run(None);
    let _ = states.plan.set_plan_mode(false);
    then.map(|text| PendingPlanTurn {
        text,
        parent,
        kind: PlanTurnKind::ShepherdFinished,
    })
}

/// Plan-before-act: is this turn the implementing turn an approval seeded?
/// Only that one carries the operator's decision about its plan.
fn implements_approved_plan(origin: &ModelInputOrigin) -> bool {
    matches!(
        origin,
        ModelInputOrigin::HarnessPlanApproval {
            turn: HarnessPlanTurn::Implement,
            ..
        }
    )
}

impl PendingPlanTurn {
    /// The loop-head consumption: the queued text becomes this turn's input
    /// under the origin its kind dictates — operator-authored discussion as
    /// `OperatorPlanFeedback`, the harness seed as `HarnessPlanApproval`.
    fn into_input(self) -> (ReadOutcome, ModelInputOrigin) {
        let origin = match self.kind {
            PlanTurnKind::Feedback => ModelInputOrigin::OperatorPlanFeedback {
                parent: self.parent,
            },
            PlanTurnKind::Approval
            | PlanTurnKind::ShepherdReturn
            | PlanTurnKind::ShepherdFinished => ModelInputOrigin::HarnessPlanApproval {
                parent: self.parent,
                turn: match self.kind {
                    PlanTurnKind::ShepherdReturn => HarnessPlanTurn::PlannerReturn,
                    PlanTurnKind::ShepherdFinished => HarnessPlanTurn::RunFinished,
                    _ => HarnessPlanTurn::Implement,
                },
            },
        };
        (ReadOutcome::Line(self.text), origin)
    }
}

/// #2424: how the Plan clamp now governing this turn was reached, decided
/// from facts the loop already has at turn end. `Act` disposition means the
/// model called `enter_plan_mode` mid-turn (the clamp is local, layered on
/// top of a turn already validated for Act) — every other disposition means
/// the turn's OWN caveats were narrowed at turn start, either because the
/// operator explicitly set `/mode plan` or because intake inferred Plan on
/// its own (the originally observed bug case). Pure and total: every
/// `(PromptDisposition, OperatingMode)` pair maps to exactly one entry.
fn plan_entry_for_turn(
    turn_disposition: newt_core::agentic::PromptDisposition,
    active_operating_mode: OperatingMode,
) -> newt_core::agentic::PlanEntry {
    use newt_core::agentic::{PlanEntry, PromptDisposition};
    if turn_disposition == PromptDisposition::Act {
        PlanEntry::ModelDuringAct
    } else if active_operating_mode == OperatingMode::Plan {
        PlanEntry::OperatorSelected
    } else {
        PlanEntry::IntakeInferred
    }
}

/// #2424: whether the turn that just ended owes the operator an approval
/// question. Pure, so the guard is testable on its own.
///
/// The model-entered flag (`is_plan_mode`) is only ever set by
/// `enter_plan_mode`; an intake-inferred Plan turn or a `/mode plan` turn
/// never sets it — so keying on that flag alone silently skips the exact
/// case the design was written for. The turn's own disposition is the other
/// half. And a Plan turn that drafted nothing (it answered a question, say)
/// has no plan to approve, so it is not asked — unless the model explicitly
/// requested exit, in which case the clamp lift itself is what needs a human.
/// A Plan turn that set a multi-step plan in the harness ledger this turn
/// (`update_plan`, no `render_report`) drafted a plan the operator can read
/// just as well, so it is asked too; an Act turn's own first plan arrives
/// here as an exit request the executor raised on the model's behalf.
fn plan_approval_due(
    turn_disposition: newt_core::agentic::PromptDisposition,
    model_entered_plan: bool,
    exit_requested: bool,
    presented_draft: bool,
    set_plan_this_turn: bool,
) -> bool {
    let plan_turn =
        turn_disposition == newt_core::agentic::PromptDisposition::Plan || model_entered_plan;
    exit_requested || (plan_turn && (presented_draft || set_plan_this_turn))
}

/// A harness-owned clarification handoff. The live copy avoids repeated store
/// reads during a session; durable restore deterministically rebuilds it from
/// the immutable prompt-receipt lineage. Its content-free projection is also
/// recorded as a prompt-rooted artifact, while the next direct operator answer
/// becomes a receipt whose parent preserves this objective's lineage.
#[derive(Debug, Clone)]
struct PendingClarification {
    parent: Box<newt_core::TurnPromptContext>,
    intake: newt_core::agentic::PromptIntake,
}

/// The disposition each accepted turn was comprehended with, before any
/// operating-mode narrowing, keyed by its submitted prompt (#2332).
type RecordedDispositions =
    std::collections::HashMap<newt_core::PromptId, newt_core::agentic::PromptDisposition>;

/// Record an accepted turn's disposition so a later bare continuation of it
/// resumes that authority. A pending `Ask` is not an objective's authority and
/// is never recorded.
fn record_turn_disposition(
    recorded: &mut RecordedDispositions,
    context: &newt_core::TurnPromptContext,
    intake: &newt_core::agentic::PromptIntake,
) {
    if intake.disposition() != newt_core::agentic::PromptDisposition::Ask {
        recorded.insert(context.submitted_prompt().id(), intake.disposition());
    }
}

/// Said when the operator leaves a pending clarification without answering.
const LEFT_CLARIFICATION: &str =
    "left open: nothing was locked and the request was not run. Back to chat.";

/// Leave a pending clarification without answering it, and say so. `None`
/// when nothing was pending: an empty line at the chat prompt is nothing.
fn leave_pending_clarification(pending: &mut Option<PendingClarification>) -> Option<&'static str> {
    pending.take().map(|_| LEFT_CLARIFICATION)
}

/// A clarification as a surface with no dialog prints it: the question, the
/// answers on offer, and how to answer or leave.
fn plain_clarification(batch: &str, options: &[String]) -> String {
    let mut text = batch.to_string();
    for option in options {
        text.push_str(&format!("\n  - {option}"));
    }
    text.push_str(
        "\n(answer with `1: …`; `/discuss` or an empty line leaves it open and returns to chat.)",
    );
    text
}

/// Decide whether an operator line that starts with `/` should be routed to
/// a pending clarification batch instead of the slash registry (#2515).
///
/// The batch's own text advertises `/discuss` as its way out, and the parser (`newt_core::agentic::discussion_request`,
/// checked inside `resolve_with_operator_answer`) already understands it —
/// including bare `/discuss` with no trailing text. The bug was that the
/// chat loop sent every `/`-prefixed line to the slash registry BEFORE that
/// parser ever saw it, so `discuss` (unregistered there) read as an unknown
/// command. Only `/discuss` (and its `/chat` alias) diverts, and only while a
/// batch is pending: every other `/word` — `/help`, `/new`, `/exit` — keeps
/// going to the registry even with a batch pending, matching what the batch
/// text promises.
fn line_answers_pending_clarification(task: &str, has_pending: bool) -> bool {
    has_pending && newt_core::agentic::discussion_request(task).is_some()
}

/// A submitted line as the session reads it: `\`-continued lines rejoined into
/// real newlines (a no-op for single-line input) and surrounding whitespace
/// trimmed. The cockpit reads a line it hands over through this too, so it sees
/// the same `/command` the session will run (#3056).
pub(crate) fn operator_task(line: &str) -> String {
    line.replace("\\\n", "\n").trim().to_string()
}

/// Whether the session reads `task` as a command (`/…` or a `!cmd` bang). A
/// command is the session's to run and never text for a model.
#[cfg(all(unix, feature = "rich-tui"))]
pub(crate) fn is_command(task: &str) -> bool {
    task.starts_with('/') || crate::bang_command(task).is_some()
}

/// Comprehend an accepted prompt. A direct answer to a pending clarification
/// is resolved against that manifest, not reclassified in isolation.
///
/// A bare continuation ("continue", "retry") resumes its objective including
/// that objective's disposition (#2332), so a one-word nudge can neither widen
/// nor narrow the task. The value is the one RECORDED when the resumed turn was
/// accepted, never a re-read of its text: a lexicon edit mid-session must not
/// change the authority of an accepted task, a chained "continue" is its own
/// active prompt, and re-reading a clarified objective would re-ask its locked
/// decisions. Only a turn with no record (none arises within a session) is
/// re-read from its active text. Widening stays explicit: a substantive prompt
/// is classified on its own words and clears the link.
fn intake_for_accepted_prompt(
    origin: &ModelInputOrigin,
    task: &str,
    pending: Option<&PendingClarification>,
    recorded: &RecordedDispositions,
    lexicon: &newt_core::agentic::DispositionLexicon,
) -> newt_core::agentic::PromptIntake {
    use newt_core::agentic::PromptIntake;
    match (origin, pending) {
        (ModelInputOrigin::OperatorPlanFeedback { .. }, _) => {
            PromptIntake::plan_feedback_with(task, lexicon)
        }
        (ModelInputOrigin::OperatorContinuation { .. }, Some(pending)) => {
            pending.intake.resolve_with_operator_answer(task)
        }
        (ModelInputOrigin::OperatorContinuation { parent }, None) => {
            match recorded.get(&parent.submitted_prompt().id()) {
                Some(&disposition) => PromptIntake::resume_with(task, disposition, lexicon),
                None => {
                    let objective = parent.active().model_text_utf8().unwrap_or(task);
                    PromptIntake::analyze_with(objective, lexicon)
                }
            }
        }
        // #2424: the approved-plan implementation turn is Act by the
        // operator's own decision; see `plan_approval_intake`.
        // #3370: a shepherd return is the planner's turn, never an
        // implementing one: Plan disposition, whatever the text resembles.
        (
            ModelInputOrigin::HarnessPlanApproval {
                turn: HarnessPlanTurn::PlannerReturn,
                ..
            },
            _,
        ) => {
            // The text is the harness's own account of a run. It is not the
            // operator's ask, so it is not read for decisions to lock: its
            // "revise the plan or tell the operator" was once shown to the
            // operator as a clarification question. A bare continuation of
            // the approved objective is what this turn is.
            PromptIntake::resume_with(
                "continue",
                newt_core::agentic::PromptDisposition::Plan,
                lexicon,
            )
        }
        (ModelInputOrigin::HarnessPlanApproval { .. }, _) => plan_approval_intake(task, lexicon),
        _ => PromptIntake::analyze_with(task, lexicon),
    }
}

/// Comprehend an accepted prompt, record its disposition, then apply the
/// explicitly selected authority mode — in that order (#2332). The record
/// holds what the prompt asked for. `mode_for` returns the working style and
/// the authority mode separately: inferred style never narrows accepted work,
/// while an operator mode or an active model Plan phase still does.
fn comprehend_accepted_prompt(
    origin: &ModelInputOrigin,
    task: &str,
    pending: Option<&PendingClarification>,
    context: Option<&newt_core::TurnPromptContext>,
    recorded: &mut RecordedDispositions,
    lexicon: &newt_core::agentic::DispositionLexicon,
    mode_for: impl FnOnce(&newt_core::agentic::PromptIntake) -> (OperatingMode, OperatingMode),
) -> (newt_core::agentic::PromptIntake, OperatingMode) {
    let mut intake = intake_for_accepted_prompt(origin, task, pending, recorded, lexicon);
    if let Some(context) = context {
        record_turn_disposition(recorded, context, &intake);
    }
    let (mode, authority_mode) = mode_for(&intake);
    apply_operating_mode_to_intake(authority_mode, &mut intake);
    (intake, mode)
}

/// #2881: a Plan clamp carried over from an earlier turn (plan-before-act or
/// `enter_plan_mode`, never approved) narrows this prompt too. The operator set
/// no mode, so the card must say a plan awaits approval, not that a session
/// mode the operator chose did the narrowing. An operator `/mode plan` keeps
/// the session-policy attribution.
fn attribute_carried_plan_clamp(
    intake: &mut newt_core::agentic::PromptIntake,
    configured: OperatingMode,
    plan_mode_active: bool,
) {
    // The operator chose a Plan clamp only via `/mode plan`; any other
    // configured mode under an active clamp means the model armed it.
    if plan_mode_active && configured != OperatingMode::Plan {
        intake.attribute_narrowing_to_pending_plan();
    }
}

/// #3384: a planner whose approved plan members will carry out (or be offered)
/// is told so on its card. The session must have a member host, and both
/// seats must be able to start on their routes: the same test the approval
/// question applies before it offers members.
fn announce_plan_handoff(
    intake: &mut newt_core::agentic::PromptIntake,
    host: Option<&crate::ShepherdHost>,
    cfg: &newt_core::ResolvedConfig,
    choice: &crate::BackendChoice,
) {
    intake.announce_plan_handoff(
        host.is_some()
            && newt_core::config::shepherd_setting(cfg).hands_plans_to_members()
            && crate::shepherd_run::seated_on(cfg, choice).is_ok(),
    );
}

/// What a clarification-reply classifier read a non-explicit reply as
/// selecting — offered, never applied. See [`classify_clarification_reply`].
struct ClassifiedProposal {
    /// Displayed ordinal (1-based), matching what the batch showed.
    ordinal: usize,
    summary: String,
}

/// What the spinner says while the harness asks the model whether a flagged
/// sentence needs the operator at all.
const SIDE_CALL_CHECKING: &str = "checking whether this needs your input…";
/// What it says while the harness asks the model which decision an answer
/// without an ordinal was about.
const SIDE_CALL_READING: &str = "reading your answer…";

/// Run a side call the harness makes outside the model's turn (#3546).
///
/// These calls stream nothing, so without this the surface is blank for as long
/// as the backend takes and the session reads as hung. The spinner holds the
/// in-progress row for exactly the call (it ticks on its own thread, so a
/// blocking call cannot freeze it) and lifecycle observers are told a request
/// is in flight.
fn with_side_call_activity<T>(
    caps: newt_core::tty::LineCaps,
    label: &str,
    color: bool,
    call: impl FnOnce() -> T,
) -> T {
    newt_core::lifecycle::emit(newt_core::lifecycle::LifecycleEvent::Thinking);
    let _spinner =
        newt_core::tty::Spinner::start_with_caps(caps, label, newt_core::tty::Sink::Stdout, color);
    call()
}

/// Ask a bounded, tool-less side call to read a clarification reply that
/// carried no explicit ordinal against the pending batch, and return what it
/// proposed, if anything (#2517, "confirm-then-lock").
///
/// This only classifies. Committing the proposal onto the intake is
/// [`newt_core::agentic::PromptIntake::propose_answer`]'s job, and LOCKING it
/// is the operator's, via their own next explicit confirmation inside
/// [`newt_core::agentic::PromptIntake::resolve_with_operator_answer`] — never
/// this call's output directly. A malformed, empty, or failed response is
/// "no proposal": fail-closed, the same posture every other classifier in
/// this harness takes (see the `#1749` adjudicator above this call site).
///
/// `call` is injected so this is unit-testable without a live backend;
/// production passes the adjudicator's side call.
fn classify_clarification_reply(
    intake: &newt_core::agentic::PromptIntake,
    reply: &str,
    call: impl FnOnce(String) -> anyhow::Result<String>,
) -> Option<ClassifiedProposal> {
    let batch = intake.clarification_batch();
    let prompt = format!(
        "The operator was asked to lock one of these pending decisions by \
         replying with an explicit ordinal (e.g. `1: ...`). Their reply did \
         not include one. Decide, ONLY if unambiguous, which single pending \
         item they most likely meant — do not guess if it could be more than \
         one, and do not use any tools.\n\n\
         Pending batch:\n{batch}\n\n\
         Operator's reply: {reply}\n\n\
         Respond with EXACTLY two lines and nothing else:\n\
         PROPOSAL: <ordinal number, or `none` if it is not clearly one item>\n\
         SUMMARY: <a short restatement of that item, or leave blank if none>"
    );
    let response = call(prompt).ok()?;
    let mut ordinal = None;
    let mut summary = String::new();
    for line in response.lines() {
        let line = line.trim();
        if let Some(rest) = line
            .strip_prefix("PROPOSAL:")
            .or_else(|| line.strip_prefix("proposal:"))
        {
            let rest = rest.trim();
            if !rest.eq_ignore_ascii_case("none") {
                ordinal = rest.parse::<usize>().ok();
            }
        } else if let Some(rest) = line
            .strip_prefix("SUMMARY:")
            .or_else(|| line.strip_prefix("summary:"))
        {
            summary = rest.trim().to_string();
        }
    }
    let ordinal = ordinal?;
    if summary.is_empty() {
        summary = format!("option {ordinal}");
    }
    Some(ClassifiedProposal { ordinal, summary })
}

#[cfg(test)]
#[path = "chat_tests/clarification_classifier.rs"]
mod clarification_classifier_tests;

/// Rebuild an outstanding clarification from its durable operator-receipt
/// lineage. A prompt that reached model work cannot be pending: `Ask` exits
/// before inference, so every descendant while it remains pending must be an
/// explicit operator continuation. The bounded walk refuses malformed
/// ancestry instead of treating a resumed answer as a new action objective.
fn rehydrate_pending_clarification(
    store: &newt_core::ConversationStore,
    conversation_id: &str,
    parent: &newt_core::TurnPromptContext,
) -> anyhow::Result<Option<PendingClarification>> {
    const MAX_LINEAGE_DEPTH: usize = 256;

    let submitted = parent.submitted_prompt().receipt();
    // The objective may be an operator prompt or a flock task; either can
    // end in Ask. A reply to it can only be the operator's.
    if !matches!(
        submitted.origin(),
        newt_core::PromptOrigin::Operator | newt_core::PromptOrigin::Flock
    ) {
        return Ok(None);
    }

    let chain = store.prompt_chain(conversation_id)?;
    let by_id = chain
        .iter()
        .map(|receipt| (receipt.id(), receipt))
        .collect::<std::collections::BTreeMap<_, _>>();
    let mut lineage = Vec::new();
    let mut cursor = by_id
        .get(&submitted.id())
        .copied()
        .ok_or_else(|| anyhow::anyhow!("restored prompt is absent from its conversation"))?;

    for _ in 0..=MAX_LINEAGE_DEPTH {
        lineage.push(cursor);
        if cursor.id() == cursor.root_prompt_id() {
            break;
        }
        let parent_id = cursor.parent_prompt_id().ok_or_else(|| {
            anyhow::anyhow!("non-root clarification receipt lacks a semantic parent")
        })?;
        cursor = by_id.get(&parent_id).copied().ok_or_else(|| {
            anyhow::anyhow!("clarification parent is absent from its conversation")
        })?;
    }

    if lineage
        .last()
        .is_none_or(|receipt| receipt.id() != receipt.root_prompt_id())
    {
        anyhow::bail!("clarification receipt lineage exceeds its bounded depth");
    }
    lineage.reverse();

    let root = lineage
        .first()
        .copied()
        .ok_or_else(|| anyhow::anyhow!("clarification receipt lineage is empty"))?;
    if !matches!(
        root.origin(),
        newt_core::PromptOrigin::Operator | newt_core::PromptOrigin::Flock
    ) {
        anyhow::bail!("clarification objective root is not an operator or flock prompt");
    }
    let root_text = root
        .model_text_utf8()
        .map_err(|_| anyhow::anyhow!("clarification objective root is not UTF-8"))?;
    let mut intake = newt_core::agentic::PromptIntake::analyze(root_text);
    if intake.disposition() != newt_core::agentic::PromptDisposition::Ask {
        return Ok(None);
    }

    for answer in lineage.into_iter().skip(1) {
        // A harness retry proves this objective left the Ask terminal path;
        // never replay arbitrary model text as a decision answer.
        if answer.origin() != newt_core::PromptOrigin::Operator {
            return Ok(None);
        }
        let answer_text = answer
            .model_text_utf8()
            .map_err(|_| anyhow::anyhow!("clarification answer is not UTF-8"))?;
        intake = intake.resolve_with_operator_answer(answer_text);
        if intake.disposition() != newt_core::agentic::PromptDisposition::Ask {
            return Ok(None);
        }
    }

    Ok(Some(PendingClarification {
        parent: Box::new(parent.clone()),
        intake,
    }))
}

fn restored_clarification_notice(pending: &PendingClarification) -> String {
    format!(
        "Restored pending prompt clarification:\n{}",
        pending.intake.clarification_batch()
    )
}

/// Render `/transcript` for the surface this session actually runs (#1670).
///
/// The RICH arm — the alt-screen pager — is **compile-gated**, so a lean build
/// contains no pager code at all and this collapses to the plain printed
/// spine. That is stronger than the runtime `surface_is_rich` check alone:
/// `ratatui`/`crossterm` are non-optional deps, so without the `cfg` the lean
/// binary would carry an alt-screen surface it can never legitimately enter
/// (`plain_scroller_tui.md`: the lean path has no scroll regions, ever).
fn render_transcript(
    record: &newt_core::ConversationRecord,
    surface_is_rich: bool,
    color: bool,
    verbose: bool,
    surface: &mut dyn InputSurface,
    terminal_owns_turn: bool,
) {
    #[cfg(feature = "rich-tui")]
    if surface_is_rich {
        let mut pager = crate::transcript_pager::PagerState::new(&record.title, &record.turns);
        if let Err(e) = crate::transcript_pager::run_pager(&mut pager, surface, terminal_owns_turn)
        {
            print_newt(&format!("transcript pager error: {e}"), color, verbose);
        }
        return;
    }
    // Lean (and the rich build's non-rich surface): the plain spine into
    // scrollback — searchable, copy-pasteable, no terminal takeover.
    let _ = (surface_is_rich, surface, terminal_owns_turn);
    print_newt(&conversation_show_message(record), color, verbose);
}

/// Mint the prompt receipt that must exist before inference or tool work.
///
/// Persistent sessions fail closed when the durable transaction fails. An
/// ephemeral session mints the same typed receipt/context in memory, without
/// constructing or touching a [`ConversationStore`](newt_core::ConversationStore).
#[derive(Clone, Copy)]
struct PromptIngress<'a> {
    durable: Option<&'a newt_core::ConversationStore>,
    ephemeral: &'a newt_core::agentic::SessionPromptStore,
}

fn begin_model_prompt(
    ingress: PromptIngress<'_>,
    conversation_id: &str,
    title: &str,
    persona: Option<&str>,
    raw: &[u8],
    model: &[u8],
    origin: &ModelInputOrigin,
) -> anyhow::Result<newt_core::TurnPromptContext> {
    match (ingress.durable, origin) {
        (Some(store), ModelInputOrigin::Operator) => store.begin_prompt(
            conversation_id,
            title,
            persona,
            newt_core::NewPrompt::operator(raw.to_vec(), model.to_vec()),
        ),
        (
            Some(store),
            ModelInputOrigin::OperatorContinuation { parent }
            | ModelInputOrigin::OperatorPlanFeedback { parent },
        ) => store.begin_prompt(
            conversation_id,
            title,
            persona,
            newt_core::NewPrompt::operator_continuation(
                raw.to_vec(),
                model.to_vec(),
                parent.submitted_prompt().id(),
            ),
        ),
        (Some(store), ModelInputOrigin::HarnessRetry { parent }) => store.begin_prompt(
            conversation_id,
            title,
            persona,
            newt_core::NewPrompt::harness_retry(
                raw.to_vec(),
                model.to_vec(),
                parent.submitted_prompt().id(),
            ),
        ),
        (None, ModelInputOrigin::Operator) => ingress.ephemeral.begin_prompt(
            conversation_id,
            newt_core::NewPrompt::operator(raw.to_vec(), model.to_vec()),
        ),
        (
            None,
            ModelInputOrigin::OperatorContinuation { parent }
            | ModelInputOrigin::OperatorPlanFeedback { parent },
        ) => ingress.ephemeral.begin_prompt(
            conversation_id,
            newt_core::NewPrompt::operator_continuation(
                raw.to_vec(),
                model.to_vec(),
                parent.submitted_prompt().id(),
            ),
        ),
        (None, ModelInputOrigin::HarnessRetry { parent }) => ingress.ephemeral.begin_prompt(
            conversation_id,
            newt_core::NewPrompt::harness_retry(
                raw.to_vec(),
                model.to_vec(),
                parent.submitted_prompt().id(),
            ),
        ),
        // #2424: the seeded implementation turn is persisted under the
        // existing `harness_retry` origin ON PURPOSE — same provenance class
        // (harness-generated, descended from the operator's plan prompt,
        // never the active operator prompt), and a first-class new origin
        // would trip the prompt_receipts CHECK on every existing db, the
        // same constraint the web-injected arms below record.
        (Some(store), ModelInputOrigin::HarnessPlanApproval { parent, .. }) => store.begin_prompt(
            conversation_id,
            title,
            persona,
            newt_core::NewPrompt::harness_retry(
                raw.to_vec(),
                model.to_vec(),
                parent.submitted_prompt().id(),
            ),
        ),
        (None, ModelInputOrigin::HarnessPlanApproval { parent, .. }) => {
            ingress.ephemeral.begin_prompt(
                conversation_id,
                newt_core::NewPrompt::harness_retry(
                    raw.to_vec(),
                    model.to_vec(),
                    parent.submitted_prompt().id(),
                ),
            )
        }
        // A3/W6: a web-injected turn is minted by the RUNNING session (D2). The
        // durable receipt is written as `operator` on purpose — a first-class
        // `origin='web_injected'` would trip the prompt_receipts CHECK on every
        // existing db; the auditable "entered via web" proof is recorded
        // additively via `link_inbox_delivery` at the call site instead.
        (Some(store), ModelInputOrigin::WebInjected { .. }) => store.begin_prompt(
            conversation_id,
            title,
            persona,
            newt_core::NewPrompt::operator(raw.to_vec(), model.to_vec()),
        ),
        (None, ModelInputOrigin::WebInjected { .. }) => ingress.ephemeral.begin_prompt(
            conversation_id,
            newt_core::NewPrompt::operator(raw.to_vec(), model.to_vec()),
        ),
        // The row is delivered in the transaction that mints the receipt, so
        // a crash between dequeue and receipt cannot lose or double a task.
        (Some(store), ModelInputOrigin::FlockTask { task }) => {
            store.accept_flock_task(conversation_id, title, persona, task)
        }
        (None, ModelInputOrigin::FlockTask { .. }) => {
            anyhow::bail!("a flock task needs a persistent conversation")
        }
    }
}

/// Build the prompt-artifact ledger for an explicitly ephemeral session.
///
/// Persistent conversations use a [`StoreArtifactStore`] adapter per turn;
/// keeping that adapter out of this session slot makes the no-SQLite guarantee
/// of `--ephemeral` explicit. Calling this again after a conversation rotation
/// drops the prior in-memory ledger and creates a fresh conversation fence.
fn session_artifact_store(
    ephemeral_session: bool,
    conversation_id: &str,
) -> anyhow::Result<Option<newt_core::agentic::SessionArtifactStore>> {
    ephemeral_session
        .then(|| newt_core::agentic::SessionArtifactStore::new(conversation_id))
        .transpose()
}

/// Read-only repository identity observed at one edge of an inference turn.
///
/// This is evidence of a transition, never an attribution: the embedded git
/// tool, a shell command, or another process could all have moved HEAD. The
/// observation uses the turn's effective authority and does no worktree scan.
fn git_head_snapshot(
    tool: Option<&newt_git::LocalGitTool>,
    caveats: &newt_core::Caveats,
) -> Option<newt_git::HeadSnapshot> {
    let tool = tool?;
    let root = tool.root.to_string_lossy().into_owned();
    if !newt_policy::ScopeExt::permits(&caveats.fs_read, &root) {
        return None;
    }
    let git_caveats = newt_core::git_caveats::GitCaveats::from_session(caveats);
    tool.head_snapshot(&git_caveats, caveats).ok()
}

/// Text that may be labelled as the active task in derived memory artifacts.
/// A harness retry is a submitted attempt, not new operator authority, so
/// summaries must remain anchored to the validated operator receipt.
fn active_operator_task<'a>(
    context: Option<&'a newt_core::TurnPromptContext>,
    submitted_task: &'a str,
) -> &'a str {
    context
        .and_then(|context| context.active_operator_prompt().model_text_utf8().ok())
        .unwrap_or(submitted_task)
}

/// Whether the turn-level tuning ratchet ([`newt_core::CapabilityEntry::
/// record_success`], via `probe::save_cache`) should run for this turn
/// (#1967).
///
/// `turn_saw_accepted` alone (ANY round in the turn was quality-gated
/// Accepted) is not enough: `input_tokens` is the turn's max prompt size
/// across every round (Step 18.1), which can be a DIFFERENT, later,
/// truncation-suspect round's number even when the round that was accepted
/// was small and legitimate. Gates on the SAME predicate
/// (`newt_core::agentic::is_truncation_suspect`) the per-round ratchet
/// already gates on via `emit_accepted` — one rule, not two copies, so a
/// future writer cannot reintroduce this defect by re-deriving its own
/// suspect threshold. A suspect turn-max is window evidence of nothing and
/// skips the WHOLE turn's ratchet; the per-round path already captured
/// whichever earlier round in the same turn genuinely was safe evidence.
fn turn_tuning_ratchet_is_trustworthy(
    turn_saw_accepted: bool,
    input_tokens: u32,
    num_ctx: Option<u32>,
) -> bool {
    turn_saw_accepted && !newt_core::agentic::is_truncation_suspect(input_tokens, num_ctx)
}

/// #1967 regression: the turn-level tuning ratchet must honor the same
/// truncation-suspect exclusion the per-round ratchet already has, so a
/// suspect turn-max input can never promote confidence — and, on its
/// anti-vacuous twin, a genuinely clean accepted round must still ratchet
/// normally (the fix must not turn the gate into a permanent no-op).
#[cfg(test)]
#[path = "chat_tests/turn_tuning_ratchet.rs"]
mod turn_tuning_ratchet_tests;

#[cfg(test)]
#[path = "chat_tests/plan_approval.rs"]
mod plan_approval_tests;

#[cfg(test)]
#[path = "chat_tests/shepherd_approval.rs"]
mod shepherd_approval_tests;

/// #2524 item 7: the shared trait default `read_line`/`present_clarification`
/// reproduces today's byte-for-byte, tested against a fake `InputSurface`
/// that never overrides it.
#[cfg(test)]
#[path = "chat_tests/present_clarification.rs"]
mod present_clarification_tests;

/// #1963: persist a turn that did NOT reach a normal completion — cancelled
/// by the operator (Esc/Ctrl-C) or ended in a backend/loop error — through
/// exactly the same durable path [`save_turn_if_persistent`]'s Ok-arm caller
/// uses for a completed one. Before this existed, `save_turn_if_persistent`
/// had exactly one call site, gated on the turn's response being `Ok`, so
/// any other exit — and everything the loop had already done before it —
/// left no `turns` row, no `turn_outcome` artifact, and no memory sync: a
/// 79-minute, ~280-round, 84-file-change run left nothing for resume context
/// or forensics to find, because it never reached that one call.
///
/// `turn_tool_events` and `turn_phantom_reaches` are the caller's real,
/// already-accumulated ledgers — populated by `&mut` reference during the
/// call regardless of how it ends, never re-derived here. `usage` and
/// `reply` are likewise whatever the caller could actually recover (often
/// real: every interrupt checkpoint in the four wire loops returns `Ok`
/// with its accumulated usage, never a fabricated `Err`, because
/// cancellation is a controlled stop, not a failure) — `None`/`""` when
/// nothing was recoverable, never a manufactured zero (a persisted turn
/// with fake usage would poison the tuner, #1967).
#[allow(clippy::too_many_arguments)]
fn persist_incomplete_turn(
    conversation_store: Option<&newt_core::ConversationStore>,
    active_conversation_id: &str,
    active_persona: Option<&Persona>,
    task: &str,
    reply: &str,
    turn_tool_events: &[newt_core::ToolEvent],
    turn_phantom_reaches: &[newt_core::PhantomReach],
    usage: Option<newt_core::TokenUsage>,
    attempts: newt_core::attempts::UsageTotals,
    hallucinations: u32,
    end_reason: newt_core::TurnEndReason,
    elapsed: std::time::Duration,
    inf_model: &str,
    inf_kind: newt_core::BackendKind,
    inf_url: &str,
    pricing: &newt_core::PricingConfig,
    memory: &mut newt_core::MemoryManager,
    scratchpad_store: &newt_core::SessionScratchpadStore,
    step_ledger: &newt_core::SessionStepLedger,
    artifact_sink: Option<&dyn newt_core::agentic::PromptArtifactSink>,
    active_prompt_context: Option<&newt_core::TurnPromptContext>,
    artifact_source: Option<&dyn newt_core::agentic::ArtifactSource>,
    // The cap this turn ran under, with its derivation (#1965). An interrupted
    // or errored turn needs it MOST: the escalated run that reached round 320
    // left no turn row at all, so the only turns whose cap was ever
    // recoverable were the ones that finished under it.
    tool_round_limit: Option<newt_core::tenacity::ToolRoundLimit>,
    rt: &tokio::runtime::Handle,
    color: bool,
    verbose: bool,
) {
    let metrics = newt_core::TurnMetrics {
        elapsed_ms: elapsed.as_millis() as u64,
        usage,
        attempts: Some(attempts),
        cost_usd: pricing.estimate_attempts_cost(
            inf_model,
            newt_core::owned_hosts::inference_is_local(
                inf_kind == newt_core::BackendKind::Embedded,
                Some(inf_url),
            ),
            &attempts,
        ),
        model_id: inf_model.to_string(),
        endpoint: inf_url.to_string(),
        hallucinations,
        end_reason: Some(end_reason),
    };
    let memory_task = active_operator_task(active_prompt_context, task);
    tokio::task::block_in_place(|| {
        rt.block_on(memory.sync_all_with_active_task(task, reply, &metrics, memory_task));
    });
    let scratchpad_snapshot = {
        use newt_core::ScratchpadStore;
        scratchpad_store.entries()
    };
    let plan_snapshot = {
        use newt_core::StepLedger;
        step_ledger.snapshot()
    };
    let compaction_record = memory.take_compaction_record();
    let compaction_artifact_summary = compaction_record.clone();
    let conversation_save = save_turn_if_persistent(
        conversation_store,
        active_conversation_id,
        active_persona,
        task,
        reply,
        turn_tool_events,
        turn_phantom_reaches,
        usage,
        compaction_record,
        &scratchpad_snapshot,
        &plan_snapshot,
    );
    match conversation_save {
        Ok(save_state) => {
            if let TurnSaveState::DurableWithAncillaryWarning(error) = save_state {
                print_newt(
                    &format!("warning: conversation ancillary save failed: {error}"),
                    color,
                    verbose,
                );
            }
            if let (Some(sink), Some(turn)) = (artifact_sink, active_prompt_context) {
                let context =
                    newt_core::agentic::ArtifactReadContext::from_turn(turn, artifact_source);
                if let Err(e) = newt_core::agentic::record_turn_outcome(
                    sink,
                    context,
                    reply,
                    metrics.usage,
                    metrics.end_reason,
                    metrics.elapsed_ms,
                    tool_round_limit,
                ) {
                    print_newt(
                        &format!("warning: could not record turn outcome artifact: {e}"),
                        color,
                        verbose,
                    );
                }
            }
            if let (Some(summary), Some(sink), Some(turn)) = (
                compaction_artifact_summary.as_deref(),
                artifact_sink,
                active_prompt_context,
            ) {
                let context =
                    newt_core::agentic::ArtifactReadContext::from_turn(turn, artifact_source);
                if let Err(e) =
                    newt_core::agentic::record_memory_compaction_checkpoint(sink, context, summary)
                {
                    print_newt(
                        &format!("warning: could not record compaction checkpoint artifact: {e}"),
                        color,
                        verbose,
                    );
                }
            }
        }
        Err(e) => print_newt(
            &format!("warning: conversation save failed: {e}"),
            color,
            verbose,
        ),
    }
}

/// The rows a job asks the surface to draw. Only a name in `{:?}`.
#[derive(Clone)]
pub(crate) struct DockSource(
    std::sync::Arc<dyn Fn() -> Vec<crate::agent_list::ListLine> + Send + Sync>,
);

impl std::fmt::Debug for DockSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DockSource")
    }
}

/// Cloneable liveness state for work owned by the harness but rendered by an
/// [`InputSurface`]. Workers only flip the state; the active surface remains
/// the sole terminal writer.
#[cfg_attr(not(feature = "rich-tui"), allow(dead_code))]
#[derive(Clone, Debug)]
pub(crate) struct BackgroundJob {
    dock: Option<DockSource>,
    last_poll: Option<std::sync::Arc<std::sync::Mutex<std::time::Instant>>>,
    label: std::sync::Arc<str>,
    running: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

#[cfg_attr(not(feature = "rich-tui"), allow(dead_code))]
impl BackgroundJob {
    pub(crate) fn start(label: impl Into<String>) -> Self {
        Self {
            dock: None,
            last_poll: None,
            label: std::sync::Arc::from(label.into()),
            running: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)),
        }
    }

    /// Rows the RichTUI draws under the prompt while the job runs, read fresh
    /// each frame so a pulse is a fact about now and not about the last event.
    pub(crate) fn with_dock(
        mut self,
        rows: impl Fn() -> Vec<crate::agent_list::ListLine> + Send + Sync + 'static,
    ) -> Self {
        self.dock = Some(DockSource(std::sync::Arc::new(rows)));
        self
    }

    pub(crate) fn dock_lines(&self) -> Vec<crate::agent_list::ListLine> {
        self.dock
            .as_ref()
            .filter(|_| self.is_running())
            .map_or_else(Vec::new, |rows| (rows.0)())
    }

    pub(crate) fn polling(label: String) -> Self {
        Self {
            last_poll: Some(std::sync::Arc::new(std::sync::Mutex::new(
                std::time::Instant::now(),
            ))),
            ..Self::start(label)
        }
    }

    pub(crate) fn sampled(&self) {
        if let Some(last) = &self.last_poll {
            *last.lock().unwrap_or_else(|e| e.into_inner()) = std::time::Instant::now();
        }
    }

    pub(crate) fn shows_activity_row(&self) -> bool {
        self.last_poll.is_none() && self.is_running()
    }

    pub(crate) fn poll_marker(&self) -> Option<String> {
        let last = self
            .last_poll
            .as_ref()?
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        self.is_running().then(|| {
            let pulse = if last.elapsed() < std::time::Duration::from_secs(1) {
                "*"
            } else {
                "·"
            };
            format!("[{pulse} {}] ", self.label)
        })
    }

    pub(crate) fn label(&self) -> &str {
        &self.label
    }

    pub(crate) fn is_running(&self) -> bool {
        self.running.load(std::sync::atomic::Ordering::Acquire)
    }

    pub(crate) fn finish(&self) {
        self.running
            .store(false, std::sync::atomic::Ordering::Release);
    }

    fn completion_guard(&self) -> BackgroundJobCompletion {
        BackgroundJobCompletion(self.clone())
    }
}

/// Marks a background job complete on success, cancellation, or unwind.
struct BackgroundJobCompletion(BackgroundJob);

impl Drop for BackgroundJobCompletion {
    fn drop(&mut self) {
        self.0.finish();
    }
}

/// The severable input boundary between the chat loop and the editor widget.
///
/// `run_chat` drives the conversation through this trait so the *input widget*
/// can change without the surrounding dispatch (bang-escape, slash commands,
/// chat, history) changing with it. Impls:
/// - [`lean_input::LeanSurface`] — the hand-rolled crossterm lean box. Used for
///   the non-TTY/piped path, the headless/wyvern tier, and any non-`rich-tui`
///   build. Always available.
/// - [`rich_input::RichSurface`] — a ratatui inline **rich** surface: TTY
///   multi-line input + status row, behind the `rich-tui` cargo feature
///   (issue #416).
pub(crate) trait InputSurface {
    /// Read one turn, given the per-turn `prompt` (built fresh by the caller so
    /// the rich default's timestamp is current). Returns a [`ReadOutcome`];
    /// only an *unexpected* editor error propagates as `Err`.
    fn read_line(&mut self, prompt: &str) -> anyhow::Result<ReadOutcome>;
    /// Present a pending clarification and read the operator's answer
    /// (#2524 item 7): `batch` is the question, `options` the answers on
    /// offer with it.
    ///
    /// `prompt` is the SAME per-turn prompt string `read_line` would have
    /// received. `color`/`verbose` mirror `print_newt`'s own parameters,
    /// since the default body below is exactly that call.
    ///
    /// Defaulted rather than required: every surface except RichTUI wants
    /// the SAME body — print the question, then read a line — and a
    /// per-surface copy of that pair is exactly the sprawl `AGENTS.md`'s
    /// reuse discipline warns about. RichTUI is the one override, drawing a
    /// list to pick from inside `modal::frame` chrome
    /// (`clarification_modal::present`).
    fn present_clarification(
        &mut self,
        batch: &str,
        options: &[String],
        prompt: &str,
        color: bool,
        verbose: bool,
    ) -> anyhow::Result<ReadOutcome> {
        print_newt(&plain_clarification(batch, options), color, verbose);
        self.read_line(prompt)
    }
    /// Record a submitted entry in history.
    /// Hand the surface the flock intake's doorbell. A surface that can wake
    /// an idle read returns [`ReadOutcome::Wake`] when it rings and nothing is
    /// typed; the default ignores it, so such a surface sees a queued task at
    /// the next turn boundary or keypress instead. The rich surface wakes.
    #[allow(dead_code)] // called by the launcher once it composes the intake
    fn set_waker(&mut self, _wake: crate::flock_intake::Wake) {}
    fn add_history(&mut self, entry: &str);
    /// Persist history to disk (no-op when there is no history path).
    fn save_history(&mut self);
    /// Rebuild the editor from fresh config — used after a `/vi` · `/emacs`
    /// edit-mode switch so the next read reflects the new mode.
    fn reload(&mut self) -> anyhow::Result<()>;
    /// Update the runtime context (active model + endpoint + the context-budget
    /// gauge `(used, budget)` + the session name, #1671) shown in the rich
    /// status header (issues #527 / #559). Called once per turn before
    /// `read_line` so a `/model` switch, the latest fill, and a `/rename` are
    /// all reflected. Default no-op: only the rich surface renders it; the
    /// lean surface carries model in the prompt string (or not).
    fn set_runtime_context(&mut self, _view: crate::session_view::SessionView) {}
    /// Replace the harness-owned jobs whose live state the input surface may
    /// render. Default no-op keeps lean/headless output free of ephemeral UI.
    fn set_background_jobs(&mut self, _jobs: Vec<BackgroundJob>) {}
    /// #3334. Inspect the current members and relay operator controls.
    #[cfg(all(unix, feature = "rich-tui"))]
    fn set_agents(&mut self, _members: crate::session_view::SessionMembers) {}
    /// #3569. Only a durable member the operator selected receives text.
    #[cfg(all(unix, feature = "rich-tui"))]
    fn set_flock(&mut self, _inbox: std::sync::Arc<dyn crate::session_view::MemberInbox>) {}
    /// #3772: the session's steering inbox. Default no-op: only a surface
    /// that reads the keyboard while a turn runs has anything to offer it.
    fn set_steering(&mut self, _inbox: std::sync::Arc<newt_core::agentic::SessionSteeringInbox>) {}
    /// #2932: the operator's tool-profile label for the footer (`pi`,
    /// `read-only`, `3 tools`), or `None` when the model sees every tool and
    /// there is nothing to show. Sent at each loop head beside
    /// `set_runtime_context`, and again right after `/settings tools` changes
    /// it. Default no-op: the lean prompt carries it as `$TOOLS` instead.
    fn set_tool_policy(&mut self, _label: Option<String>) {}
    /// #1669 PR-B: the open tabs, projected for the bottom bar. Sent once per
    /// loop head beside `set_runtime_context`, so a `/rename`, a `/tab close`
    /// or a newly degraded pin is reflected on the next prompt.
    ///
    /// Default no-op: only the rich surface has a bar, and lean expresses the
    /// same capability as scrolled lines via `/tab`.
    ///
    /// NOTE for anyone adding the next method here: since #1718 a default body
    /// is no longer only "lean does not render this". The session reaches the
    /// terminal through `RemoteSurface`, so a method that proxy does not
    /// forward silently resolves to this default and the feature is dead while
    /// still compiling. `session_worker::tests::the_proxy_forwards_every_
    /// surface_method` exists to make that fail loudly instead.
    fn set_tabs(&mut self, _tabs: Vec<crate::tab_bar::TabCell>) {}
    /// Share the bounded retained-output archive with the terminal owner.
    #[cfg(feature = "live-spill")]
    fn set_spill_archive(
        &mut self,
        _archive: std::sync::Arc<crate::completed_spill::CompletedSpillArchive>,
    ) {
    }
    /// The `[tui] mouse_viewport` setting, for a terminal owner that answers
    /// the mouse at the prompt (the cockpit: a press folds or unfolds a spill
    /// excerpt on the screen). Every other surface ignores it.
    #[cfg(feature = "live-spill")]
    fn capture_mouse(&mut self, _on: bool) {}
    /// #1669 cockpit: a turn is starting, and this is the flag it races its
    /// work against. A surface that reads the keyboard WHILE a turn runs
    /// (the cockpit) trips it from Ctrl-C; every other surface leaves the
    /// keyboard to the session's own watcher and ignores this.
    fn turn_started(&mut self, _cancel: std::sync::Arc<std::sync::atomic::AtomicBool>) {}
    /// The turn is over: whatever Ctrl-C meant, it means nothing now.
    fn turn_ended(&mut self) {}

    /// Run an operator's host command while this surface lends it the terminal.
    fn run_bang_escape(&mut self, command: &str, color: bool, verbose: bool) -> anyhow::Result<()> {
        crate::run_bang_escape(command, color, verbose);
        Ok(())
    }

    /// Run an explicitly confirmed, trusted login argv through the terminal owner.
    fn run_login_argv(
        &mut self,
        argv: &[String],
        color: bool,
        verbose: bool,
    ) -> anyhow::Result<bool> {
        crate::run_login_argv(argv, color, verbose)
    }

    /// **C1 (#1862): present one semantic interaction and report what the
    /// operator did.**
    ///
    /// Deliberately REQUIRED — no default body. Every other method added to
    /// this trait since #1718 has carried one, and a default body is exactly
    /// how the `RemoteSurface` silent-death case happens: the proxy forgets
    /// to forward, the call resolves to the default, and the feature is dead
    /// while still compiling. A required method cannot be forgotten, so this
    /// one sidesteps that failure mode by construction rather than relying on
    /// `the_proxy_forwards_every_surface_method` to notice afterwards. (That
    /// test still covers it — belt and braces, since the test also proves the
    /// forward reaches the far side rather than merely existing.)
    ///
    /// The argument is a `SurfaceInteraction`, not a pre-rendered string:
    /// which is the whole point of the slice. A surface that receives the
    /// DEFINITION can render it as plain lines, a Ratatui modal, or an HTML
    /// form; a surface that receives `prompt: String` can only print it.
    fn present_interaction(
        &mut self,
        interaction: &newt_core::interaction_surface::SurfaceInteraction,
    ) -> newt_policy::HumanQuestionOutcome;

    /// Lend the real terminal for inline rows or an alternate-screen panel.
    ///
    /// `None` — the default — means "draw yourself the way you always have".
    /// That is the honest answer for every surface without a cockpit: a lean
    /// or piped run has no reserved region to give, and a panel there keeps
    /// its stdout path. The cockpit overrides it, and it is the ONLY surface
    /// that can, because it is the only one that took fd 1 away from the
    /// process in the first place.
    ///
    /// `rich-tui`-gated with the panels it serves: a lean build compiles no
    /// panel and no cockpit, so there is nothing to lend rows to.
    ///
    /// Defaulted rather than required, unlike `present_interaction` above,
    /// because the default is a real behavior rather than a silent hole — and
    /// `session_worker`'s proxy-forwarding test still catches a `RemoteSurface`
    /// that forgets to forward it.
    #[cfg(feature = "rich-tui")]
    fn open_panel(&mut self, _mode: PanelMode) -> Option<crate::session_worker::PanelWindow> {
        None
    }
}

/// The context budget in tokens a session sizes its memory providers from (`[memory]
/// context_tokens`, else the selected model's declared window, else the capability
/// cache). The TUI at startup and `newt headless` both read it here (#2933), so the
/// prompt providers see the same window in both.
pub(crate) fn startup_memory_budget(
    cfg: &newt_core::Config,
    kind: newt_core::BackendKind,
    model: &str,
    served: Option<u32>,
    entry: &probe::CapabilityEntry,
    community: &newt_core::tuning::CommunityTunings,
) -> u32 {
    // The turn loop's own derivation (#2567), so the startup budget and the first turn
    // cannot disagree about the window.
    let declared_window = crate::context_window::resolve(crate::context_window::facts_for(
        cfg, kind, model, served, entry, community, None, None,
    ))
    .full_window;
    probe::resolve_memory_budget(
        cfg.memory.as_ref().and_then(|m| m.context_tokens),
        declared_window,
        Some(entry),
    )
}

/// The budget `newt headless` sizes the shared prompt providers with: the same
/// derivation, over the cached capability evidence for the route, with the served
/// window from `--context-window`.
pub(crate) fn headless_memory_budget(
    cfg: &newt_core::Config,
    kind: newt_core::BackendKind,
    backend_name: &str,
    serving: Option<newt_core::Serving>,
    model: &str,
    served: Option<u32>,
) -> u32 {
    let cache = probe::load_cache();
    let entry = cache
        .get(&session_cap_id(serving, backend_name, model))
        .cloned()
        .unwrap_or_default();
    startup_memory_budget(
        cfg,
        kind,
        model,
        served,
        &entry,
        &newt_core::tuning::load_community_tunings(),
    )
}

/// The memory providers whose blocks land in the frozen system prompt: project
/// instructions, the profile's API surface and project map, notes, and the memory
/// index. The TUI registers them at startup and `newt headless` through
/// `headless_system_prompt`, so the same config yields the same prompt (#2933).
/// `mem_budget` is the context window in tokens the API surface scales with.
pub(crate) fn add_prompt_providers(
    mgr: &mut newt_core::MemoryManager,
    cfg: &newt_core::Config,
    workspace: &str,
    knowledge_base: bool,
    mem_budget: u32,
) {
    let mem_cfg = cfg.memory.clone().unwrap_or_default();
    // `--no-agents-file` / `--agents-file` (via env) over `[agents] enabled`.
    mgr.add_provider(crate::project_instructions_provider(cfg));
    // Profile technique: knowledge_base (R1) — inject the authoritative PyO3
    // import surface into the system prompt when the active profile lists it.
    // Rides the provider seam (survives system-prompt rebuilds); a no-op on a
    // non-PyO3 workspace. See docs/design/technique-library.md.
    if knowledge_base {
        // The PyO3/FFI import surface (#74) + the general workspace API
        // surface (#669) — both stable bases in the protected system prompt.
        mgr.add_provider(newt_core::FfiSurfaceProvider::new());
        // Built-in language packs + any inline `[[context.api_surface.
        // language_packs]]`. (Drop-in `~/.newt/language-packs/*.toml`
        // auto-discovery uses the public load_packs_from_dir — wired next.)
        let api_cfg = cfg
            .context
            .as_ref()
            .map(|c| c.api_surface.clone())
            .unwrap_or_default();
        // #1283: the tier-2 surface budget scales with the discovered window
        // (SC-L2), replacing the starved fixed 3000-char cap. `w` = the same
        // resolved send budget the memory providers use (mem_budget); the
        // ratio is the static `[context.estimation]` value, so `b` is a pure
        // session-fixed function (never the live calibrated ratio).
        let surface_cpt = cfg
            .context
            .as_ref()
            .map(|c| c.estimation.chars_per_token)
            .unwrap_or(4);
        let surface_budget =
            newt_core::resolve_surface_budget(mem_budget as usize, surface_cpt, &api_cfg);
        let packs = resolved_language_packs(workspace, &api_cfg);
        mgr.add_provider(
            newt_core::ApiSurfaceProvider::new(packs, &api_cfg).with_budget(surface_budget),
        );
        // #1284: the untruncatable project map (crate/package units + curated
        // purposes) — the navigation floor of the "IDE for LLMs" spine. A
        // no-op on a non-project dir; drift-cached so a re-launch is cheap.
        mgr.add_provider(newt_core::ProjectMapProvider::new());
    }
    // NoteStore is always active — manages system-prompt injection only.
    mgr.add_provider(newt_core::NoteStore::default_path());
    // Progressive-disclosure memory (Workstream A MVP, #319): under
    // `[memory] disclosure = "index"` ONLY, add the budgeted MemoryIndex
    // provider (note ids/titles in the prompt; bodies fetched on demand via
    // `memory_fetch`). Default (`frozen`) registers nothing — bit-for-bit
    // unchanged. System-prompt-only, so it never competes for the
    // build_messages slot.
    if mem_cfg.disclosure == newt_core::MemoryDisclosure::Index {
        mgr.add_provider(newt_core::MemoryIndex::default_path());
    }
}

/// M (#1819): re-derive the AUTOMATIC bundle/profile pick from the CURRENT
/// typed card family at every refresh funnel, so switching families cannot
/// leave family-A behavioral techniques active on model B. Explicit
/// `NEWT_PROFILE` / `--profile` / `--bundle` selections stay pinned by the
/// pick's own precedence (they dominate the family input). Announces only
/// on an actual change; a failed re-pick keeps the current profile and
/// says so.
fn repick_active_profile(
    cfg: &newt_core::ResolvedConfig,
    choice: &crate::BackendChoice,
    active_profile: &mut Option<newt_core::config::ProfileConfig>,
    color: bool,
    verbose: bool,
) {
    let family = choice
        .capabilities
        .family_for_route(&choice.route_destination(), choice.principal())
        .map(str::to_string);
    let profile_env = std::env::var("NEWT_PROFILE").ok();
    let bundle_env = std::env::var("NEWT_BUNDLE").ok();
    let pick = match cfg.pick_active_profile(
        profile_env.as_deref(),
        bundle_env.as_deref(),
        family.as_deref(),
    ) {
        Ok(pick) => pick,
        Err(e) => {
            print_newt(
                &format!("profile re-pick failed ({e}) — keeping the current profile"),
                color,
                verbose,
            );
            return;
        }
    };
    let next = match pick {
        Some(p) => match cfg.resolve_profile(&p.name) {
            Ok(profile) => Some((p, profile.clone())),
            Err(e) => {
                print_newt(
                    &format!("profile '{}': {e} — keeping the current profile", p.name),
                    color,
                    verbose,
                );
                return;
            }
        },
        None => None,
    };
    // ProfileConfig carries no name — compare CONTENT identity (a re-pick
    // resolving to an identical profile is a no-op, whatever its name).
    let changed = active_profile.as_ref() != next.as_ref().map(|(_, p)| p);
    if !changed {
        return;
    }
    match next {
        Some((pick, profile)) => {
            announce_profile(&pick.name, &profile, &pick.via, color);
            *active_profile = Some(profile);
        }
        None => {
            print_newt(
                "profile cleared — the current route has no associated family bundle",
                color,
                verbose,
            );
            *active_profile = None;
        }
    }
}

pub(crate) fn run_chat(
    workspace: &str,
    color: bool,
    persona: Option<&str>,
    // FR-5 (#999): the session `--altitude` override, applied to `active_persona`.
    altitude: Option<newt_core::Altitude>,
    shepherd_host: Option<crate::ShepherdHost>,
    // Backend probe started at splash entry (splash-first startup): consumed
    // by adopt_backend_choice when the resolved choice still matches its URL.
    prewarm: Option<crate::Prewarm>,
) -> anyhow::Result<()> {
    // #1669: this function is now the TERMINAL. It owns the keyboard, the
    // editor and the screen, and it owns them for the whole session —
    // including while a turn is running, which is the entire point. The
    // session itself runs on its own thread (`session_body`, which is the old
    // body of this function moved verbatim) and reaches the terminal only by
    // asking, over a channel, through `RemoteSurface`.
    //
    // The surface is built, driven and dropped HERE, on one thread, so it
    // needs no `Send` bound and `InputSurface` is untouched by any of this.

    // Integration listener for the lifecycle events emitted below: when this
    // process runs inside a Herdr pane it reports state to the cockpit, and
    // outside one it subscribes to nothing at all. The guard releases
    // lifecycle authority on every orderly exit path of this function, early
    // `?` returns included.
    let _herdr = crate::herdr::session_guard(workspace);

    // D2a (#1864) dual-publish: the SAME lifecycle events also reach the typed
    // progress contract, so it is exercised by real turns rather than only by
    // its own fixtures. Collect-only — the collector owns no writer, so this
    // adds no byte to what the operator sees; the old paths above and below
    // stay authoritative until each family's cutover PR.
    //
    // Dropped with the session, like `_herdr`, so the subscription cannot
    // outlive the run that installed it.
    let _progress = newt_core::progress::collect_all();

    // Header line — one-time print, then normal scroll from here.
    if color {
        execute!(
            io::stdout(),
            Print("\n"),
            SetForegroundColor(NEWT_ORANGE_CT),
            Print("newt"),
            ResetColor,
            SetForegroundColor(CtColor::DarkGrey),
            Print(format!("  ·  {workspace}\n")),
            ResetColor,
        )?;
    } else {
        println!("\nnewt  ·  {workspace}");
    }

    // The persisted theme is applied HERE, once, as an explicit startup step —
    // never lazily inside the renderer, which would tie every markdown golden
    // to whatever theme this box last applied. `NEWT_THEME` still overlays it.
    for warning in newt_core::tty::theme::restore_preferences() {
        eprintln!("⚠ theme: {warning}");
    }

    // Input history file and tokio runtime for async inference.
    let history_path = newt_core::Config::user_config_path().map(|p| p.with_file_name("history"));

    // Use the existing tokio runtime from main — block_in_place lets the input
    // surface block the thread while still allowing block_on() inside it.
    let rt = tokio::runtime::Handle::current();

    let surface_is_rich;
    let mut surface: Box<dyn InputSurface> = {
        #[cfg(feature = "rich-tui")]
        {
            if crate::presentation::can_draw(footer_mode()) {
                surface_is_rich = true;
                Box::new(rich_input::RichSurface::new(history_path.clone())?)
            } else {
                surface_is_rich = false;
                Box::new(lean_input::LeanSurface::new(history_path.clone())?)
            }
        }
        #[cfg(not(feature = "rich-tui"))]
        {
            surface_is_rich = false;
            Box::new(lean_input::LeanSurface::new(history_path.clone())?)
        }
    };
    // #1669 cockpit: on the rich surface, the terminal thread takes fd 1/2
    // onto a pty and keeps the editor mounted across turns. Opened BEFORE the
    // session is spawned so its first byte is already captured, and before
    // `mark_fds_cloexec` so the pty master and the saved tty are marked too.
    // Fails closed: any error and the classic per-turn surface runs instead.
    #[cfg(all(unix, feature = "rich-tui"))]
    let cockpit = if surface_is_rich && crate::cockpit::presenter::supported() {
        // `surface` is a `Box<dyn InputSurface>` built above; the cockpit
        // needs the concrete `RichSurface`, so build a second one from the
        // same history path — it holds no state yet at this point.
        match rich_input::RichSurface::new(history_path.clone())
            .map_err(|e| io::Error::other(e.to_string()))
            .and_then(crate::cockpit::Presenter::open)
        {
            Ok(mut p) => {
                p.begin_session(color)?;
                Some(p)
            }
            Err(err) => {
                print!("{}", crate::render_inline_header(workspace, color, false));
                eprintln!("⚠ cockpit unavailable ({err}) — using the per-turn surface");
                None
            }
        }
    } else {
        None
    };
    #[cfg(all(unix, feature = "rich-tui"))]
    let terminal_owns_turn = cockpit.is_some();
    #[cfg(not(all(unix, feature = "rich-tui")))]
    let terminal_owns_turn = false;
    // Mark all open fds (terminal, history file, sockets) as O_CLOEXEC so
    // subprocesses spawned by run_command don't inherit them. This is the
    // primary defence against EMFILE from cargo test / rustc worker floods.
    #[cfg(unix)]
    mark_fds_cloexec();

    // Bounded: a session that outruns the terminal must slow down rather than
    // grow a backlog of stale status updates the operator will never see.
    let (to_ui, from_session) = std::sync::mpsc::sync_channel(64);

    std::thread::scope(|scope| -> anyhow::Result<()> {
        let session = std::thread::Builder::new()
            .name("newt-session".to_string())
            .stack_size(newt_core::stack::SESSION_STACK_BYTES)
            .spawn_scoped(scope, move || {
                let generation = newt_policy::generation::SessionGeneration::default();
                newt_core::session_generation::scope_sync(Some(generation.clock()), || {
                    session_body(
                        generation,
                        workspace,
                        color,
                        persona,
                        altitude,
                        shepherd_host,
                        prewarm,
                        rt,
                        surface_is_rich,
                        terminal_owns_turn,
                        to_ui,
                    )
                })
            })?;

        // Service the session until it drops its end — which happens when it
        // returns, after its teardown has had its last `save_history` served.
        // The pump ending IS the session ending; there is no second handshake.
        #[cfg(all(unix, feature = "rich-tui"))]
        match cockpit {
            Some(presenter) => presenter.run(&from_session)?,
            None => crate::session_worker::pump_surface(&mut *surface, &from_session),
        }
        #[cfg(not(all(unix, feature = "rich-tui")))]
        crate::session_worker::pump_surface(&mut *surface, &from_session);

        // Propagate a session panic rather than swallowing it into a silent
        // clean exit — the operator must not be told "goodbye" by a crash.
        let resume_id = match session.join() {
            Ok(result) => result?,
            Err(panic) => std::panic::resume_unwind(panic),
        };
        // The cockpit has restored the terminal. Leave the command in shell
        // scrollback, outside the transcript and the alternate screen.
        if let Some(id) = resume_id {
            println!("To resume from the workspace directory, run\n  newt --resume {id} code .");
        }
        Ok(())
    })
}

/// The session: the old body of `run_chat`, moved onto its own thread.
///
/// Everything is as it was, with three exceptions, all forced by the move: the
/// tokio `Handle` and `surface_is_rich` arrive as parameters (the first
/// because `Handle::current()` needs a runtime thread, the second because the
/// surface is now built by the caller), and `surface` is a `RemoteSurface`
/// that asks the terminal thread instead of touching the terminal.
#[allow(clippy::too_many_arguments)]
fn session_body(
    generation: newt_policy::generation::SessionGeneration,
    workspace: &str,
    color: bool,
    persona: Option<&str>,
    altitude: Option<newt_core::Altitude>,
    shepherd_host: Option<crate::ShepherdHost>,
    prewarm: Option<crate::Prewarm>,
    rt: tokio::runtime::Handle,
    surface_is_rich: bool,
    // #1669 cockpit: the terminal thread reads the keyboard during turns and
    // relays this thread's output. When true, this thread must not enter
    // cbreak, spawn the keyboard watcher, or construct the cursor-relative
    // renderers (live/completed spill) — see each site.
    terminal_owns_turn: bool,
    to_ui: std::sync::mpsc::SyncSender<crate::session_worker::SurfaceRequest>,
) -> anyhow::Result<Option<String>> {
    let command_budget = newt_core::RunCommandBudget::from_env();
    let shell_dialect = newt_core::agentic::run_command_dialect_sentence();
    // ENTER the runtime on this thread before anything else runs.
    //
    // The body relied on `Handle::current()` being ambient — it ran ON a
    // runtime worker, so the context was simply there, and several call sites
    // deep in the tree (`newt-tui/src/lib.rs`, the `/backend` probes, the
    // memory bridge) still reach for it. A bare thread has no such context and
    // those sites panic with "there is no reactor running" — which surfaces as
    // a dead session that printed its header and nothing else, because the
    // panic goes to stderr while the operator is watching stdout.
    //
    // Entering here restores exactly the property the body was written
    // against, rather than rewriting those call sites to thread a `Handle`.
    let _rt_context = rt.enter();

    let verbose = verbose_mode();
    // C1 (#1862): the permission gate's route to the terminal-owning thread.
    //
    // A fresh `RemoteSurface` per ask rather than a borrow of `surface`:
    // `RemoteSurface` is stateless over a cloned `SyncSender`, so this costs a
    // channel-handle clone and avoids holding `&mut surface` for the whole
    // session while the turn loop is also using it. The gate therefore never
    // touches the terminal — it posts a semantic interaction and parks.
    let ask_to_ui = to_ui.clone();
    let ask_surface = move |interaction: &newt_core::interaction_surface::SurfaceInteraction| {
        crate::session_worker::RemoteSurface::new(ask_to_ui.clone())
            .present_interaction(interaction)
    };
    #[cfg(feature = "rich-tui")]
    let panel_to_ui = to_ui.clone();
    #[cfg(feature = "rich-tui")]
    let open_permission_panel = move |rows| {
        crate::session_worker::RemoteSurface::new(panel_to_ui.clone())
            .open_panel(PanelMode::Inline(rows))
    };

    #[cfg(all(unix, feature = "rich-tui"))]
    let startup = {
        let tx = to_ui.clone();
        move |signal| {
            if terminal_owns_turn {
                let _ = tx.send(crate::session_worker::SurfaceRequest::Startup(signal));
            }
        }
    };
    #[cfg(all(unix, feature = "rich-tui"))]
    let resume_ui = to_ui.clone();
    // The session's only route to the terminal.
    let mut surface: Box<dyn InputSurface> =
        Box::new(crate::session_worker::RemoteSurface::new(to_ui));

    // Resolve config ONCE per session and reuse it for every read this turn.
    // It is re-read (`Config::resolve`) only after a slash command, the one
    // intentional refresh point — config.toml may have changed on disk.
    // UNPUBLISHED resolution: process-globals land only after the typed
    // backend choice below ACCEPTS — a refused startup publishes nothing.
    // A resolution failure refuses the session.
    let mut cfg = match crate::migration_notices::read(|report| {
        newt_core::Config::resolve_runtime_unpublished(report)
    }) {
        Ok(cfg) => cfg,
        // Fail closed: built-in defaults would drop `[tool_exposure]` and every
        // other restriction the operator wrote, and the session would go on.
        Err(e) => anyhow::bail!("config resolution failed: {e:#}; no session was started"),
    };
    #[cfg(all(unix, feature = "rich-tui"))]
    let mut last_frame = None;
    #[cfg(all(unix, feature = "rich-tui"))]
    let mut configure_frame = |cfg: &newt_core::Config| {
        let tui = resolve_tui(cfg).unwrap_or_default();
        let (sticky, header) = crate::settings_form::frame_preferences(&tui);
        let percent = tui.spill_window_percent;
        let preview = tui.prompt_preview_rows;
        let color = crate::color::resolve_color_mode(&|key| std::env::var(key).ok(), tui.color);
        let frame = (sticky, header, percent, preview, color);
        if last_frame != Some(frame) {
            startup(crate::cockpit::session::Signal::Configure {
                sticky,
                header,
                percent,
                preview,
                color,
            });
            last_frame = Some(frame);
        }
    };
    #[cfg(all(unix, feature = "rich-tui"))]
    configure_frame(&cfg);
    // The active profile is resolved just below, AFTER the model is known — a
    // `--bundle`/inferred bundle picks its profile from the model id.

    // 17.7: how this session treats conversation persistence, resolved ONCE.
    // Precedence: --ephemeral > NEWT_CONVERSATION_ID > [conversations] resume.
    let session_start = resolve_session_start(
        std::env::var("NEWT_EPHEMERAL").is_ok(),
        std::env::var("NEWT_CONVERSATION_ID").ok(),
        std::env::var("NEWT_RESUME").ok(),
        cfg.conversations.clone().unwrap_or_default().resume,
    );
    let adoption_request = std::env::var("NEWT_ADOPT_FRAME").ok();
    if let Some(selected) = adoption_request.as_deref() {
        anyhow::ensure!(
            smart_sessions::adoption_selection_matches(selected, &session_start),
            "--adopt-frame requires its explicit --resume selection; remove conflicting conversation overrides"
        );
    }
    let ephemeral_session = session_start == SessionStart::Ephemeral;
    // Ephemeral sessions get NO store handle at all (17.7): nothing to
    // create rows, nothing to append turns, nothing to read past
    // conversations from — the cleanest possible "no persistence" seam.
    let mut conversation_store: Option<newt_core::ConversationStore> = if ephemeral_session {
        None
    } else {
        Some(conversation_store_for(workspace, &cfg)?)
    };
    // A session always has a conversation id, assigned up front so the
    // per-session plan path (`.scratch/sessions/<id>/plan.md`, issue #220) is
    // stable from the first turn. The durable conversation record adopts this
    // id when the first turn is saved.
    let mut active_conversation_id: String = newt_core::new_conversation_id();

    // Capability cache: loaded once per session, written back after each turn
    // that updates tuning state (context window discovery, success/overflow).
    let mut cap_cache = probe::load_cache();
    // Shareable, model-keyed declarations are resolved against the ACTIVE
    // model each turn. This matters for multiplexing gateways where `/model`
    // changes the window without changing the endpoint.
    let community_tunings = newt_core::tuning::load_community_tunings();
    // Negative cache for /api/show (Phase 20,
    // docs/design/model-self-tuning.md §3): models whose context-window
    // fetch has been ATTEMPTED this session — successful or not. Without it,
    // an endpoint that reports no context length was re-queried every single
    // turn (`ensure_context_window` only early-outs on success).
    let mut ctx_window_probed: std::collections::HashSet<probe::CapKey> =
        std::collections::HashSet::new();

    // The OPERATOR's backend baseline: what a `/persona clear` (or a switch to a
    // persona that declares no backend) reverts to — the operator's own latest
    // explicit choice, NOT the last persona's route. Seeded from startup
    // (`--backend` / loadout / sticky), then updated below whenever an operator
    // backend command (`/backends` / `/model` / `/backend`) runs — a persona's own
    // routing never touches it (review P1#2). `None` ⇒ the configured default.
    let mut base_provider = std::env::var("NEWT_PROVIDER").ok();
    let mut base_model = std::env::var("NEWT_DGX_MODEL").ok();
    // #1668: the INVOCATION baseline — this posture, captured once, is what
    // every conversation switch resets to before layering the incoming
    // conversation's own pin, and what an UNPINNED axis resolves to. Taken
    // here: the CLI flags have installed theirs (newt-cli runs before the TUI)
    // and no conversation pin has been applied yet.
    let preference_baseline =
        PreferenceBaseline::snapshot(base_provider.clone(), base_model.clone());
    // #1668: operator posture actions marked but not yet persisted — a fresh
    // conversation has no durable row until its first saved turn, so its
    // actions wait here instead of being lost.
    let mut pending_preference_actions = newt_core::PreferenceActions::default();
    // P2#4 visibility: warn ONCE if cognition is set on a backend that ignores it
    // (Responses-only) so the dial isn't silently dropped.
    let mut cognition_scope_noted = false;
    // #3645: DevOps hold notes already printed this session, so a tool a
    // turn holds is told about once, not on every turn. Cleared where the
    // session's other say-once flags reset.
    let mut runbook_hold_notes = std::collections::BTreeSet::new();

    // Resolve the inference backend and permission caveats once at session
    // start.  Both are re-read after each slash command (config.toml on disk).
    // The typed selection contract can REFUSE (an explicit
    // $NEWT_PROVIDER/default_backend naming something unknown, unroutable,
    // or a provider) — at startup that is a hard error, never a silent run
    // of some other backend.
    let mut fallback_session: Option<FallbackSession> = None;
    let mut parked_fallbacks = std::collections::HashMap::new();
    let mut sovereign_pin = newt_core::inference_pin::InferencePolicy::discover_here().is_pinned();
    let mut sovereign_route_pinned = || {
        sovereign_pin |= newt_core::inference_pin::InferencePolicy::discover_here().is_pinned();
        sovereign_pin
    };
    let mut choice = accept_backend_choice(&cfg).map_err(|e| anyhow::anyhow!(e))?;
    // #1126 C1b: the server dictates — adopt what the endpoint actually
    // serves (bounded ~1s; offline keeps the file hint + says so). The
    // adoption lines already include the card-layer transitions from the
    // ONE display owner.
    for line in adopt_backend_choice(&mut choice, prewarm) {
        print_newt(&line, color, verbose);
    }
    // Card-resolution errors + the startup applicability state surface at
    // STARTUP too (offline/no-adoption paths included) — deduped by typed
    // identity, so nothing re-prints if adoption already showed it.
    for line in choice.card_notice_lines() {
        print_newt(&line, color, verbose);
    }
    let (mut inf_url, mut inf_model) = (
        choice.url.clone(),
        choice.active_model.clone().unwrap_or_default(),
    );
    // The canonical capability identity for the ACTIVE serving principal — the
    // single key for every empirical-capability lookup/observation below
    // (multiplexer → model, instance → backend; see `probe::cap_key`). Recomputed
    // in lockstep with the route after every switch funnel (`refresh_backend` /
    // `apply_persona_backend`), so two vLLM instances serving the same model name
    // never share (or poison) each other's tuning evidence.
    let mut cap_id = session_cap_id(choice.route_serving(), &choice.name, &inf_model);
    // #1139: the TYPED model family — the resolved card's declared metadata
    // under the same association gates as the capability decision, never
    // inferred from the model name (the anti-substring law). No associated
    // card family ⇒ no family. ONE derivation feeds both the per-family
    // `[initiative]` default and the automatic bundle/profile pick below.
    let session_family = choice
        .capabilities
        .family_for_route(&choice.route_destination(), choice.principal())
        .map(str::to_string);
    newt_core::initiative::set_active_model_family(session_family.clone());
    // #1199: the server-declared window from adopt, fresh per session — feeds
    // the budget without the persisted cache.
    let mut inf_context_window: Option<u32> = choice.context_window;
    let mut window_discovery = crate::window_discovery::WindowDiscovery::default();
    if let Some(notice) = window_discovery.update(&mut choice, &mut inf_context_window) {
        print_newt(&notice, color, verbose);
    }
    // Numbered hard-window rejections are stronger than ordinary probes and
    // must survive into later turns. Keep their provenance separate so a
    // normal discovered window does not defeat an explicit experimental raise.
    let mut recovered_context_windows = std::collections::HashMap::<probe::CapKey, u32>::new();

    // Resolve + validate the active profile against config, now that the model is
    // known. Precedence: --profile (explicit) > --bundle > a bundle inferred from
    // the model (`applies_to`) > none. An unknown bundle/profile — or a profile
    // naming an unknown technique / unmet presupposition — is a hard error; a
    // selector that silently did nothing would be a false claim. Held for the loop
    // to apply.
    let mut active_profile = {
        let profile_env = std::env::var("NEWT_PROFILE").ok();
        let bundle_env = std::env::var("NEWT_BUNDLE").ok();
        let pick = cfg
            .pick_active_profile(
                profile_env.as_deref(),
                bundle_env.as_deref(),
                session_family.as_deref(),
            )
            .map_err(|e| anyhow::anyhow!(e))?;
        match pick {
            Some(p) => {
                let profile = cfg
                    .resolve_profile(&p.name)
                    .map_err(|e| anyhow::anyhow!("profile '{}': {e}", p.name))?
                    .clone();
                announce_profile(&p.name, &profile, &p.via, color);
                Some(profile)
            }
            None => None,
        }
    };

    // Hardware telemetry: best-effort, None on non-DGX backends.
    // GPU telemetry is a `--verbose`-only display, so set it up only then.
    // `try_connect` probes DCGM port 9400 (blocking); on success it becomes a
    // BACKGROUND sampler publishing snapshots on a `watch` channel, so the
    // per-turn read is instant and never blocks the prompt (issue #414).
    let mut dgx_rx = if verbose {
        dgx_probe::DgxTelemetry::try_connect(&inf_url).map(|d| d.into_sampler(2))
    } else {
        None
    };
    let mut inf_kind = choice.kind;
    let mut inf_key = choice.api_key.clone();
    // Step 24.10 (#559): dedicated summarizer config (`~/.newt/summarizer.toml`).
    // Absent/malformed → defaults that reuse the session backend, so behavior is
    // unchanged unless the user opts the summarizer onto its own backend.
    let sum_cfg = newt_core::SummarizerConfig::resolve().unwrap_or_else(|e| {
        tracing::warn!(error = %e, "failed to load ~/.newt/summarizer.toml — using defaults (reuse session backend)");
        newt_core::SummarizerConfig::default()
    });
    apply_openai_api_env(choice.api);
    let key_path = newt_identity::default_key_path().ok();
    let worker_feedback = crate::herding::local_feedback(workspace, ephemeral_session);
    let user_permission_config_path = newt_core::Config::user_config_path();
    let permission_config_path = crate::permissions::durable_permission_config_target(
        newt_core::Config::pinned_config_path(),
        std::path::Path::new("./newt.toml").is_file(),
        user_permission_config_path.clone(),
    );
    let (key_path, durable_grants) = match crate::permissions::load_session_grants(
        permission_config_path.as_deref(),
        key_path.as_deref(),
        std::path::Path::new(workspace),
    ) {
        Ok(grants) => (key_path, grants),
        Err(error) => {
            print_newt(&format!("Permanent permissions unavailable: {error}. No approvals loaded and no identity generated."), color, verbose);
            (None, newt_core::durable_grants::GrantSet::new())
        }
    };
    let worktree_session = newt_core::worktree_adoption::WorktreeSession::default();
    let mut workspace_settings =
        crate::workspace_launch::WorkspaceSession::load(std::path::Path::new(workspace))?;
    let workspace_permissions = resolve_tui(&cfg)
        .map(|tui| tui.permissions)
        .unwrap_or_default();
    let permission_log_path =
        newt_core::Config::user_config_path().map(|p| p.with_file_name("permission-log.jsonl"));
    // #904: the durable denylist lives next to the log; load it into the session
    // state so `[P]ermanently deny` decisions from prior runs still hold.
    let permission_denials_path =
        newt_core::Config::user_config_path().map(|p| p.with_file_name("permission-denials.jsonl"));
    // #904: the user config file that `[A]llow permanently` appends a net host to.
    let mut permission_state =
        PermissionPromptState::with_persistent_denials(permission_denials_path.as_deref());
    permission_state.generation = generation;
    permission_state.saved_grants = durable_grants.clone();
    permission_state.durable_grants = durable_grants;
    permission_state.prompt_default = cfg
        .tui
        .as_ref()
        .and_then(|tui| tui.permissions.prompt_default);
    // B0b-1 (#1842): the fence the gate checks an answer against. Derived
    // the same way the store derives its own, and supplied to the
    // authorizer INDEPENDENTLY of the offer being checked.
    permission_state.workspace_key = newt_core::workspace_key_v2(workspace).unwrap_or_default();
    // Track O (#1131): load the durable OCAP policy from `~/.newt/ocap/*.toml`
    // (beside the config file). The gate consults it before prompting — a
    // durable deny refuses, a durable approve pre-answers (danger-gated). A
    // missing store is an empty policy (no behavior change); a malformed file is
    // skipped loudly so a bad rule never bricks startup.
    //
    // #1207: durable approves must be SIGNED by the operator's root key — the
    // same key the session's operating authority is minted from. Load before
    // pin capture so signed saved writes participate in executable exclusions.
    // Unsigned/tampered approve entries are dropped loudly at load, fail-closed
    // to the prompt; deny/ask load unsigned (narrowing is fail-safe).
    if let Some(config_path) = user_permission_config_path.as_deref() {
        // Read-only (mirrors headless's `resolve_ocap_store`, #2532): a
        // missing/invalid root key folds to "no approves" — `load_store`'s
        // existing rule — rather than minting an identity.pem as a side
        // effect of merely checking for signed durable grants.
        let root_vk = key_path
            .as_deref()
            .and_then(|p| newt_identity::load_user_key(p).ok())
            .map(|user| user.public().as_bytes());
        let (policy, warnings) = newt_core::ocap_store::load_store(config_path, root_vk);
        for w in warnings {
            print_newt(&format!("warning: OCAP policy: {w}"), color, verbose);
        }
        permission_state.ocap_policy = policy;
        permission_state.ocap_policy_config = Some(config_path.to_path_buf());
        // #2524 item 1: fold the just-verified approve-store entries into the
        // recalled durable grants so a signed `[[fs]]`/`[[exec]]`/`[[net]]`
        // grant reaches `recalled_caveats` (and hence `startup_caveats` below,
        // which a spawned MCP child inherits) — not just the prompt-time
        // pre-answer `evaluate_request` already gave it. `load_store` already
        // dropped any unsigned/bad-signature entry loudly above, so this can
        // never fold in anything unverified.
        let folded = permission_state.fold_ocap_approvals();
        if folded > 0 {
            if let Some(path) = permission_log_path.as_deref() {
                if let Err(e) = newt_core::permission_journal::append_record(
                    path,
                    ocap_store_folded_record(&active_conversation_id, folded),
                ) {
                    print_newt(
                        &format!("warning: permission log write failed: {e}"),
                        color,
                        verbose,
                    );
                }
            }
        }
    }
    let reviewed_policy =
        workspace_settings.policy(std::path::Path::new(workspace), &workspace_permissions)?;
    let frozen = reviewed_policy.is_some();
    let policy = reviewed_policy.unwrap_or_else(|| policy_for(resolve_tui(&cfg), workspace));
    let mut cap = SessionCapability::establish_launch(
        policy,
        key_path.as_deref(),
        frozen,
        &permission_state,
    )?;
    #[cfg(target_os = "macos")]
    if let Some(notice) = cap.take_exec_notice() {
        print_newt(&notice, color, verbose);
    }
    cap.fs_bindings
        .scope_sync(|| workspace_settings.protect(cap.caveats()))?;
    if let Some(notice) = workspace_settings.unprotected_notice() {
        print_newt(&notice, color, verbose);
    }
    permission_state.protection = workspace_settings
        .protection
        .clone()
        .map(|guard| guard as _);
    if workspace_settings.profile.is_some() {
        print_newt("Saved workspace settings active. Changes in /settings workspaces apply after a full Newt restart.", color, verbose);
    }
    let smart_startup_caveats = cap.caveats().clone();
    let smart_config = cfg.smart_harness.clone().filter(|config| config.enabled);
    anyhow::ensure!(
        adoption_request.is_none() || smart_config.is_some(),
        "--adopt-frame requires [smart_harness] enabled = true"
    );
    // Admit before local MCP starts. A refused optional feature cannot open a
    // frame, but must not take the primary interactive session down with it.
    let smart_config = smart_config.and_then(|config| {
        config.admit_startup(
            &newt_core::config::HarnessLaunch {
                workspace: std::path::Path::new(workspace),
                caveats: cap.caveats(),
                frame_dir: None,
                resume_from: None,
                hermetic: false,
            },
            |notice| print_newt(notice, color, verbose),
        )
    });
    let adoption_request = adoption_request.filter(|_| smart_config.is_some());
    // Session working style. This never grants authority; plan/diagnose only
    // narrow the existing prompt-disposition and caveat boundaries.
    let mut devops: Option<crate::devops::DevOps> = None;
    // #3570: grants for other Herdr panes. In memory only; shepherding off drops them.
    let mut herdr_panes: Option<crate::herdr_panes::Panes> = None;
    let mut approve = crate::approve::Approve::default();
    let in_herdr = crate::herdr::in_session();
    let mut active_operating_mode = OperatingMode::Chat;
    // Model-selected working style while the human leaves `/mode auto`
    // active. Bound to the requesting conversation and never authority.
    let conversation_mode_states = ConversationModeStates::default();
    // #307/#2009: one session binding shared by the verb, settings and turns.
    // Clear only at session startup, not at conversation/persona boundaries.
    newt_policy::posture::set_active_posture(None);
    // Step 25.4 (#568): per-session Markdown override set by `/markdown on|off`.
    // `None` defers to `[tui].markdown`; `Some(b)` forces it for the session.
    // #1235: per-session live spill height. `None` follows `[tui].spill_lines`;
    // `Some(0)` keeps completed output unbounded and disables the live frame.
    //
    // #1434: `--trace` / `[tui] trace` SEEDS this, rather than being consulted
    // separately at the point of use. One variable, so the launch flag and the
    // runtime control cannot disagree — see `initial_spill_override`, and pi's
    // `options.verbose || toolOutputExpanded` phase bug that motivated it.
    // #2009 PR7b: the override lives in core now, so `/settings detail` can
    // read it. The launch flag installs its value HERE, at the same moment it
    // used to seed the local — "one variable, so the launch flag and the
    // runtime control cannot disagree" is preserved, and now spans three doors
    // instead of two.
    newt_core::config::set_session_spill_lines(crate::initial_spill_override(
        crate::prompt::trace_mode(&cfg),
    ));
    // #1640 Layer 1: per-session committed-result mode. `None` follows the
    // surface default (rich collapses spilled results to a one-line summary,
    // lean shows full output); `/spill summary` / `/spill excerpt` override.
    let mut spill_summary_override: Option<bool> = None;
    // Rich-only completed-result recovery. Bodies stay process-local and are
    // bounded by CompletedSpillArchive; `/new` deliberately does not turn
    // this into durable conversation history.
    #[cfg(feature = "live-spill")]
    let completed_spills =
        std::sync::Arc::new(crate::completed_spill::CompletedSpillArchive::default());
    #[cfg(feature = "live-spill")]
    surface.set_spill_archive(completed_spills.clone());
    #[cfg(feature = "live-spill")]
    surface.capture_mouse(crate::mouse_viewport(&cfg));
    // #1998: the human-only per-session tool-round override used to be a local
    // right here, which is why the escalation #1965 documents was unrecoverable
    // — nothing outside this function could read it. It now lives in
    // `newt_core::tenacity` beside the other three inputs to
    // `resolve_tool_round_limit`, so the status line, the psyche summary, the
    // turn and the receipt writer all read one value.
    newt_core::tenacity::set_session_tool_rounds(None);
    // Step 24.8 (#559): per-session context-manager override from
    // `/context manager <name>`. `None` defers to `[context].manager`.
    let mut context_manager_override: Option<newt_core::ContextManager> = None;
    // Per-session automatic-compaction trigger override from `/context
    // compaction <policy>`. `None` defers to `[context].compaction_trigger_policy`.
    // Step 26.1 (#588): per-session context-FEATURE overrides from
    // `/context feature <name> on|off`. Each `None` defers to `[context.features]`
    // then the `manager` preset default.
    let mut context_features_override = newt_core::ContextFeatures::default();
    // Step 24.6 (#559): the latest context-budget gauge `(used, budget)`, set
    // after each turn from the turn's input tokens + the resolved send budget,
    // and shown in the rich header for the NEXT prompt. `None` until known.
    let mut token_gauge: Option<(u32, Option<u32>)> = None;
    // `/context size <N>` session override (#588): clamps the per-turn send
    // budget (eff_safe_context / eff_max_ok_input) to a user-chosen ceiling so
    // a too-tight auto-sized window can be widened for experimentation without
    // editing config. `None` = use the probed / configured budget.
    let mut context_size_override: Option<u32> = None;
    // Prompted ocap grants (issue #263 + #721), resolved ONCE per session.
    // #721 flipped the default: an INTERACTIVE human (BOTH stdin and stdout are
    // real terminals) now prompts on a denial BY DEFAULT — a denial that asks
    // beats a dead-end denial the model can't recover from. A piped / captured /
    // headless stream stays DEFAULT-DENY (never blocks on a prompt no one can
    // answer). `--no-prompt-for-permissions` (env NEWT_NO_PROMPT_FOR_PERMISSIONS)
    // opts back out; `--prompt-for-permissions` / config still turns it on (now
    // redundant with the default for interactive, but honored).
    let interactive = io::stdin().is_terminal() && io::stdout().is_terminal();
    // A fresh tab has an ID before its first saved prompt. Only offer an
    // exact ID that can be looked up in this workspace, even after /resume.
    let resume_on_exit = |store: Option<&newt_core::ConversationStore>, id: String| {
        (interactive && store.is_some_and(|s| s.exists(&id).unwrap_or(false))).then_some(id)
    };
    let prompt_permissions_enabled = should_prompt_permissions(
        permission_prompting_configured(
            std::env::var("NEWT_PROMPT_FOR_PERMISSIONS").is_ok(),
            resolve_tui(&cfg).as_ref(),
        ),
        std::env::var("NEWT_NO_PROMPT_FOR_PERMISSIONS").is_ok(),
        interactive,
        // run_chat is the INTERACTIVE entry point; headless / eval / ACP build
        // their own loop with `permission_gate: None` and never reach here, so
        // the dual-TTY `interactive` check above is the operative guard.
        false,
    );
    // `[tui] allow_bang_escape` (default true): the human's `!` host shell-out.
    // The model can never reach it regardless; this only governs the keyboard.
    let bang_escape_enabled = resolve_tui(&cfg)
        .map(|t| t.allow_bang_escape)
        .unwrap_or(true);
    if terminal_owns_turn {
        print_newt(
            &format!("v{VERSION} starting — {inf_model} ({})", inf_kind.label()),
            color,
            verbose,
        );
    } else {
        print_newt(
            &ready_line(VERSION, &inf_model, &inf_url, inf_kind),
            color,
            verbose,
        );
    }
    // N7 (#261 review): the conversation store's WAL→DELETE fallback notice
    // must actually reach the user. Shown ONCE, here at session start — the
    // store is re-created after slash commands (config refresh) but only this
    // construction reports it, so the warning never repeats mid-session.
    if let Some(notice) = conversation_store
        .as_ref()
        .and_then(|store| wal_fallback_startup_notice(store.wal_fallback_notice()))
    {
        print_newt(&notice, color, verbose);
    }
    if ephemeral_session {
        print_newt(EPHEMERAL_SESSION_NOTICE, color, verbose);
    }
    if prompt_permissions_enabled {
        print_newt(
            "prompted permissions ON — capability denials will ask: allow once / session / deny / \
             permanently deny (exec/fs/net also offer allow-permanently, which signs a durable \
             grant into ~/.newt/ocap/approve.toml). Decisions recorded; /permissions lists them; \
             permanent denials persist in ~/.newt/permission-denials.jsonl",
            color,
            verbose,
        );
    }
    // INTERIM (#297): --disable-ocap / --yolo / NEWT_DISABLE_OCAP=1 — surface
    // the open session loudly: an unmissable banner plus ONE `ocap-disabled`
    // line in the #263 permission log. The bypass itself lives at the
    // run_command dispatch (newt-core); exec never prompts under it
    // (--disable-ocap > --prompt-for-permissions for exec), while fs fencing
    // and fs prompting are unaffected. A log-write failure is reported but
    // never blocks the session — the record is a review artifact, not a gate.
    if newt_core::agentic::ocap_disabled() {
        print_newt(&ocap_disabled_banner(), color, verbose);
        if let Some(path) = permission_log_path.as_deref() {
            if let Err(e) = newt_core::permission_journal::append_record(
                path,
                ocap_disabled_record(&active_conversation_id),
            ) {
                print_newt(
                    &format!("warning: permission log write failed: {e}"),
                    color,
                    verbose,
                );
            }
        }
    }
    // --full-access / NEWT_FULL_ACCESS=1 — same loud-surfacing contract as the
    // ocap bypass: an unmissable banner plus ONE `full-access` line in the
    // #263 permission log. The override itself lives in `policy_for`.
    if newt_core::agentic::full_access_requested() {
        print_newt(&full_access_banner(), color, verbose);
        if let Some(path) = permission_log_path.as_deref() {
            if let Err(e) = newt_core::permission_journal::append_record(
                path,
                full_access_record(&active_conversation_id),
            ) {
                print_newt(
                    &format!("warning: permission log write failed: {e}"),
                    color,
                    verbose,
                );
            }
        }
    }

    // #3612: --allow-build / NEWT_ALLOW_BUILD=1 — record the launch workspace's
    // confined build authority at startup (the same grant a "session allow"
    // answer to the first build prompt records), plus ONE `allow-build` line in
    // the #263 permission log. A failed canonicalization warns and grants nothing.
    if std::env::var("NEWT_ALLOW_BUILD").as_deref() == Ok("1") {
        match permission_state.grant_launch_build(std::path::Path::new(workspace)) {
            Ok(root) => {
                if let Some(path) = permission_log_path.as_deref() {
                    if let Err(e) = newt_core::permission_journal::append_record(
                        path,
                        allow_build_record(&active_conversation_id, &root),
                    ) {
                        print_newt(
                            &format!("warning: permission log write failed: {e}"),
                            color,
                            verbose,
                        );
                    }
                }
            }
            Err(e) => {
                print_newt(
                    &format!("warning: --allow-build could not record the workspace: {e}"),
                    color,
                    verbose,
                );
            }
        }
    }

    // --net (#3089): name the session's launch net grants.
    let net_hosts = newt_policy::caveats::cli_net_hosts();
    if !net_hosts.is_empty() {
        print_newt(
            &format!(
                "net granted for this session (--net): {}",
                net_hosts.join(", ")
            ),
            color,
            verbose,
        );
    }

    // --ambient / --yolo (#978): say plainly what is off, after the per-axis banners above.
    let authority = newt_core::launch_authority::current();
    if authority.ambient() {
        let shell = newt_core::ambient_shell::AmbientShell::resolve_host();
        print_newt(&ambient_banner(authority, &shell), color, verbose);
    }

    // Connect to discovered MCP servers ONCE for the session (newt config +
    // Claude Code config). Failures are logged + skipped; their tools are added
    // to the agent's tool set, namespaced `server__tool`. `newt doctor` shows
    // the same discovery if a server is missing.
    let sanitize_mcp = cfg
        .tui
        .as_ref()
        .map(|t| t.sanitize_mcp_server_names)
        .unwrap_or(true);
    let allow_insecure_hosts = cfg
        .tui
        .as_ref()
        .map(|t| t.mcp_allow_insecure_hosts.clone())
        .unwrap_or_default();
    let mut explicit_net_hosts = cfg
        .tui
        .as_ref()
        .map(|t| t.permissions.net.clone())
        .unwrap_or_default();
    explicit_net_hosts.extend(permission_state.retained_net_hosts());
    explicit_net_hosts.sort();
    explicit_net_hosts.dedup();
    let startup_caveats =
        permission_state.recalled_caveats(cap.caveats(), cap.delegation().map(|d| d.caveats()))?;
    let startup_cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let startup_exit = std::sync::atomic::AtomicBool::new(false);
    permission_state.mcp_net_prompt_default = cfg
        .tui
        .as_ref()
        .map(|tui| tui.permissions.mcp_net_prompt_default);
    // #1662: THE identity of this running Newt, stable for its whole lifetime
    // and distinct from any conversation id. Minted here, before MCP startup,
    // so startup connect records carry it (#3037); it is installed as the
    // active session further down, once memory has initialised.
    let lifecycle_session = newt_core::lifecycle::new_session_id();
    let mut mcp = tokio::task::block_in_place(|| -> anyhow::Result<_> {
        let mut permission_gate = interactive.then(|| PromptPermissionGate {
            pending_command_retries: Default::default(),
            ask_surface: Some(&ask_surface),
            #[cfg(feature = "rich-tui")]
            open_panel: terminal_owns_turn.then_some(&open_permission_panel),
            state: &mut permission_state,
            base: startup_caveats.clone(),
            key_path: key_path.clone(),
            conversation_id: active_conversation_id.clone(),
            log_path: permission_log_path.clone(),
            denials_path: permission_denials_path.clone(),
            config_path: permission_config_path.clone(),
            preset_clamp: None,
            delegation: cap.delegation(),
            danger: production_danger_table(),
            color,
            verbose,
            authorization_prompts_enabled: prompt_permissions_enabled,
            web_decision_timeout: crate::permissions::WEB_DECISION_TIMEOUT,
            cancel: Some(&startup_cancel),
            exit: Some(&startup_exit),
            ask_human: prompt_permission_choice
                as fn(
                    &newt_core::tty::PromptWindow,
                    &newt_core::interaction_surface::SurfaceInteraction,
                ) -> PromptChoice,
        });
        let connect_caveats = permission_gate.as_ref().map_or_else(
            || Ok(startup_caveats.clone()),
            |gate| gate.current_caveats(),
        )?;
        let mut grant_net = |request: &newt_policy::PermissionRequest| {
            if startup_cancel.load(std::sync::atomic::Ordering::Relaxed) {
                return None;
            }
            permission_gate.as_mut()?.ask_mcp_net_grant(request)
        };
        let entries = Mcp::discover(workspace, &cfg.mcp_servers, sanitize_mcp);
        let total = entries.iter().filter(|e| e.enabled).count();
        let watching = interactive && total != 0;
        if watching {
            surface.turn_started(startup_cancel.clone());
        }
        let spinner = (watching && !terminal_owns_turn)
            .then(|| {
                newt_core::tty::Spinner::start(
                    "Connecting MCP servers",
                    newt_core::tty::Sink::Stdout,
                    color,
                )
            })
            .flatten();
        let pending = std::cell::RefCell::new(Vec::<String>::new());
        let completed = std::cell::Cell::new(0);
        let mcp =
            crate::with_interrupt_watch(watching && !terminal_owns_turn, &startup_cancel, || {
                rt.block_on(Mcp::connect(
                    entries,
                    sanitize_mcp,
                    &allow_insecure_hosts,
                    // #1243 Leg 3: the full session leash (not just its net axis) so a
                    // spawned stdio MCP server is confined to the session's authority.
                    crate::mcp::McpLaunchAuthority {
                        caveats: &connect_caveats,
                        fs_bindings: &cap.fs_bindings,
                        protection: workspace_settings.protection.clone(),
                        session: Some(lifecycle_session.as_str()),
                        // Only the RichTUI has the picker that grants model access.
                        grant_required: surface_is_rich,
                    },
                    &explicit_net_hosts,
                    (
                        interactive
                            .then_some(&mut grant_net as &mut crate::mcp::McpNetGrantPrompt<'_>),
                        &startup_cancel,
                    ),
                    |name, starting| {
                        let name = name.escape_debug().to_string();
                        let mut pending = pending.borrow_mut();
                        if starting {
                            pending.push(name);
                        } else {
                            pending.retain(|running| running != &name);
                            completed.set(completed.get() + 1);
                        }
                        if pending.is_empty() {
                            return;
                        }
                        let control = if watching && (terminal_owns_turn || cfg!(unix)) {
                            " · Ctrl-C cancels"
                        } else {
                            ""
                        };
                        let label = format!(
                            "MCP {}/{total} finished · connecting {}{control}",
                            completed.get(),
                            pending.join(", ")
                        );
                        if let Some(spinner) = &spinner {
                            spinner.set_label(&label);
                        } else {
                            print_newt(&label, color, verbose);
                        }
                    },
                ))
            });
        if watching {
            surface.turn_ended();
        }
        Ok(mcp)
    })?;
    if startup_exit.load(std::sync::atomic::Ordering::Relaxed) {
        #[cfg(all(unix, feature = "rich-tui"))]
        startup(crate::cockpit::session::Signal::Finish(
            crate::cockpit::session::Phase::Cancelled,
        ));
        return Ok(None);
    }
    // Startup grants stay on the terminal: a new conversation has no persisted
    // row to receive web offers yet. A4/W6 applies to subsequent turn decisions
    // once the conversation can be attached to through the durable store.
    if std::env::var("NEWT_WEB_DECISIONS").is_ok() {
        permission_state.web_store = conversation_store.clone();
    }
    if let Some(summary) = mcp.summary() {
        print_newt(&format!("MCP: {summary}"), color, verbose);
    }
    println!();

    // Whether the built-in default prompt is the rich one (timestamp + status
    // folded into the prompt line). An explicit `[tui] prompt` overrides it;
    // `footer_on` also gates the multi-line helper. The prompt itself is built
    // fresh each turn (below) so the timestamp is current.
    let footer_on = footer_rich_enabled(footer_mode(), io::stdout().is_terminal());
    // Input goes through the InputSurface seam so the chat dispatch below is
    // widget-agnostic. Two morphologies:
    //  - footer ON + TTY + `rich-tui` feature → the ratatui inline RICH surface
    //    (issue #416);
    //  - otherwise (footer OFF via `-n` / `--plain` / `NEWT_FOOTER=off`, piped /
    //    headless, or a non-`rich-tui` build) → the dead-simple LEAN crossterm
    //    text box (issue #527), the flight/wyvern morphology.
    // #1640: remember which morphology we chose. Only the RICH surface has an
    // interactive spill viewport, so only it should collapse committed tool
    // output into a truncated excerpt; the LEAN surface shows the whole thing
    // (see `committed_spill_lines`). The transcript pager (#1670) gates on the
    // same flag — scrollable regions are rich-only.

    // `mut` so a runtime `/vi` / `/emacs` switch is reflected in the next prompt.
    let mut is_vi = resolve_edit_mode() == newt_core::EditMode::Vi;

    // Human `/cd` session working directory — SEPARATE from the
    // OCAP-load-bearing `workspace`. `/cd` moves it (confined below `workspace`),
    // the prompt shows it; it never mutates `workspace` or the process cwd.
    // The last turn's usable context budget, for the preview's tool exposure.
    let mut last_exposure_budget: Option<usize> = None;
    let mut session_cwd = workspace_settings
        .profile
        .as_ref()
        .map(|profile| profile.default_cwd.clone())
        .unwrap_or_else(|| std::path::PathBuf::from(workspace));

    // system prompt is built AFTER initialize_all (see below) so soul files are loaded.
    // Placeholder until then.
    let mut system: String;
    // #1021: seed the shipped gila-personal-assistant skill (best-effort — a
    // seeding failure shouldn't block the session; the persona's declared
    // `skills:` binding would just warn as unresolved instead).
    if let Err(e) = ensure_default_skills(&cfg) {
        print_newt(
            &format!("warning: could not seed default skills: {e}"),
            color,
            verbose,
        );
    }
    let persona_store = PersonaStore::default();
    let mut active_persona: Option<Persona> = match persona {
        Some(name) => Some(persona_store.load(name)?),
        None => None,
    };
    warn_on_missing_bound_skills(active_persona.as_ref(), &cfg, color, verbose);
    // FR-5 (#999): apply the `--altitude` flag. It rides on `active_persona`
    // (already threaded through every prompt rebuild), so an explicit flag either
    // overrides a loaded persona's altitude or — with no `--persona` — synthesizes
    // a minimal altitude-only persona. Absent the flag, each persona's own
    // altitude governs (doer when unset).
    if let Some(alt) = altitude {
        match active_persona.as_mut() {
            Some(p) => p.profile.altitude = Some(alt),
            // No persona named: only a non-doer altitude needs a carrier — doer
            // is already the default identity when no persona is active.
            None if alt != newt_core::Altitude::Doer => {
                active_persona = Some(synthetic_altitude_persona(alt));
            }
            None => {}
        }
    }

    // P1#3 / review-2: install a `--persona`'s declared initiative + cognition as
    // real resolution layers at startup too (below any `--initiative` / `--cognition`,
    // above config/family), so the loop obeys them and status surfaces agree.
    crate::seat_persona_dials(active_persona.as_ref());

    // Persona backend auto-route (startup): if `--persona` named a persona that
    // declares a `backend:`, repoint the session to it now — before the memory /
    // budget setup below reads inf_model. Follow-ups (both minor, cloud backends
    // like sol unaffected): the active_profile pick above used the pre-persona
    // model and is not recomputed; and this re-resolve re-probes the endpoint a
    // second time (the first was the default at session start).
    if active_persona.is_some() {
        let url_changed = apply_persona_backend(
            active_persona.as_ref(),
            &base_provider,
            &base_model,
            &cfg,
            &mut choice,
            &mut inf_url,
            &mut inf_model,
            &mut inf_kind,
            &mut inf_key,
            &mut inf_context_window,
            color,
            verbose,
        );
        if url_changed && verbose {
            dgx_rx = dgx_probe::DgxTelemetry::try_connect(&inf_url).map(|d| d.into_sampler(2));
        }
        // A startup persona may have switched the backend/model; re-derive the
        // capability identity so the budget block below keys the resolved route.
        cap_id = session_cap_id(choice.route_serving(), &choice.name, &inf_model);
    }
    // The persona reroute may have changed the route family — re-derive
    // the automatic profile pick from the POST-persona typed family (this
    // closes the long-documented follow-up above).
    repick_active_profile(&cfg, &choice, &mut active_profile, color, verbose);

    // #2313 b3: a whole-run call-count budget, resolved once here (unlike
    // `output_allowance`, which is re-read from `model_tune` every turn) --
    // this must persist and keep draining across every turn of the session,
    // surviving a later `/model` switch, so it is constructed exactly once
    // from the model active at session start. Shared via `Arc` (not the
    // plain borrow `ChatCtx` takes elsewhere) because the summarizer's boxed
    // `'static` closure needs its own owned handle to the same counter, and
    // every `build_session_summarizer` call site below needs the same Arc
    // the turn loop's own `ChatCtx` uses.
    let run_allowance = cfg
        .find_model_tuning(&inf_model)
        .and_then(|t| t.run_allowance)
        .map(|calls| {
            std::sync::Arc::new(newt_core::agentic::run_allowance::RunAllowance::new(calls))
        });

    // #2937: session-owned prompt-report capture sink.
    let report_sink = std::sync::Arc::new(newt_core::agentic::request_report::ReportSink::new());

    // Pluggable memory manager — replaces the old conv Vec.
    let mem_cfg = cfg.memory.clone().unwrap_or_default();
    // Memory/compression budget (Step 18.2, #247): the SAME empirical
    // capability numbers that gate the loop's send_budget guard feed the
    // memory providers (newt-core has no dependency on probe types).
    // Precedence: explicit `[memory] context_tokens` → selected model's live /
    // configured / community declaration → capability evidence → static
    // fallback. This seeds construction; the turn loop rebinds the providers
    // in place whenever the selected model's resolution changes.
    let mem_budget = {
        let entry = cap_cache.entry(cap_id.clone()).or_default();
        // OpenAI metadata retries run in window_discovery, never synchronously
        // on the input thread. Other backends retain their once-per-session probe.
        let updated = inf_kind != newt_core::BackendKind::Openai
            && ctx_window_probed.insert(cap_id.clone())
            && probe::ensure_context_window(
                entry,
                &inf_url,
                &inf_model,
                !real_context_discovery(&cfg, &inf_model),
                inf_kind,
                inf_key.as_deref(),
            );
        let budget = startup_memory_budget(
            &cfg,
            inf_kind,
            &inf_model,
            inf_context_window,
            entry,
            &community_tunings,
        );
        if updated {
            probe::save_cache(&cap_cache);
        }
        budget
    };
    let mut session_caveats = crate::caveats_panel::SessionCaveats::default();
    let mut smart_sessions = smart_sessions::Sessions::new(smart_startup_caveats);
    let mut memory = {
        let mut mgr = newt_core::MemoryManager::new();
        // Providers whose blocks land in the frozen system prompt are registered by the
        // one function `newt headless` also calls (#2933).
        add_prompt_providers(
            &mut mgr,
            &cfg,
            workspace,
            active_profile
                .as_ref()
                .is_some_and(|p| p.enables("knowledge_base")),
            mem_budget,
        );
        // Smart mode selects from retained originals at the frame boundary.
        if smart_config.is_some() {
            mgr.add_provider(newt_core::RollingWindow::new(usize::MAX));
        } else {
            match mem_cfg.provider {
                newt_core::MemoryProviderKind::TokenBudget => {
                    mgr.add_provider(newt_core::TokenBudget::new(mem_budget, 0.80));
                }
                newt_core::MemoryProviderKind::Summarizing => {
                    // Step 18.5 (#247): the provider delegates to the shared 18.4
                    // compression pipeline, so it takes the SAME async summarizer
                    // the loop uses — one HTTP wiring, one redaction + marker
                    // path. (The old sync closure here blocked inside `sync_turn`
                    // — the contract violation this step deletes.) Captured at
                    // session start; model switches apply on next session.
                    let s =
                    // The same capability-derived context figure the provider
                    // budget uses — the summary request must not be silently
                    // truncated at Ollama's default window (F5).
                    newt_core::Summarizing::new(mem_budget).with_summarizer(build_session_summarizer(
                        &sum_cfg,
                        &cfg,
                        &inf_url,
                        &inf_model,
                        inf_kind,
                        &inf_key,
                        Some(mem_budget),
                        color,
                        run_allowance.clone(),
                    ));
                    mgr.add_provider(s);
                }
                _ => {
                    mgr.add_provider(newt_core::RollingWindow::new(mem_cfg.window));
                }
            }
        }
        mgr
    };
    // Summarizer ownership (the split-brain fix): decide ONCE whether the memory
    // provider's summarizer INHERITS the session backend (degraded fallback or a
    // partial override that reuses `inf_url`) — in which case it must follow a
    // live `/model` / `/backend` switch — or is explicitly PINNED (a dedicated
    // endpoint / embedded engine) and stays fixed across switches. `last_route`
    // is the (url, model, kind) the current summarizer was built for, so a rebind
    // happens ONLY when the route actually changes (never per turn).
    let summarizer_follows_route =
        summarizer_follows_session(&sum_cfg, embedded_summarizer_default());
    let mut last_summarizer_route = (inf_url.clone(), inf_model.clone(), inf_kind);
    // Turn-counted memory nudge (Step 19.3, #248): owned per session, lent to
    // the loop each turn. `[memory] note_nudge_interval` (default 10, 0 = off).
    let mut note_nudge = newt_core::NoteNudge::new(mem_cfg.note_nudge_interval);
    // Compression anti-thrash state (Step 18.4, #247): owned per session,
    // lent to the loop each turn (same pattern as `note_nudge`). Two
    // consecutive <10% reclaims disable auto-compression until restart.
    let mut compress_state = newt_core::CompressState::new();
    // #1528 B3: mint ONE per-session nonce (16 CSPRNG bytes) at session start and
    // bind BOTH content-addressed stores to it. The spill handle is the BLAKE3 CID of
    // a session-scoped record, so the nonce seals the equality-leak (identical
    // plaintext addresses differently across sessions). Provenance (ToolOutput vs
    // CompactionSpan) separates the two stores' address spaces, so one nonce is safe
    // for both. `getrandom` is the OS CSPRNG already used for MCP tokens.
    let session_spill_nonce: [u8; 16] = {
        let mut nonce = [0u8; 16];
        getrandom::getrandom(&mut nonce)
            .map_err(|e| anyhow::anyhow!("failed to read OS randomness for spill nonce: {e}"))?;
        nonce
    };
    // Step 26.3 (#584): session-scoped store for offloaded tool payloads (the
    // `tool_offload` feature). Session-lived so `spill:` re-reads work across
    // rounds; pure in-memory, discarded at session end / `/new`.
    let spill_store = newt_core::SessionSpillStore::new(session_spill_nonce);
    // #661 group B: session-scoped compaction store — the compressor stores each
    // evicted (redacted) middle span here and names a `compaction:<cid>` handle so
    // the model can losslessly recover a dropped detail via memory_fetch. A
    // SEPARATE address space from `spill_store` (separated by provenance, not nonce).
    // Discarded at `/new`.
    let compaction_store = newt_core::SessionSpillStore::new(session_spill_nonce);
    let mut context_recorder = crate::context_browser::Recorder::default();
    // Ephemeral sessions still need durable-within-the-process prompt
    // provenance. This is the receipt minting authority and exact-text source
    // for the session; it never opens SQLite. Reads are bound to the current
    // conversation id, so `/new` cannot recover an earlier task's prompts.
    let ephemeral_prompt_store = newt_core::agentic::SessionPromptStore::default();
    // Ephemeral prompt artifacts have the same append/read semantics as their
    // persistent SQLite peers, but remain process-local. The store is rebound
    // whenever the active conversation rotates so artifacts cannot cross a
    // `/new` or persona-created task boundary.
    let mut ephemeral_artifact_store =
        session_artifact_store(ephemeral_session, &active_conversation_id)?;
    // Step 26.4 (#583): session-scoped scratchpad <state> store. Session-lived;
    // cleared on /new so a fresh task never inherits stale state.
    let scratchpad_store = newt_core::SessionScratchpadStore::default();
    // Step 26.5.4 (#582): session-scoped semantic index (embedding RAG). Built
    // lazily on the first semantic-active turn; cleared (re-indexed) on /new.
    // `semantic_indexed` records that indexing was ATTEMPTED (not that it found
    // chunks) so a total embed failure (e.g. the model isn't pulled) doesn't
    // re-walk + re-embed the repo every turn — reset on /new to re-index.
    let semantic_index = std::sync::Arc::new(newt_core::SessionSemanticIndex::default());
    let mut semantic_indexed = false;
    // Iteration #4 (bug/steering-regressions): corpus embedding runs in the
    // background; the turn NEVER waits on it (see spawn_semantic_indexing).
    let mut semantic_warmup: Option<SemanticIndexWarmup> = None;
    // #1387 Phase 1: session pin/exclude + lightweight index status + last
    // `/search` result (for preview/model/pin). Cleared on `/new`.
    let mut retrieval_steer = newt_core::RetrievalSteer::default();
    let mut index_status = newt_core::IndexStatus::default();
    let mut last_search: Option<newt_core::RetrievalResult> = None;
    let mut nav_session = newt_core::NavigatorSession::default();
    // #1285: the model-free `where_is` symbol index, built once per session on
    // the first turn (reset on /new). Independent of the embedder — structural
    // extraction needs no model, so the exact typed-verdict lookup rides every
    // session as the navigation floor.
    let mut where_is_index: Option<newt_core::WhereIsIndex> = None;
    // Warm the model-free repository navigator in parallel with the remaining
    // session startup. The first consumer joins this handle; a failed task
    // leaves the existing synchronous ensure path as the honest fallback.
    let mut nav_warmup = spawn_nav_warmup(
        &rt,
        workspace,
        &cfg,
        &index_status,
        newt_core::config::context_index_enabled(&cfg),
    );
    // Step 26.6a (#585): session-scoped experiential ledger. Unlike the others it
    // SURVIVES /new (cross-task reuse within the session) — see the /new handler.
    let experience_store = newt_core::SessionExperienceStore::default();
    // Step 26.6b (#586): session-scoped plan ledger for the scheduled view.
    // Task-specific → CLEARED on /new (like the scratchpad).
    let step_owner = std::sync::Arc::new(newt_core::SessionStepLedger::default());
    let step_ledger = step_owner.as_ref();
    #[cfg(all(unix, feature = "rich-tui"))]
    startup(crate::cockpit::session::Signal::Plan(
        crate::cockpit::session::plan::reader(step_owner.clone())
            .watch(&conversation_mode_states.plan),
    ));
    // #1662: `lifecycle_session` (minted above) replaced
    // `SystemTime::now().as_secs()`, so two Newts launched in the same second —
    // a script, a tab restore, a Herdr layout opening several panes — no longer
    // share one lifecycle identity and answer to each other's events.
    let ctx = newt_core::SessionContext {
        workspace: workspace.to_string(),
        session_id: lifecycle_session.to_string(),
    };
    tokio::task::block_in_place(|| rt.block_on(memory.initialize_all(&ctx)));
    // #1662: declare ownership BEFORE announcing the start, so the two
    // infrastructure emitters that have no session handle — the tty arbiter's
    // Blocked/Unblocked and tool dispatch's ToolActivity — attribute their
    // events to this session from the first one. The start itself is emitted
    // with an explicit id rather than relying on the cell, so it is
    // self-describing regardless of ownership ordering.
    newt_core::lifecycle::set_active_session(&lifecycle_session);
    newt_core::lifecycle::emit_for(
        Some(lifecycle_session.to_string()),
        newt_core::lifecycle::LifecycleEvent::SessionStarted {
            session_id: lifecycle_session.to_string(),
        },
    );

    // Build the system prompt now that the memory providers have loaded.
    system = rebuild_system_prompt_for(
        workspace,
        &memory,
        active_persona.as_ref(),
        &active_conversation_id,
        &cfg,
        Some(&*report_sink),
    );
    // #2938: the operator's system prompt file as the session last built its
    // prompt from it. A set, reset or edited file rebuilds the prompt on the
    // spot (and refreshes the footer), not at the next `/new`.
    let mut last_override = crate::try_system_prompt_override();
    // #2933: likewise for `[prompt] components`, which shape the soul.
    let mut last_components = cfg.prompt_components().unwrap_or_default();
    // `[skills] off` shapes the skill index the same way.
    let skills_off = |cfg: &newt_core::Config| cfg.skills.as_ref().map(|s| s.off.clone());
    let mut last_skills_off = skills_off(&cfg);
    macro_rules! refresh_prompt_override {
        () => {
            let components_now = cfg.prompt_components().unwrap_or_default();
            let skills_now = skills_off(&cfg);
            if skills_now != last_skills_off {
                last_skills_off = skills_now;
                if reconcile_posture_skill(&cfg) {
                    print_newt(
                        "posture skill updated to match [skills] off",
                        color,
                        verbose,
                    );
                }
                system = rebuild_system_prompt_for(
                    workspace,
                    &memory,
                    active_persona.as_ref(),
                    &active_conversation_id,
                    &cfg,
                    Some(&*report_sink),
                );
                print_newt("system prompt rebuilt (skills changed)", color, verbose);
            }
            if components_now != last_components {
                last_components = components_now;
                system = rebuild_system_prompt_for(
                    workspace,
                    &memory,
                    active_persona.as_ref(),
                    &active_conversation_id,
                    &cfg,
                    Some(&*report_sink),
                );
                print_newt("system prompt rebuilt (components changed)", color, verbose);
            }
            if crate::system_prompt_edit::refresh_override(
                &mut last_override,
                crate::try_system_prompt_override,
                || {
                    system = rebuild_system_prompt_for(
                        workspace,
                        &memory,
                        active_persona.as_ref(),
                        &active_conversation_id,
                        &cfg,
                        Some(&*report_sink),
                    );
                },
            ) {
                print_newt("system prompt rebuilt (override changed)", color, verbose);
            }
        };
    }

    // 17.7: `/new` opts the SESSION out of auto-resume. Every auto-resume
    // consult goes through `should_auto_resume`, so an explicit /new is
    // never undone — today the only resume point is the startup block
    // below (necessarily before any /new), and the flag keeps that
    // invariant load-bearing if a later refresh point is ever added.
    let mut session_opted_fresh = false;

    // 19.4 (#248): close-time note extraction. The flag is resolved once at
    // session start (like the nudge interval); the counter tracks turns
    // completed in THIS session for the active conversation — a resumed
    // conversation with zero new turns reads as 0 and skips extraction.
    let extract_on_close = mem_cfg.extract_notes_on_close;
    let mut turns_this_conversation: usize = 0;
    // Whether the loop below was left by a user-initiated exit (Ctrl-C/D,
    // `exit`, `/exit`) as opposed to the EMFILE/readline-panic crash paths —
    // only a clean exit runs the close-time extraction.
    let mut clean_exit = false;
    // Set by a `:wq` (ReadOutcome::EndAndQuit): on exit, mark the active
    // conversation ended so the next launch starts fresh — the same close-out
    // `/end` does, but folded into the quit.
    let mut end_conversation_on_exit = false;
    // #1030: the ids from the most recent `/resume` listing, so `/resume <n>`
    // selects by the number the user just saw. Rebuilt on every browse/search.
    let mut last_resume_listing: Vec<String> = Vec::new();
    // #1030: the roadmap this session is authoring/viewing (via /roadmap new|use);
    // /roadmap add and /tree operate on it. None until one is created or selected.
    let mut active_roadmap_id: Option<String> = None;
    // The most recently submitted receipt in the active conversation. Restore
    // rehydrates this metadata for addressability only; it never queues the
    // prompt for execution. An outstanding clarification is separately
    // reconstructed from this receipt's durable lineage below.
    let mut active_prompt_context: Option<newt_core::TurnPromptContext> = None;
    let mut recorded_dispositions = RecordedDispositions::new();
    // bug/steering-regressions iteration #2: when an agentic turn ends at the
    // round cap, its objective stays linkable — the next bare "continue"
    // re-enters that lineage instead of becoming a goal-less fresh prompt.
    let mut interrupted_objective: Option<newt_core::TurnPromptContext> = None;
    let mut pending_clarification: Option<PendingClarification> = None;
    // The last turn whose decisions were settled by model adjudication, kept
    // so `/settings permissions decisions reopen` can reopen one. An auto-authorized assumption is only
    // legitimate because it is cheaply reversible (#1749).
    let mut last_adjudicated: Option<PendingClarification> = None;

    // #1669 PR-A: the open tabs. Seeded with this session's first tab, whose
    // SessionId is the one minted above — so the startup tab IS the session
    // that already owns lifecycle events, not a second identity layered over
    // it. Later tabs mint their own; switching between them never mints.
    //
    // The per-tab locals (sidecar fields, input stash) stay locals while a tab
    // is ACTIVE and are stashed into `TabState` on deactivation, per the ADR's
    // staged switch. That keeps the hot path untouched: an active tab reads
    // plain locals exactly as before tabs existed.
    let mut tabs = crate::tabs::TabSet::new(lifecycle_session.clone(), &active_conversation_id);
    // 12b: operator input outranks a queued flock task (see `FlockTurnGate`).
    let mut flock_gate = crate::flock_intake::FlockTurnGate::default();
    // Unsubmitted prompt text for the ACTIVE tab. PR-C threads this to the
    // rich input's type-ahead seam; in PR-A it is the stash slot the staged
    // switch reads and writes, so the switch contract is complete and
    // testable before any key binding exists to fill it.
    let mut tab_input_stash = String::new();
    // One definition of the tab-switch context, so the `/tab` family, the
    // adoption seam, and any later front door cannot drift into subtly
    // different views of the same session. A macro rather than a helper
    // because every field is a distinct `&mut` borrow of a `run_chat` local;
    // a function would have to take them all as arguments anyway.
    macro_rules! tab_ctx {
        ($store:expr) => {
            crate::tab_switch::TabSwitchCtx {
                store: $store,
                persona_store: &persona_store,
                workspace,
                memory: &mut memory,
                system: &mut system,
                active_persona: &mut active_persona,
                active_conversation_id: &mut active_conversation_id,
                compress_state: &mut compress_state,
                scratchpad: &scratchpad_store,
                step_ledger,
                active_prompt_context: &mut active_prompt_context,
                mode_states: &conversation_mode_states,
                baseline: &preference_baseline,
                pending: &mut pending_preference_actions,
                base_provider: &mut base_provider,
                base_model: &mut base_model,
                cfg: &cfg,
                choice: &mut choice,
                inf_url: &mut inf_url,
                inf_model: &mut inf_model,
                inf_kind: &mut inf_kind,
                inf_key: &mut inf_key,
                inf_context_window: &mut inf_context_window,
                turns_this_conversation: &mut turns_this_conversation,
                last_resume_listing: &mut last_resume_listing,
                active_roadmap_id: &mut active_roadmap_id,
                interrupted_objective: &mut interrupted_objective,
                input_stash: &mut tab_input_stash,
                color,
                verbose,
                report_sink: Some(&*report_sink),
            }
        };
    }

    /// Apply a [`TabAction`] and pay its side effects — the ONE place a tab
    /// action takes effect, whether it came from `/tab` or from the keyboard.
    ///
    /// Sibling of `tab_ctx!` and a macro for the same reason: it needs the
    /// same ~22 live locals by reference, and a free function would have to
    /// take them all as parameters. Sharing it is not tidiness — a second
    /// dispatch is how `gt` and `/tab 2` start meaning subtly different things.
    macro_rules! apply_tab {
        ($action:expr, $store:expr) => {{
            let mut tab_ctx = tab_ctx!($store);
            let outcome = crate::tab_switch::handle_tab_action($action, &mut tab_ctx, &mut tabs);
            // Same re-probe discipline as every other backend switch: a tab
            // whose pin repoints the endpoint must repoint DGX telemetry too,
            // or verbose `hw:` lines report the box the other tab was on.
            if outcome.url_changed && verbose {
                dgx_rx = dgx_probe::DgxTelemetry::try_connect(&inf_url).map(|d| d.into_sampler(2));
            }
            outcome
        }};
    }

    // 17.7 session-start resume. Both arms go through the SAME restore
    // implementation `/conversation restore` uses — one restore path.
    //
    // #1668: whether this session ADOPTED an existing conversation at startup —
    // the precondition for applying that conversation's preference pin, which
    // happens after the claim guard below (review finding 6).
    // Keep saved text out of piped sessions and off the screen until the
    // conversation claim succeeds. The cockpit owns its inline transcript.
    let show_resume = |notice: crate::resume_preview::Notice| {
        if !interactive {
            print_newt(&notice.banner, color, verbose);
            return;
        }
        #[cfg(all(unix, feature = "rich-tui"))]
        if terminal_owns_turn {
            let _ = resume_ui.send(crate::session_worker::SurfaceRequest::Resume(notice));
            return;
        }
        let (cols, rows) = crossterm::terminal::size().unwrap_or((80, 24));
        let cols = cols.saturating_sub(if verbose { 8 } else { 3 });
        print_newt(
            &notice.lines(cols.into(), rows.into(), None).join("\n"),
            color,
            verbose,
        );
    };
    let show_conversation = |result: anyhow::Result<crate::ConversationReply>| match result {
        Ok(crate::ConversationReply::Restored(notice)) => show_resume(notice),
        Ok(crate::ConversationReply::Text(msg)) => print_newt(&msg, color, verbose),
        Err(e) => print_newt(&format!("error: {e}"), color, verbose),
    };
    let mut startup_notice = None;
    if let Some(store) = conversation_store.as_ref() {
        let mut resume_ctx = ConversationCommandContext {
            cfg: &cfg,
            store,
            persona_store: &persona_store,
            workspace,
            memory: &mut memory,
            system: &mut system,
            active_persona: &mut active_persona,
            active_conversation_id: &mut active_conversation_id,
            compress_state: &mut compress_state,
            scratchpad: &scratchpad_store as &dyn newt_core::ScratchpadStore,
            step_ledger: step_ledger as &dyn newt_core::StepLedger,
            active_prompt_context: &mut active_prompt_context,
            mode_states: &conversation_mode_states,
            sink: Some(&*report_sink),
        };
        startup_notice = match &session_start {
            // NEWT_CONVERSATION_ID: an explicit override — errors are hard
            // (silently starting fresh would betray the operator's ask).
            SessionStart::ResumeExact(id) => Some(resume_exact_conversation(&mut resume_ctx, id)?),
            // #1671 `--resume <name>`: the SAME consolidated resolver in-chat
            // `/resume <thing>` uses — id/prefix then title — then the SAME one
            // restore path as above. Errors stay hard, like every explicit
            // resume ask (startup has no listing to fall back to FTS against).
            SessionStart::ResumeNamed(name) => {
                let id = match crate::resolve_resume_target(&store.list()?, name) {
                    crate::ResumeNameResolve::Resolved(id) => id,
                    crate::ResumeNameResolve::Ambiguous(many) => anyhow::bail!(
                        "\"{name}\" matches {} conversations — use an id: {}",
                        many.len(),
                        many.iter()
                            .map(|(id, title)| format!(
                                "{} \"{}\"",
                                crate::short_conversation_id(id),
                                title
                            ))
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                    crate::ResumeNameResolve::NotFound => anyhow::bail!(
                        "no conversation titled \"{name}\" in this workspace — \
                         run newt and /resume to browse"
                    ),
                };
                Some(resume_exact_conversation(&mut resume_ctx, &id)?)
            }
            // [conversations] resume = true: latest by §6 activity tick.
            // Failure here degrades to a fresh conversation with a warning
            // — a corrupt record must not lock the user out of their TUI.
            SessionStart::ResumeLatest => {
                if should_auto_resume(&session_start, session_opted_fresh) {
                    match auto_resume_latest(&mut resume_ctx) {
                        Ok(notice) => notice,
                        Err(e) => {
                            print_newt(
                                &format!("warning: auto-resume failed ({e}) — starting fresh"),
                                color,
                                verbose,
                            );
                            None
                        }
                    }
                } else {
                    None
                }
            }
            SessionStart::Ephemeral | SessionStart::Fresh => None,
        };
        if let Some(parent) = active_prompt_context.as_ref() {
            if let Some(pending) =
                rehydrate_pending_clarification(store, &active_conversation_id, parent)?
            {
                print_newt(&restored_clarification_notice(&pending), color, verbose);
                pending_clarification = Some(pending);
            }
        }
    }

    // #1030: become the live owner of the active conversation. With
    // fresh-on-launch (the default) this id is brand-new so the claim is
    // granted; only a NEWT_CONVERSATION_ID / `resume = true` opt-in can point at
    // a conversation another live newt already holds — we refuse to attach (that
    // is the turn-interleaving bug) and start a fresh conversation instead.
    // #1668 (review finding 6): whether the claim was REFUSED — the session
    // then runs a fresh replacement conversation, so the held conversation's
    // preference pin must be neither applied nor captured.
    let resumed_at_start = startup_notice.is_some();
    let mut claim_refused = false;
    if let Some(store) = conversation_store.as_ref() {
        match store.claim(&active_conversation_id) {
            Ok(newt_core::ClaimOutcome::Claimed) => {}
            Ok(newt_core::ClaimOutcome::HeldBy { host, pid }) => {
                anyhow::ensure!(
                    adoption_request.is_none(),
                    "cannot adopt a conversation held by another session"
                );
                claim_refused = true;
                startup_notice = None;
                print_newt(
                    &format!(
                        "that conversation is open in another newt (pid {pid} on {host}) — \
                         starting a fresh one instead (/resume to pick another)"
                    ),
                    color,
                    verbose,
                );
                let mut reset_ctx = ConversationResetContext {
                    cfg: &cfg,
                    memory: &mut memory,
                    system: &mut system,
                    conversation_id: &mut active_conversation_id,
                    mode_states: &conversation_mode_states,
                    sink: Some(&*report_sink),
                };
                handle_new_conversation(
                    workspace,
                    active_persona.as_ref(),
                    &mut reset_ctx,
                    &mut compress_state,
                    &mut session_opted_fresh,
                    &mut ConversationScopedState {
                        scratchpad: &scratchpad_store,
                        step_ledger,
                        active_prompt_context: &mut active_prompt_context,
                    },
                );
                active_prompt_context = None;
                pending_clarification = None;
                {
                    use newt_core::ScratchpadStore;
                    scratchpad_store.clear();
                    worktree_session.lift();
                }
                {
                    use newt_core::StepLedger;
                    step_ledger.clear();
                }
                let _ = store.claim(&active_conversation_id);
            }
            Err(e) if adoption_request.is_some() => {
                return Err(e.context("cannot claim the selected conversation for frame adoption"))
            }
            Err(e) => print_newt(
                &format!("warning: could not claim the conversation ({e})"),
                color,
                verbose,
            ),
        }
    }

    if adoption_request.is_some() {
        anyhow::ensure!(
            resumed_at_start && !claim_refused,
            "frame adoption requires a successfully resumed conversation"
        );
        let store = conversation_store.as_ref().ok_or_else(|| {
            anyhow::anyhow!("frame adoption requires a durable conversation store")
        })?;
        smart_sessions.adopt_selected(store, &active_conversation_id, mem_budget)?;
        print_newt("Smart Harness will admit only the selected conversation as historical context; past execution remains unaccounted.", color, verbose);
    }

    // #1668: apply the resumed conversation's preference pin — AFTER the claim
    // guard above (review finding 6), so this runs only for the conversation
    // the session actually holds. A claim-refused resume dropped us onto a
    // fresh conversation instead: applying the held one's pin there would put
    // a conversation the operator never pinned on someone else's posture.
    // What changed outside the model's turns since it last looked: a resume
    // into a new session, and the operator's own `!` commands. Told to the
    // model once, on the next turn (`environment_change_note`).
    let mut resumed_untold = resumed_at_start && !claim_refused;
    let mut operator_commands_untold = 0usize;
    let startup_conversation = match (resumed_at_start, claim_refused) {
        (false, _) => StartupConversation::Fresh,
        (true, false) => StartupConversation::ResumedHeld,
        (true, true) => StartupConversation::ResumedRefused,
    };
    {
        let url_changed = apply_startup_preference_pin(
            startup_conversation,
            ConversationPreferenceSwitch {
                store: conversation_store.as_ref(),
                conversation_id: &active_conversation_id,
                baseline: &preference_baseline,
                persona: active_persona.as_ref(),
                pending: &mut pending_preference_actions,
                base_provider: &mut base_provider,
                base_model: &mut base_model,
                cfg: &cfg,
                choice: &mut choice,
                inf_url: &mut inf_url,
                inf_model: &mut inf_model,
                inf_kind: &mut inf_kind,
                inf_key: &mut inf_key,
                inf_context_window: &mut inf_context_window,
                color,
                verbose,
            },
        );
        // Same re-probe discipline as every other backend switch (review
        // finding 5): a pin that repointed the endpoint must repoint the DGX
        // telemetry sampler too, or verbose `hw:` lines report the old box.
        if url_changed && verbose {
            dgx_rx = dgx_probe::DgxTelemetry::try_connect(&inf_url).map(|d| d.into_sampler(2));
        }
        // The capability identity is re-derived at the head of every inference
        // turn, so a pin-driven backend/model change needs nothing here.
    }

    // retry technique (increment 2b): the re-prompt budget for the *current* user
    // turn, and a queued corrective re-prompt. When `pending_retry` is `Some`, the
    // next loop iteration runs it instead of reading user input — so a fabricating
    // turn is reverted (2a) and then re-prompted up to `max_retries` times before an
    // honest give-up. `retry_max` is 0 when the profile does not enable `retry`, so
    // the queue is never primed and behavior is unchanged.
    let retry_max = active_profile
        .as_ref()
        .filter(|p| p.enables("retry"))
        .map(|p| p.retry_knobs().max_retries)
        .unwrap_or(0);
    let mut pending_retry: Option<PendingRetry> = None;
    let mut retry_budget: u32 = 0;
    let mut pending_plan_turn: Option<PendingPlanTurn> = None;
    // #3370: a shepherd run the approval hook queued, where a finished or
    // stopped run stands, and the roster its members are listed on.
    let mut last_member_host: Option<crate::ShepherdHost> = None;
    let mut pending_shepherd: Option<crate::shepherd_run::ShepherdStart> = None;
    // #3370: a plan to ask about again at once, because `/flock shepherd on|off`
    // in its discussion field changed what approving it does.
    let mut pending_reapproval: Option<AwaitingApproval> = None;
    /// #3370: ask whether to approve the plan in the step ledger, and act on
    /// the answer. One body for the question at a plan turn's end and for the
    /// same question asked again after `/flock shepherd on|off`.
    macro_rules! ask_plan_approval {
        ($gate:expr, $entry:expr, $ledger_now:expr, $ledger_plan:expr, $show_checks:expr, $member_caveats:expr $(,)?) => {{
            let entry: newt_core::agentic::PlanEntry = $entry;
            let ledger_now: &newt_core::PlanSnapshot = $ledger_now;
            let ledger_plan: Option<&str> = $ledger_plan;
            let member_caveats = $member_caveats;
            #[cfg(all(unix, feature = "rich-tui"))]
            let mount = {
                let mount = step_ledger.display_plan().0;
                startup(crate::cockpit::session::Signal::ProposedPlan(mount));
                mount
            };
            // Members landed part of this plan on a
            // branch: what is left goes to members
            // too, however little it is.
            let landed_part = conversation_mode_states
                .stopped_run()
                .is_some_and(|stopped| stopped.tip.is_some());
            let setting = newt_core::config::shepherd_setting(&cfg);
            let shepherd_at =
                ShepherdAt::for_plan(setting, ledger_now, landed_part, shepherd_host.is_some());
            // Members are offered only when both
            // seats can start on their routes. The
            // operator is told why they are not, before the
            // question, and the plain approval
            // stays available.
            let member_roles = (shepherd_at.at != newt_core::config::AtApproval::Implement)
                .then(|| crate::shepherd_run::seated_on(&cfg, &choice));
            let route = match member_roles {
                Some(Ok(roles)) => PlanApprovalRoute::Flock(Box::new(roles)),
                #[cfg(feature = "rich-tui")]
                Some(Err(_)) if interactive && active_operating_mode != OperatingMode::FullAuto => {
                    crate::seat_picker::repair_before_approval(
                        &cfg,
                        &choice,
                        &ask_surface,
                        &mut |rows| surface.open_panel(PanelMode::Inline(rows)),
                    )
                    .into()
                }
                Some(Err(problem)) => {
                    let problem = newt_core::agentic::shepherd::redact_seat_diagnostic(&problem);
                    print_newt(
                        &format!("{problem} — members are not offered for this plan."),
                        color,
                        verbose,
                    );
                    PlanApprovalRoute::ThisSession
                }
                None => PlanApprovalRoute::ThisSession,
            };
            // The operator is about to approve these
            // commands as well as the steps, so they
            // are shown, quoted, whatever else was.
            if let PlanApprovalRoute::Flock(seated) = &route {
                let (roles, _, routes) = seated.as_ref();
                let default_check = shepherd_host.as_ref().and_then(|host| host.default_check());
                for (seat, route) in [("coder", &routes.coder), ("reviewer", &routes.reviewer)] {
                    let backend = route.name.as_deref().unwrap_or("cli");
                    let model = route.model.as_deref().unwrap_or("backend default model");
                    let line = newt_core::agentic::shepherd::redact_seat_diagnostic(&format!(
                        "Flock {seat} · {backend} · {model}"
                    ));
                    print_newt(&line, color, verbose);
                }
                for line in plan_check_notices(
                    ledger_now,
                    default_check.as_deref(),
                    Some(&roles.coder),
                    active_operating_mode != OperatingMode::FullAuto,
                    // The checklist above names each
                    // command, exactly, under its step.
                    $show_checks,
                )
                .0
                .into_iter()
                .chain(tdd_notice(ledger_now, Some(&roles.coder)))
                {
                    print_newt(&line, color, verbose);
                }
            }
            let (effects, start) = finish_plan_approval(
                $gate,
                PlanApprovalRequest {
                    states: &conversation_mode_states,
                    entry,
                    parent: active_prompt_context.as_ref(),
                    // The turn binding still holds the initiative
                    // captured for this turn.
                    seed: PlanApprovalSeed {
                        exit_guidance: &newt_core::agentic::exit_plan_mode_result(
                            newt_core::initiative::effective_initiative(),
                        ),
                        ledger_plan,
                    },
                    file_limited: ledger_now.target_paths.is_some(),
                    auto_approve: active_operating_mode == OperatingMode::FullAuto,
                    shepherd: shepherd_at,
                },
                route,
                || {
                    let bound = (|| {
                        let (host, parent) = shepherd_host
                            .as_ref()
                            .zip(active_prompt_context.as_ref())
                            .ok_or("The flock checkout requires an active plan.")?;
                        let cwd = worktree_session.task_root(std::path::Path::new(workspace))?;
                        crate::shepherd_run::checkout_for_approval(
                            host.clone(),
                            cwd.as_deref().unwrap_or(&session_cwd),
                            ledger_now,
                            parent,
                            &member_caveats(),
                            conversation_mode_states.stopped_run().as_ref(),
                        )
                    })();
                    if let Ok(checkout) = &bound {
                        print_newt(
                            &format!(
                                "Member checkout: {} @ {}",
                                checkout.host.root(),
                                checkout.start,
                            ),
                            color,
                            verbose,
                        );
                    }
                    bound
                },
                member_caveats,
            );
            #[cfg(all(unix, feature = "rich-tui"))]
            if effects.approved {
                // A shepherded plan can remain clamped while members run.
                // Even automatic approval can precede the first repaint.
                conversation_mode_states
                    .plan
                    .drafting
                    .store(false, std::sync::atomic::Ordering::Release);
                startup(crate::cockpit::session::Signal::ApprovedPlan(mount));
            }
            if let Some(start) = start {
                pending_shepherd = Some(start);
            }
            if effects.switch_to_dev {
                // Same two writes `/mode dev` performs: the process-global
                // session mode the next turn's caveats derive from, and the
                // loop's own mirror of it.
                newt_core::operating_mode::set_session_operating_mode(OperatingMode::Dev);
                active_operating_mode = OperatingMode::Dev;
            }
            if effects.switch_to_chat {
                // #3648: the same two writes `/mode chat` performs.
                newt_core::operating_mode::set_session_operating_mode(OperatingMode::Chat);
                active_operating_mode = OperatingMode::Chat;
            }
            if let Err(error) = effects.apply_abandonment(
                &conversation_mode_states,
                step_ledger,
                conversation_store
                    .as_ref()
                    .map(|store| (store, active_conversation_id.as_str())),
            ) {
                print_newt(
                    &format!("Could not clear the saved plan: {error}"),
                    color,
                    verbose,
                );
            }
            if let Some(queued) = effects.queued {
                pending_plan_turn = Some(queued);
            }
            print_newt(&effects.notice, color, verbose);
            // #3370: `/flock shepherd` in the discussion field ran there; the
            // same plan is asked about again. At the chat prompt the command
            // only changes the setting.
            if let Some(reply) = effects.shepherding {
                print_newt(&reply, color, verbose);
                pending_reapproval = Some(AwaitingApproval {
                    entry,
                    caveats: member_caveats(),
                });
            }
        }};
    }
    let roster = newt_core::agentic::roster::Roster::monotonic();
    #[cfg(all(unix, feature = "rich-tui"))]
    surface.set_agents(crate::session_view::SessionMembers::new(roster.clone()));
    // #3569: durable sub-agents, where the host can confine one.
    let flock = shepherd_host
        .as_ref()
        .and_then(|host| host.flock_launcher())
        .map(|launcher| {
            std::sync::Arc::new(newt_core::agentic::flock::Flock::new(
                roster.clone(),
                launcher,
            ))
        });
    #[cfg(all(unix, feature = "rich-tui"))]
    if let Some(flock) = &flock {
        surface.set_flock(flock.clone());
    }
    // #3772: one inbox for the session. The cockpit offers it what is typed
    // while a turn runs, and each turn's loop drains it every round.
    let steering = std::sync::Arc::new(newt_core::agentic::SessionSteeringInbox::new());
    surface.set_steering(steering.clone());

    // PR4 (#461): the embedded `git` tool. Built once per session and injected
    // into every turn's ChatCtx. It is now ALWAYS advertised — previously it was
    // gated behind a `GitEngine::open` repo probe and vanished in a non-repo
    // workspace, which led agents to hunt for a (non-existent) MCP git tool and
    // conclude they had "no git tool", giving up on committing. The tool carries
    // an `init` op, so it is useful even before a repo exists. The commit author
    // is the resolved AgentIdentity (`newt-agent` User default, overridable).
    let session_identity = newt_core::AgentIdentity::resolve().unwrap_or_default();
    // #1709 family — operator identity for `Co-authored-by:` attribution,
    // resolved ONCE here as an ATOMIC `(name, email)` pair (never the two
    // halves resolved independently). A configured name is never paired with
    // an unrelated host email: an explicitly configured `operator` +
    // `operator_email` pair wins; a configured name with no configured email
    // keeps the name for `Operator:` provenance and emits no email; an
    // unconfigured operator falls to the matched host Git pair. The email is
    // real-or-`None` — never invented — so the finalizer emits an operator
    // `Co-authored-by:` only when one is actually known and the operator is
    // not the primary author. Kept out of the per-turn
    // `CommitAttribution::from_identity` ctor (which stays tool-less) and
    // threaded in here as the caller.
    let (session_operator_name, session_operator_email) = session_identity.operator_identity();
    // #1707/#1709: the session-scoped pending multi-contributor attribution
    // ledger. Every non-read-only tool call that succeeds records the
    // CURRENTLY resolved model here (see `ledger_note_attribution` in
    // newt-core's agent loop) — a `/model`/`/backend`/loadout switch mid-turn
    // therefore ADDS a contributor rather than overwriting the one computed
    // at session start, which is what silently regressed to single-model,
    // frozen-at-boot attribution before this fix.
    let attribution_ledger = std::cell::RefCell::new(
        newt_core::attribution::AttributionLedger::new(session_identity.email.clone()),
    );
    let mut session_git_tool: Option<newt_git::LocalGitTool> = {
        Some(newt_git::LocalGitTool {
            root: std::path::PathBuf::from(workspace),
            author: newt_git::Author {
                name: session_identity.name.clone(),
                email: session_identity.email.clone(),
            },
            // #1709 integration: commit attribution is the canonical, harness-
            // owned [`CommitAttribution`] envelope (active model + harness build
            // + operator/agent identity), finalized into every commit message
            // by `CommitAttribution::finalize_message` via the tool's one
            // shared boundary. Refreshed from the LIVE inference model + the
            // resolved identity at the top of every loop iteration below (the
            // latest practical point before the turn that may commit), so a
            // `/model` switch is reflected in the next commit rather than the
            // one frozen at session boot. `None` here (refreshed immediately
            // below); tests opt out of signing by leaving it `None`.
            attribution: None,
            // #1709 family: the explicit commit-success counter — starts at
            // zero; the `commit`/`amend`/`rebase` arms increment it on a
            // confirmed successful `eng.*` call, and the loop drains it below
            // to clear the ledger ONLY on a real Newt commit (not a `HEAD` diff).
            commit_succeeded: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            // #1709 family: the contributor-consumption cursor — starts at 0,
            // reset to 0 at the top of every loop iteration (below) when the
            // envelope is refreshed from the live model + ledger snapshot.
            contributors_consumed: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            // Refreshed each turn below, so a `/settings git-signing` change
            // applies to the next commit.
            signer: newt_core::commit_signing::session_signer(&session_identity),
            served_model: Default::default(),
        })
    };

    // #1946: cross-run thrash. `RepeatCallGuard` catches an identical repeat
    // WITHIN one run and is strictly stronger there — it refuses the second
    // call rather than commenting on the third. It is also a per-run map, so
    // it resets between turns while the failing command does not. This watch
    // spans turns, which is the half the guard structurally cannot do.
    let mut repeated_failures = newt_core::loop_watch::RepeatedFailureWatch::default();
    macro_rules! manage_mcp {
        () => {
            manage_mcp!(crate::mcp_manager::run)
        };
        ($operation:path) => {{
            reresolve(&mut cfg, color, verbose);
            let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let exit = std::sync::atomic::AtomicBool::new(false);
            let posture = newt_policy::posture::active_posture();
            let mut gate = PromptPermissionGate {
                pending_command_retries: Default::default(),
                ask_surface: Some(&ask_surface),
                #[cfg(feature = "rich-tui")]
                open_panel: terminal_owns_turn.then_some(&open_permission_panel),
                state: &mut permission_state,
                base: operating_mode_caveats(
                    cfg.tool_exposure().read_only,
                    active_operating_mode,
                    conversation_mode_states.plan.is_active(),
                    effective_caveats(cap.caveats(), posture.as_ref()),
                ),
                key_path: key_path.clone(),
                conversation_id: active_conversation_id.clone(),
                log_path: permission_log_path.clone(),
                denials_path: permission_denials_path.clone(),
                config_path: permission_config_path.clone(),
                preset_clamp: operating_mode_permission_clamp(
                    cfg.tool_exposure().read_only,
                    active_operating_mode,
                    conversation_mode_states.plan.is_active(),
                    posture
                        .as_ref()
                        .and_then(ActivePosture::permission_clamp)
                        .cloned(),
                ),
                delegation: cap.delegation(),
                danger: production_danger_table(),
                color,
                verbose,
                authorization_prompts_enabled: prompt_permissions_enabled,
                web_decision_timeout: crate::permissions::WEB_DECISION_TIMEOUT,
                cancel: Some(cancel.as_ref()),
                exit: Some(&exit),
                ask_human: prompt_permission_choice
                    as fn(
                        &newt_core::tty::PromptWindow,
                        &newt_core::interaction_surface::SurfaceInteraction,
                    ) -> PromptChoice,
            };
            if let Err(error) = $operation(
                &mut mcp,
                surface.as_mut(),
                &mut gate,
                crate::mcp_manager::Context {
                    cfg: &cfg,
                    workspace,
                    runtime: &rt,
                    cancel: cancel.clone(),
                    terminal_owns_turn,
                    #[cfg(feature = "rich-tui")]
                    surface_is_rich,
                },
            ) {
                print_newt(&format!("MCP panel unavailable: {error}"), color, verbose);
            }
            if exit.load(std::sync::atomic::Ordering::Relaxed) {
                return Ok(resume_on_exit(
                    conversation_store.as_ref(),
                    active_conversation_id,
                ));
            }
        }};
    }
    surface.set_waker(mcp.login_waker());
    // A completed setup, not a quiet PTY, enables the mounted editor.
    #[cfg(all(unix, feature = "rich-tui"))]
    startup(crate::cockpit::session::Signal::Finish(
        crate::cockpit::session::Phase::Ready,
    ));
    // Send the preview after Finish. PTY output before that message is
    // intentionally collected in the collapsed Initialization entry.
    if let Some(notice) = startup_notice {
        show_resume(notice);
    }
    'session: loop {
        context_recorder.bind(&active_conversation_id);
        if mcp.login_work_ready() {
            manage_mcp!(crate::mcp_manager::finish_logins);
        }
        if devops.as_ref().is_some_and(|panes| {
            active_operating_mode != OperatingMode::DevOps
                || panes.conversation != active_conversation_id
        }) {
            devops = None;
            if active_operating_mode == OperatingMode::DevOps {
                active_operating_mode = OperatingMode::Chat;
                newt_core::operating_mode::set_session_operating_mode(active_operating_mode);
            }
        }
        if let Some(panes) = &mut devops {
            panes.check_watch_route(&choice, &inf_model);
        }
        if let Some(notice) = window_discovery.update(&mut choice, &mut inf_context_window) {
            print_newt(&notice, color, verbose);
        }
        // #1709 integration: refresh the embedded git tool's `CommitAttribution`
        // from the LIVE inference model + the resolved identity before this
        // turn's ChatCtx is built, so whatever commit this turn might make is
        // attributed to the model actually driving it — a `/model` (or
        // `/backend`/loadout) switch since the last commit shows up here, not
        // the value captured at session boot. This is the latest practical
        // construction point: the tool is moved into ChatCtx for the turn
        // right after, and `GitTool::dispatch` (the commit boundary) has no
        // model parameter to read at commit time. The typed value owns all
        // rendering downstream; no caller formats attribution itself.
        if let Some(tool) = session_git_tool.as_mut() {
            let mut ca = newt_core::attribution::CommitAttribution::from_identity(
                &inf_model,
                &session_identity,
            );
            // #1709 family: thread the resolved operator identity through the
            // typed value. `from_identity` keeps its ctor tool-less (config
            // `operator` only); the caller (this loop) applies the host-git
            // fallback for the NAME and supplies the real EMAIL here. The
            // email is real-or-None — never invented — so the finalizer emits
            // an operator `Co-authored-by:` only when one is actually known and
            // the operator is not the primary author.
            ca.operator_name = session_operator_name.clone();
            ca.operator_email = session_operator_email.clone();
            // #1707/#1709 semantic B: snapshot the pending multi-contributor
            // ledger into the envelope here — the latest practical point
            // before the turn that may commit. The ledger holds every model
            // that materially contributed since the last commit (a
            // `/model`/`/backend`/loadout switch ADDS a contributor); the
            // active model driving THIS turn is merged in by the finalizer
            // regardless, so this snapshot + the active-model merge credits
            // every contributor on the one commit. The ledger is cleared on
            // confirmed publication inside the tool loop. The next refresh
            // includes only later work plus conservative active-model credit
            // for native shell calls that may write after committing.
            ca.contributors = attribution_ledger.borrow().contributors().to_vec();
            tool.attribution = Some(ca);
            tool.signer = newt_core::commit_signing::session_signer(
                &newt_core::AgentIdentity::resolve().unwrap_or_default(),
            );
            // #1709 family: reset the contributor-consumption cursor to 0. The
            // envelope above is a FRESH snapshot of the ledger taken at this
            // loop-top, so none of its contributors have been consumed yet by
            // a commit in THIS lifecycle. The cursor advances past credited
            // contributors at each confirmed commit boundary (inside the git
            // tool's `commit`/`amend`/`rebase` arms), so a second commit in
            // the same turn re-credits nobody from the first. Resetting here
            // means a new turn starts unconsumed even if the prior turn left
            // the cursor advanced (e.g. it committed but the end-of-turn
            // drain ran before this refresh).
            tool.contributors_consumed
                .store(0, std::sync::atomic::Ordering::Relaxed);
        }
        // #1668: the ONE preference-pin persistence site. Every operator
        // posture ACTION marked since the last pass — a successful
        // `/backends <name>` / `/model <name>` / `/backend <kind> <model>`, a
        // `/psyche` dial setter, a psyche-panel apply — is drained here, folded
        // into the operator baseline, and merged PER AXIS into the active
        // conversation's stored pin. Draining at the top of the iteration
        // catches every command path uniformly, including the psyche panel's
        // early `continue`, and runs before the next prompt is drawn.
        //
        // Action-scoped on purpose (2026-08-13 review, findings 1/2/3/7): the
        // old per-turn snapshot of session globals could not tell an operator
        // choice from a persona's route or an applied pin's residue, so it
        // recorded "what was ambient when a turn last saved" while claiming to
        // record "what the operator pinned for this conversation".
        if let Err(warning) = persist_preference_actions(
            conversation_store.as_ref(),
            &active_conversation_id,
            &mut pending_preference_actions,
            &mut base_provider,
            &mut base_model,
        ) {
            print_newt(&format!("warning: {warning}"), color, verbose);
        }
        // #1669 PR-A: the ACTIVE tab always names the conversation the session
        // actually holds. Conversation identity changes down many paths —
        // `/resume`, `/new`, persona rotation, roadmap navigation — and each is
        // a conversation switch, not a tab switch: the tab keeps its SessionId
        // and simply comes to hold a different conversation.
        //
        // Reconciled once here rather than at each of those sites, because that
        // enumeration is exactly what #1691 records going stale. A tab switch
        // sets both consistently, so this is a no-op on that path.
        if tabs.active().conversation_id() != active_conversation_id {
            // The uniqueness invariant, asserted where it could break: every
            // path that SELECTS a conversation routes through
            // `adopt_conversation` first, so by the time we get here no other
            // tab can already hold this id. If one does, a new selection path
            // was added without going through the seam — which is the bug this
            // catches, rather than silently pointing two tabs at one row.
            debug_assert!(
                tabs.find_by_conversation(&active_conversation_id)
                    .is_none_or(|i| i == tabs.active_index()),
                "two tabs would hold the same conversation: a conversation-selection \
                 path bypassed tab_switch::adopt_conversation"
            );
            tabs.active_mut().hold_conversation(&active_conversation_id);
        }
        // The input surface can panic (assertion `fd != -1`) when the terminal
        // file descriptor becomes invalid — most commonly from file-descriptor
        // exhaustion after spawning many subprocesses (e.g., `cargo test`
        // with multiple compile workers). Without this guard the panic
        // propagates through a non-unwindable tokio boundary and the process
        // aborts with no useful message.
        //
        // `catch_unwind` catches the panic before it reaches that boundary and
        // converts it into a clean exit. `AssertUnwindSafe` is safe here:
        // the surface's editor state may be inconsistent after a panic, but we
        // immediately `break` out of the loop and drop it rather than
        // continuing to use it.
        // Layer 2: probe for EMFILE before the surface tries to open /dev/tty.
        // Catching the panic (Layer 3 / PR #184) remains as a last resort, but
        // this check fires first and gives a cleaner message when the fd table
        // is already full before reading even starts.
        // #3370: run the members of an approved plan here, in place of reading
        // input. The run leaves the planner exactly one bounded turn.
        // Carry both the approved worktree base and the approved seat routes
        // through launch. The child checks its destination before inference.
        // #3370: `/flock shepherd on|off` changed what approving the unanswered
        // plan does, so its question is asked again here, before any input.
        if let Some(awaiting) = pending_reapproval.take() {
            let ledger_now = newt_core::StepLedger::snapshot(step_ledger);
            let ledger_plan = newt_core::plan_block(step_ledger);
            let mut gate = crate::permissions::QuestionGate(&ask_surface);
            ask_plan_approval!(
                interactive
                    .then_some(&mut gate as &mut dyn newt_policy::permissions::PermissionGate),
                awaiting.entry,
                &ledger_now,
                ledger_plan.as_deref(),
                false,
                || awaiting.caveats.clone(),
            );
            println!();
            continue;
        }
        if let Some(start) = pending_shepherd.take() {
            let (roles, problems, routes) = *start.seated;
            let crate::shepherd_run::ApprovedCheckout {
                host,
                anchor,
                start: commit,
                plan: approved_plan,
            } = start.checkout;
            // The host retains landing checks and the last task worktree across
            // attempts. A new plan for this repository uses those same records.
            let host = last_member_host
                .filter(|last| last.root() == host.root())
                .unwrap_or(host);
            last_member_host = Some(host.clone());
            let run_cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            // The surface treats the run as a turn: Esc and Ctrl-C trip
            // `run_cancel`, which the run relays to every member as a stop.
            surface.turn_started(run_cancel.clone());
            for problem in problems {
                print_newt(&format!("shepherd role {problem}"), color, verbose);
            }
            let tui = cfg.tui.clone().unwrap_or_default();
            let configured = newt_core::config::shepherd_setting(&cfg);
            // A finished member's log goes where every retained output of
            // this session goes, and its line says how to open it.
            #[cfg(feature = "live-spill")]
            let keep_log = |log: &str| {
                use newt_core::agentic::CompletedSpillRenderer as _;
                completed_spills
                    .retain(log)
                    .map(|id| completed_spills.recovery_hint(&id))
            };
            // Without the retained-output feature there is nowhere to keep it.
            #[cfg(not(feature = "live-spill"))]
            let keep_log = |_: &str| None::<String>;
            let deps = crate::shepherd_run::ShepherdDeps {
                approved_plan,
                retain: Some(&keep_log),
                host: std::sync::Arc::clone(&host),
                start_commit: Some(commit),
                roles,
                role_dir: newt_core::Config::user_config_dir().map(|dir| dir.join("personas")),
                roster: &roster,
                ledger: step_ledger,
                attempts: tui.shepherd_attempts,
                cancel: &run_cancel,
                trials: newt_core::agentic::shepherd::trials_path(),
                // Re-read the session override before each step, so turning
                // the setting off stops the run at the next step boundary.
                checks_approved: start.checks_approved,
                base: start.base.clone(),
                task_worktree: tui.shepherd_worktree,
                // Each seat's member starts on its own backend, or on what
                // the session runs now.
                routes,
                still_on: Box::new(move || {
                    std::env::var(newt_core::config::SHEPHERD_ENV)
                        .ok()
                        .as_deref()
                        .and_then(newt_core::config::ShepherdSetting::parse)
                        .unwrap_or(configured)
                        != newt_core::config::ShepherdSetting::Off
                }),
            };
            let mut end = tokio::task::block_in_place(|| {
                rt.block_on(crate::shepherd_run::drive(
                    deps,
                    &start.caveats,
                    &mut |line| {
                        print_newt(&line, color, verbose);
                    },
                ))
            });
            surface.turn_ended();
            print_newt(&end.notice, color, verbose);
            // A run that landed every step leaves a worktree on its branch:
            // the one the publication brokers key on.
            if let Some((path, branch)) = &end.task_worktree {
                worktree_session.record_shepherd_worktree(
                    path,
                    branch,
                    std::path::Path::new(&host.root()),
                );
                if let Some(draft) = host.publication(branch) {
                    if let Some(then) = &mut end.then {
                        if authority.ocap_disabled() {
                            then.push_str(
                                "\nIf opening a PR for this revision, use this prepared body:\n\n",
                            );
                            then.push_str(&draft.body);
                        } else {
                            then.push_str(" If opening a PR, use `gh pr create --title '<title>' --fill` in the task worktree. The harness has prepared the body from the committed diff and recorded checks.");
                        }
                    }
                    worktree_session.record_shepherd_draft(path, branch, draft);
                }
            }
            match end.consult {
                // A step stopped: the planner is handed one bounded turn and
                // stays read-only until a revised plan is approved.
                Some(text) => {
                    conversation_mode_states.set_stopped_run(Some(crate::shepherd_run::Stopped {
                        tip: end.tip,
                        checkout: Some((host.root(), anchor)),
                    }));
                    pending_plan_turn = Some(PendingPlanTurn {
                        text,
                        parent: start.parent,
                        kind: PlanTurnKind::ShepherdReturn,
                    });
                }
                // Every step landed. The planner is asked nothing: the ledger
                // it sees at its next turn shows where each step landed. What
                // approval owed is paid now: the clamp lifts, and `/mode
                // plan` gives way to dev.
                None => {
                    // The main session is then handed one acting turn, so the
                    // rest of the operator's request is not left waiting.
                    pending_plan_turn =
                        finish_run(&conversation_mode_states, end.then, start.parent);
                    if start.entry == newt_core::agentic::PlanEntry::OperatorSelected {
                        newt_core::operating_mode::set_session_operating_mode(OperatingMode::Dev);
                        active_operating_mode = OperatingMode::Dev;
                        print_newt("switched to /mode dev.", color, verbose);
                    }
                }
            }
        }
        let (outcome, mut model_input_origin) = if let Some(retry) = pending_retry.take() {
            // retry technique (2b): run the queued corrective re-prompt as this
            // turn's input instead of reading from the user. The budget was already
            // decremented when it was queued.
            (
                ReadOutcome::Line(retry.text),
                ModelInputOrigin::HarnessRetry {
                    parent: retry.parent,
                },
            )
        } else if let Some(queued) = pending_plan_turn.take() {
            // #2424: run the turn the approval hook queued — the operator's
            // own "discuss" answer, or the harness-authored implementation
            // turn after approval — instead of reading from the operator. A
            // fresh turn: reset the re-prompt budget, matching the
            // web-inject and normal-turn branches below.
            retry_budget = retry_max;
            queued.into_input()
        } else if let Some(injected) = pending_clarification
            .is_none()
            .then(|| {
                // A3/W6: a prompt injected from an ATTACH surface (newt-web) runs
                // as this turn's input. take_injected_prompt is a bounded,
                // NON-BLOCKING store poll — it returns None instantly on an empty
                // inbox, so this never stalls the REPL. A BUSY/store error is
                // swallowed (`.ok()`) so a transient db lock can NEVER kill the
                // session; we simply fall through to the blocking read. Skipped
                // while a clarification is pending so an injection can't orphan
                // the bounded handoff (the row stays queued until it is answered).
                conversation_store.as_ref().and_then(|s| {
                    s.take_injected_prompt(&active_conversation_id)
                        .ok()
                        .flatten()
                })
            })
            .flatten()
        {
            // A fresh turn: reset the re-prompt budget (as the read path does).
            retry_budget = retry_max;
            // Phase 1b (req 3): a web/dock inject is NOT operator keystrokes.
            // Surface its provenance so the operator can see a remote prompt
            // arrived rather than mistake it for something they typed — it still
            // runs as D2 (this session stays the sole writer). Printed through
            // the same line path as every other newt notice, between turns.
            let preview: String = injected.body.chars().take(60).collect();
            let ellipsis = if injected.body.chars().count() > 60 {
                "…"
            } else {
                ""
            };
            print_newt(
                &format!("[web] injected prompt → \"{preview}{ellipsis}\" (runs now; D2)"),
                color,
                verbose,
            );
            (
                ReadOutcome::Line(injected.body),
                ModelInputOrigin::WebInjected {
                    inbox_id: injected.id,
                },
            )
        } else if let Some(flock) = pending_clarification
            .is_none()
            .then(|| {
                // 12b: a verified flock task runs as this turn's input, one at
                // a time, only here at the loop head: busy work is never
                // interrupted and the rest stay queued. Rows that fail their
                // own evidence are refused (and said so) on the way.
                let degraded =
                    crate::tab_switch::degraded_turn_refusal(tabs.active().pin_degraded.as_ref())
                        .is_some();
                conversation_store
                    .as_ref()
                    .map(|s| flock_gate.poll(s, &active_conversation_id, degraded))
            })
            .flatten()
            .and_then(|next| {
                for why in &next.rejected {
                    print_newt(&format!("[flock] task refused: {why}"), color, verbose);
                }
                next.task
            })
        {
            retry_budget = retry_max;
            print_newt(
                &crate::flock_intake::provenance_line(&flock),
                color,
                verbose,
            );
            (
                ReadOutcome::Line(flock.task.body.clone()),
                ModelInputOrigin::FlockTask {
                    task: Box::new(flock),
                },
            )
        } else {
            // A fresh user turn: reset the re-prompt budget for it.
            retry_budget = retry_max;
            // Build the prompt FRESH for this turn so the rich default's
            // timestamp is current; the surface floats it at the bottom while
            // idle and it stays in scrollback (the per-turn log marker) on
            // submit — no region, no cursor games. The EMFILE probe and the
            // panic guard now live inside the surface (returned as `Fatal`).
            // Show the session cwd (its name) in the prompt — `cd` moves it.
            let cwd_display = session_cwd.to_string_lossy();
            // Refresh the rich status header's model @ endpoint each turn (#527)
            // so a mid-session `/model` switch is reflected (no-op for lean).
            // #1671: the session NAME rides the same refresh, so the footer
            // always says which conversation this is — the current title
            // (re-read each turn: /rename and /resume both change it), the
            // short id while untitled, or "ephemeral" with no persistence.
            let session_label = if ephemeral_session {
                "ephemeral".to_string()
            } else {
                conversation_store
                    .as_ref()
                    .and_then(|store| store.title(&active_conversation_id).ok().flatten())
                    .filter(|title| !title.trim().is_empty())
                    .unwrap_or_else(|| {
                        format!(
                            "session #{}",
                            short_conversation_id(&active_conversation_id)
                        )
                    })
            };
            let view = crate::session_view::SessionView::new(
                &inf_model,
                &inf_url,
                token_gauge,
                session_label,
            );
            let prompt = prompt_str(&cwd_display, is_vi, &view.model, footer_on);
            surface.set_runtime_context(view);
            // #2932: the tool profile rides the same refresh, from the same
            // resolved config the turn will read its catalog from.
            surface.set_tool_policy(session_caveats.label(cfg.tool_exposure().status_label()));
            surface.set_background_jobs(
                nav_warmup
                    .as_ref()
                    .map(|warmup| warmup.job.clone())
                    .into_iter()
                    .chain(devops.as_ref().and_then(|panes| panes.watch_job()))
                    .chain(approve.watch_job())
                    .collect(),
            );
            // #1669 PR-B: project the live tabs for the bar, once per loop head
            // beside the runtime context. Labels are computed FRESH from the
            // store here rather than stored on the tab, so a `/rename` shows up
            // on the next prompt and a title can never go stale in the bar.
            #[cfg(feature = "rich-tui")]
            surface.set_tabs(match conversation_store.as_ref() {
                Some(store) => tabs
                    .tabs()
                    .iter()
                    .enumerate()
                    .map(|(i, t)| crate::tab_bar::TabCell {
                        number: i + 1,
                        label: tab_label(store, t.conversation_id()),
                        active: i == tabs.active_index(),
                        degraded: t.pin_degraded.is_some(),
                        // PR-B renders the badge; nothing sets pending-inject
                        // yet. Left false rather than faked, so the bar never
                        // claims work arrived that did not.
                        pending: false,
                    })
                    .collect(),
                // An ephemeral session has no store to title from, and `/tab`
                // refuses there anyway — so there is nothing to draw.
                None => Vec::new(),
            });
            let origin =
                pending_clarification
                    .as_ref()
                    .map_or(ModelInputOrigin::Operator, |pending| {
                        ModelInputOrigin::OperatorContinuation {
                            parent: pending.parent.clone(),
                        }
                    });
            // The human has the floor: not "blocked", just waiting.
            newt_core::lifecycle::emit(newt_core::lifecycle::LifecycleEvent::Waiting);
            // #2524 item 7: while a clarification is pending, the very next
            // read IS the operator's answer to it — route through the
            // composed surface method so RichTUI can draw it inside modal
            // chrome instead of scrollback. Every other surface's default
            // reproduces today's print-then-read exactly (see
            // `InputSurface::present_clarification`'s doc).
            let asked = pending_clarification
                .as_ref()
                .and_then(|pending| pending.intake.next_clarification());
            let outcome = match asked {
                Some(asked) => surface.present_clarification(
                    &asked.text,
                    &asked.options,
                    &prompt,
                    color,
                    verbose,
                )?,
                None => surface.read_line(&prompt)?,
            };
            (outcome, origin)
        };
        match outcome {
            // #1669 16.3: a keyboard tab motion (`gt`/`gT`/`{count}gt`). The
            // terminal recognised the gesture; the session owns the tabs, so
            // it lands here and goes through the SAME dispatch `/tab` uses.
            //
            // The surface refusal is re-checked rather than assumed: the keys
            // only exist on the rich surface, but an ephemeral session has no
            // store to switch within, and that is a runtime fact.
            ReadOutcome::Tab(action) => {
                let refusal = crate::tab_switch::tab_surface_refusal(
                    surface_is_rich,
                    ephemeral_session,
                    conversation_store.is_some(),
                );
                match (refusal, conversation_store.as_ref()) {
                    (Some(why), _) => print_newt(why, color, verbose),
                    (None, None) => {
                        unreachable!("tab_surface_refusal returns Some when there is no store")
                    }
                    (None, Some(store)) => {
                        apply_tab!(action, store);
                    }
                }
                println!();
                continue;
            }
            ReadOutcome::Line(line) => {
                let task = operator_task(&line);
                let pane_intent = newt_core::operating_mode::PaneIntent::for_pane(
                    &task,
                    devops.as_ref().is_some_and(|p| p.driving),
                );
                if task.is_empty() {
                    // An empty answer (Esc in the dialog) leaves the question
                    // open and returns to chat. It used to put the same
                    // dialog straight back: no way out but `/new`.
                    if let Some(notice) = leave_pending_clarification(&mut pending_clarification) {
                        print_newt(notice, color, verbose);
                        println!();
                    }
                    continue;
                }
                // NOTE: `TurnStarted` is NOT emitted here. A non-empty line is
                // not yet a turn — it may still be intercepted as a `!shell`
                // escape, a `/command`, `exit`, or a help request below, and
                // none of those is a model turn (review req: Working must mean
                // a REAL inference turn). The emission lives in the final
                // model-input `else` branch, past every interception.
                model_input_origin = upgrade_origin_for_interrupted_objective(
                    model_input_origin,
                    &task,
                    interrupted_objective.as_ref(),
                    active_prompt_context.as_ref(),
                );
                let herd_owner =
                    newt_core::agentic::flock::Owner::new(workspace, &active_conversation_id).ok();
                let herd_enabled = crate::herding::enabled(
                    &newt_core::ExposureSettings::from(cfg.tool_exposure())
                        .for_operating_mode(active_operating_mode),
                    crate::settings_form::shepherding() == newt_core::config::ShepherdSetting::On,
                    terminal_owns_turn
                        && model_input_origin.is_operator()
                        && flock.is_some()
                        && active_operating_mode != OperatingMode::Plan,
                );
                if model_input_origin.is_operator() {
                    surface.add_history(&task);
                }
                println!();
                // `! <cmd>` — human-only host shell-escape (interactive, inherited
                // stdio: prompts + browser SAML work). Intercepted before the
                // slash/chat paths; the model can never reach this. When disabled
                // via `[tui] allow_bang_escape = false`, the line is caught and
                // refused with a notice — never silently sent to the model.
                //
                // Detect + run from the RAW line, not `task`: `task` collapsed
                // each `\`+newline to a bare newline, but the shell should do its
                // own line-continuation, so a multi-line `! cmd \` joins into one
                // command (`$SHELL -c` sees the backslash-newline intact).
                let human_bang = if model_input_origin.is_operator() {
                    bang_command(line.trim())
                } else {
                    None
                };
                if let Some(rest) = human_bang {
                    if bang_escape_enabled {
                        operator_commands_untold += 1;
                        if let Err(error) = surface.run_bang_escape(rest, color, verbose) {
                            print_newt(
                                &format!("! terminal handoff failed: {error}"),
                                color,
                                verbose,
                            );
                        }
                    } else {
                        print_newt(
                            "! bang-escape is disabled ([tui] allow_bang_escape = false)",
                            color,
                            verbose,
                        );
                    }
                    println!();
                    continue;
                }
                let accepted;
                if model_input_origin.is_operator()
                    && task.starts_with('/')
                    && !line_answers_pending_clarification(&task, pending_clarification.is_some())
                {
                    // Per-command help, intercepted before ANY command runs so
                    // every command answers `--help`/`-h`/`help` (and `/help
                    // <cmd>`) uniformly — even the ones handled inline below.
                    // A bare `/help` falls through to the full command list.
                    let typed = slash_parts(&task);
                    if let Some(message) = crate::approve::unavailable(typed.0, in_herdr) {
                        print_newt(&message, color, verbose);
                        continue;
                    }
                    if let Some(topic) = help_request(&task) {
                        print_command_help(&topic, color, verbose, markdown_enabled(&cfg, color));
                        println!();
                        continue;
                    }
                    // Only operator-origin input reaches this branch. The form
                    // edits an immutable next-launch candidate, never the live
                    // capability or the model's tool surface.
                    macro_rules! manage_workspaces {
                        () => {{
                            let result = (|| -> anyhow::Result<Vec<String>> {
                                anyhow::ensure!(workspace_settings.protection.is_some(),
                                    "{}", workspace_settings.unavailable.as_deref().unwrap_or("workspace settings were not protected at startup"));
                                let recalled = permission_state.recalled_caveats(cap.caveats(), cap.delegation().map(|d| d.caveats()))?;
                                let posture = newt_policy::posture::active_posture();
                                let active = operating_mode_caveats(
                                    cfg.tool_exposure().read_only,
                                    active_operating_mode,
                                    conversation_mode_states.plan.is_active(),
                                    meet_persona_caveats(effective_caveats(&recalled, posture.as_ref()), active_persona.as_ref()),
                                );
                                let (active, _) = session_caveats.for_turn(workspace, &cfg, active);
                                let permissions = resolve_tui(&cfg).map(|tui| tui.permissions).unwrap_or_default();
                                let mut additional = vec![
                                    "Explicit launch grants and separate permanent approvals are independent of saved profiles.".to_owned(),
                                    "Operating modes and inherited delegation may further narrow this authority.".to_owned(),
                                ];
                                additional.extend(newt_core::ocap_store::approved_grants(&permission_state.ocap_policy).iter()
                                    .map(|(kind, target)| format!("Signed OCAP approval: {} {}", kind.as_str(), serde_json::to_string(target).unwrap_or_default())));
                                if newt_core::launch_authority::current().workspace_access() {
                                    additional.push("This launch's --workspace-access overrides the saved command preset for this session only.".to_owned());
                                }
                                let validate = |root: &std::path::Path, profile: &newt_core::durable_grants::WorkspaceProfile| {
                                    workspace_settings.validate_candidate(root, profile, &permissions)
                                };
                                crate::workspace_settings::run(crate::workspace_settings::WorkspaceSettingsContext {
                                    workspace: std::path::Path::new(workspace), current_dir: &session_cwd,
                                    active: &active, permissions: &permissions,
                                    config_path: workspace_settings.config_path.as_deref(), key_path: workspace_settings.key_path.as_deref(),
                                    interactive_operator: interactive, additional_access: &additional, validate: &validate,
                                }, &ask_surface).map_err(anyhow::Error::msg)
                            })();
                            match result {
                                Ok(lines) => for line in lines { print_newt(&line, color, verbose); },
                                Err(error) => print_newt(&format!("Workspace settings: {error:#}"), color, verbose),
                            }
                        }};
                    }
                    if crate::workspace_settings::requested(&task) {
                        manage_workspaces!();
                        surface.save_history();
                        println!();
                        continue;
                    }
                    // #2009 PR3: `/status <topic>` is the canonical name for
                    // eight reads that used to be eight top-level verbs.
                    // Rewriting the line HERE — before any arm sees it, and
                    // after the `--help` intercept above so `/status models
                    // --help` still reaches the help for `/models` — means the
                    // topic and the retired verb run the same code, because
                    // they ARE the same line by the time anything matches on
                    // it. A second renderer per topic is the sprawl this cut
                    // exists to remove.
                    if let Some(pointer) = crate::status_topics::retired_typed_read(&task) {
                        print_newt(&pointer, color, verbose);
                        println!();
                        continue;
                    }
                    // #3571: `/settings permissions allow` and `… decisions
                    // reopen` are line doors onto the `/allow` and `/undo-lock`
                    // arms below, rewritten here for the same reason.
                    let routed = crate::status_topics::settings_door(&task)
                        .map(crate::status_topics::Route::Topic)
                        .unwrap_or_else(|| crate::status_topics::route(&task));
                    let task = match routed {
                        crate::status_topics::Route::Topic(rewritten) => {
                            std::borrow::Cow::Owned(rewritten)
                        }
                        crate::status_topics::Route::Unknown(topic) => {
                            print_newt(
                                &crate::status_topics::unknown_topic_message(&topic),
                                color,
                                verbose,
                            );
                            println!();
                            continue;
                        }
                        crate::status_topics::Route::Passthrough => {
                            std::borrow::Cow::Borrowed(task.as_str())
                        }
                    };
                    let task = task.as_ref();
                    // `/cd [dir]` — move the session working dir (shown in the
                    // prompt), confined below the start dir; bare `/cd` returns to
                    // the root. Handled here, not in `dispatch_slash`, because it
                    // mutates `session_cwd`. This is the ONE navigation command:
                    // #1096 retired the bare `cd`/`pwd`/`ls`/`rm`/… verbs, so bare
                    // text is now a message to the model (like Claude Code) and
                    // `!` runs the shell explicitly (`!pwd`, `!ls`, `!rm x`).
                    if let Some(arg) = cd_command(task) {
                        run_cd(arg, &mut session_cwd, workspace, color, verbose);
                        println!();
                        continue;
                    }
                    // `/mcp` — MCP management surface (#1149 + session mute):
                    // status table, session on/off (instant catalog filter), and
                    // durable enable/disable (config writeback). Handled here
                    // because it needs the live `mcp` instance.
                    {
                        let w = task.trim_start_matches('/');
                        let (c, rest) = w
                            .split_once(char::is_whitespace)
                            .map_or((w, ""), |(a, b)| (a, b.trim()));
                        let (c, rest) = if c == "auth" && rest.is_empty() {
                            ("mcp", "auth")
                        } else {
                            (c, rest)
                        };
                        if c == "mcp" {
                            let (verb, name) = rest
                                .split_once(char::is_whitespace)
                                .map_or((rest, ""), |(a, b)| (a, b.trim()));
                            match (verb, name) {
                                ("", _) => {
                                    #[cfg(feature = "rich-tui")]
                                    if std::io::IsTerminal::is_terminal(&std::io::stdout()) {
                                        manage_mcp!();
                                        surface.save_history();
                                        continue;
                                    }
                                    // #2009 PR10a2: one rendering, in
                                    // `McpState::status_lines`, so the verb
                                    // and the cockpit's MCP view cannot
                                    // disagree about whether a server is muted.
                                    let mut lines = mcp
                                        .status_lines(|n| {
                                            newt_core::Config::mcp_toggle_refusal(n, true)
                                        })
                                        .into_iter();
                                    if let Some(first) = lines.next() {
                                        print_newt(&first, color, verbose);
                                    }
                                    for line in lines {
                                        println!("{line}");
                                    }
                                    if !mcp.statuses.is_empty() {
                                        print_newt(
                                            "usage: /mcp [on|off|enable|disable|auth|login-all|cancel|cancel-batch] [name]",
                                            color,
                                            verbose,
                                        );
                                    }
                                }
                                // Session-scoped mute — tools leave the catalog
                                // immediately; connection stays for instant /mcp on.
                                ("off", "") => {
                                    let muted = mcp.mute_all();
                                    if muted.is_empty() {
                                        print_newt("no connected MCP servers to mute", color, verbose);
                                    } else {
                                        print_newt(
                                            &format!(
                                                "muted {} — tools removed from this session (still connected; /mcp on to restore)",
                                                muted.join(", ")
                                            ),
                                            color,
                                            verbose,
                                        );
                                    }
                                }
                                ("off", n) if !n.is_empty() => {
                                    if mcp.mute(n) {
                                        print_newt(
                                            &format!(
                                                "{n} muted — tools removed from this session (still connected; /mcp on {n})"
                                            ),
                                            color,
                                            verbose,
                                        );
                                    } else {
                                        print_newt(
                                            &format!(
                                                "no connected MCP server `{n}` — try /mcp for status"
                                            ),
                                            color,
                                            verbose,
                                        );
                                    }
                                }
                                ("on", "") => {
                                    let unmuted = mcp.unmute_all();
                                    if unmuted.is_empty() {
                                        print_newt(
                                            "no servers were muted by /mcp off — /mcp on <name> gives one model access",
                                            color,
                                            verbose,
                                        );
                                    } else {
                                        print_newt(
                                            &format!(
                                                "unmuted {} — tools restored this session",
                                                unmuted.join(", ")
                                            ),
                                            color,
                                            verbose,
                                        );
                                    }
                                }
                                ("on", n) if !n.is_empty() => {
                                    if mcp.unmute(n) {
                                        print_newt(
                                            &format!("{n} unmuted — tools restored this session"),
                                            color,
                                            verbose,
                                        );
                                    } else {
                                        print_newt(
                                            &crate::mcp::Mcp::not_connected(
                                                n,
                                                newt_core::Config::mcp_toggle_refusal(n, true),
                                            ),
                                            color,
                                            verbose,
                                        );
                                    }
                                }
                                ("enable", n) | ("disable", n) if !n.is_empty() => {
                                    let on = verb == "enable";
                                    if !on {
                                        mcp.cancel_login(n);
                                    }
                                    match newt_core::Config::set_mcp_server_enabled(n, on) {
                                        Ok(path) if on => print_newt(
                                            &format!(
                                                "{n} enabled in {} — choose Reconnect in /settings → MCP, or `/mcp on {n}` if already connected.",
                                                path.display()
                                            ),
                                            color,
                                            verbose,
                                        ),
                                        Ok(path) => {
                                            // Drop the live server immediately (#1149):
                                            // its tools vanish from the surface now.
                                            mcp.drop_server(n);
                                            for st in &mut mcp.statuses {
                                                if st.0 == n {
                                                    st.1 = crate::mcp::McpStatus::Disabled;
                                                }
                                            }
                                            print_newt(
                                                &format!("{n} disabled in {} — tools removed from this session", path.display()),
                                                color,
                                                verbose,
                                            );
                                        }
                                        Err(e) => print_newt(&format!("mcp {verb}: {e}"), color, verbose),
                                    }
                                }
                                // #3028: sign in to every server that needs it.
                                ("cancel-batch", "") => {
                                    let summary = mcp.stop_auth_batch().unwrap_or_else(|| "No MCP sign-in batch is running.".into());
                                    print_newt(&summary, color, verbose);
                                }
                                ("cancel", n) if !n.is_empty() => {
                                    let message = if mcp.cancel_login(n) {
                                        format!("Cancelling sign-in for {n}.")
                                    } else {
                                        format!("No pending sign-in for {n}.")
                                    };
                                    print_newt(&message, color, verbose);
                                }
                                ("login-all", "") => {
                                    #[cfg(feature = "rich-tui")]
                                    {
                                        manage_mcp!(crate::mcp_manager::login_all);
                                    }
                                    #[cfg(not(feature = "rich-tui"))]
                                    print_newt(
                                        "run `newt auth --all` in a shell to sign in, then relaunch",
                                        color,
                                        verbose,
                                    );
                                }
                                ("auth", "") => manage_mcp!(crate::mcp_auth::run),
                                ("auth", n) if !n.is_empty() => print_newt(
                                    &format!("run `newt auth {n}` in a shell to (re)authenticate, then relaunch"),
                                    color,
                                    verbose,
                                ),
                                _ => print_newt(
                                    "usage: /mcp [on|off|enable|disable|auth|login-all|cancel|cancel-batch] [name]\n  on/off = this session (instant); enable/disable = config (durable)",
                                    color,
                                    verbose,
                                ),
                            }
                            println!();
                            continue;
                        }
                    }
                    // Commands that need direct access to `memory` are handled here
                    // before delegating to the generic slash dispatcher.
                    if task.trim_start_matches('/').starts_with("memory") {
                        let usage = memory.usage();
                        if usage.is_empty() {
                            print_newt("No memory usage data available.", color, verbose);
                        } else {
                            print_newt("Context window usage:", color, verbose);
                            for (label, cur, max) in &usage {
                                let pct = if *max > 0 { cur * 100 / max } else { 0 };
                                println!("  {label}: {cur}/{max}  ({pct}%)");
                            }
                        }
                        // Anti-thrash visibility (Step 18.6, #247): read-only
                        // surfacing of the session compression counters.
                        print_newt("Compression:", color, verbose);
                        println!("{}", memory_compress_section(&compress_state.counters()));
                        println!();
                        continue;
                    }
                    // 13e: `/asks` and `/answer` (verified flock asks; the signer
                    // is a separate process). Operator-only, behind `flock`.
                    #[cfg(feature = "flock")]
                    {
                        // lines shown before a blocking send go out at once
                        let mut printed = false;
                        let mut show = |line: &str| {
                            if printed {
                                println!("{line}");
                            } else {
                                print_newt(line, color, verbose);
                                printed = true;
                            }
                            let _ = std::io::Write::flush(&mut std::io::stdout());
                        };
                        if let Some(lines) = crate::flock_ui::command(
                            model_input_origin.is_operator(),
                            task,
                            crate::flock_ui::installed(),
                            &mut show,
                        ) {
                            let mut it = lines.into_iter();
                            if !printed {
                                if let Some(first) = it.next() {
                                    print_newt(&first, color, verbose);
                                }
                            }
                            for line in it {
                                println!("{line}");
                            }
                            println!();
                            continue;
                        }
                    }
                    let slash_body = task.trim_start_matches('/');
                    if slash_body == "doctor" {
                        if inf_kind != newt_core::BackendKind::Openai
                            || choice.api != newt_core::OpenAiApi::ChatCompletions
                            || inf_model.trim().is_empty()
                        {
                            print_newt("No active Chat Completions model. Run newt doctor for all backends.", color, verbose);
                        } else {
                            let diagnosis =
                                rt.block_on(newt_core::backend_probe::diagnose_chat_counter(
                                    &inf_url,
                                    &inf_model,
                                    inf_key.as_deref(),
                                    choice.capability_decision().chat_completions(),
                                ));
                            print_newt(&diagnosis.to_string(), color, verbose);
                            if diagnosis.can_use_local_estimate() {
                                print_newt(
                                    "Run newt doctor --fix in a terminal to review this change.",
                                    color,
                                    verbose,
                                );
                            }
                        }
                        println!();
                        continue;
                    }
                    // #1030: `/status` / `/info` quick state surfaces.
                    if slash_body == "status" || slash_body == "info" {
                        let mut lines = vec![
                            format!("workspace: {workspace}"),
                            format!("conversation: {active_conversation_id}"),
                            format!("backend: {inf_model} @ {inf_url} ({})", inf_kind.label()),
                            format!(
                                "prompt permissions: {}",
                                if prompt_permissions_enabled {
                                    "ON"
                                } else {
                                    "OFF"
                                }
                            ),
                        ];
                        if slash_body == "info" {
                            lines.push(format!("newt version: {VERSION}"));
                            if surface_is_rich {
                                lines.push(format!(
                                    "keyboard: {}",
                                    newt_core::tty::input::keyboard_tier()
                                ));
                            }
                            lines.push(format!("active mode: {}", active_operating_mode.as_str()));
                            lines.push(format!(
                                "active posture: {}",
                                newt_policy::posture::active_posture()
                                    .as_ref()
                                    .map_or("off", |p| p.name.as_str())
                            ));
                            if let Some(path) = permission_log_path.as_deref() {
                                lines.push(format!("permission log: {}", path.display()));
                            }
                        }
                        let mut it = lines.into_iter();
                        if let Some(first) = it.next() {
                            print_newt(&first, color, verbose);
                        }
                        for line in it {
                            println!("{line}");
                        }
                        println!();
                        continue;
                    }
                    // `/byline` — show the operator (and the model) the exact
                    // `Co-authored-by:` block the next commit would carry.
                    // Read-only. Rendered by the SAME finalizer the commit
                    // path runs, over the live envelope this loop refreshes,
                    // so it cannot show a shape a commit would not produce —
                    // and so a model can check its credit instead of guessing
                    // one and hand-writing it.
                    if slash_body == "byline" {
                        print_newt("the next commit would be signed:", color, verbose);
                        match session_git_tool
                            .as_ref()
                            .and_then(|t| t.attribution.as_ref())
                        {
                            Some(ca) => {
                                for line in ca.byline(&ca.contributors) {
                                    println!("  {line}");
                                }
                            }
                            // No envelope means no commit path is armed yet;
                            // say so rather than rendering a plausible guess.
                            None => println!("  (no commit identity resolved yet)"),
                        }
                        println!();
                        continue;
                    }
                    if slash_body == "docs" {
                        print_newt("docs and help:", color, verbose);
                        println!("  https://github.com/Gilamonster-Foundation/newt-agent");
                        println!("  https://github.com/Gilamonster-Foundation/newt-agent/blob/main/README.md");
                        println!("  https://github.com/Gilamonster-Foundation/newt-agent/issues");
                        println!(
                            "  https://github.com/Gilamonster-Foundation/newt-agent/tree/main/docs"
                        );
                        println!("  /help (command list) · /help <cmd> (command detail)");
                        println!();
                        continue;
                    }
                    // req 7: the operator's dock kill-switch. `/dock disable`
                    // writes the `dock-exposure-disabled` marker in the config
                    // dir that the co-located newt-web + its mesh responder both
                    // check fail-closed, forcibly undocking THIS box from every
                    // remote hub at once. `/dock status` reports the switch and
                    // the signed approved-dock registry.
                    if slash_body == "dock" || slash_body.starts_with("dock ") {
                        let sub = slash_body.strip_prefix("dock").unwrap_or("").trim();
                        let cfg_dir = newt_core::Config::user_config_dir();
                        let marker = cfg_dir.as_ref().map(|d| d.join("dock-exposure-disabled"));
                        match sub {
                            "disable" | "off" => match marker.as_ref() {
                                Some(m) => match std::fs::write(m, b"") {
                                    Ok(()) => {
                                        // #2085 PR-E2: the security
                                        // kill-switch, journalled ONLY when it
                                        // actually moved — a failed write that
                                        // left docking open must not leave a
                                        // record saying it was shut.
                                        crate::event_receipt::dock_switched(sub);
                                        print_newt(
                                            "remote HTMX docking DISABLED — every hub is forcibly undocked (fail-closed until `/dock enable`)",
                                            color,
                                            verbose,
                                        );
                                    }
                                    Err(e) => print_newt(
                                        &format!("could not disable docking: {e}"),
                                        color,
                                        verbose,
                                    ),
                                },
                                None => print_newt(
                                    "no config dir; cannot set the dock kill-switch",
                                    color,
                                    verbose,
                                ),
                            },
                            "enable" | "on" => {
                                if let Some(m) = marker.as_ref() {
                                    let _ = std::fs::remove_file(m);
                                    // The other direction is a `Grant`, and it
                                    // is journalled for the same reason: a
                                    // switch recorded only when it shuts reads
                                    // as still shut forever.
                                    crate::event_receipt::dock_switched(sub);
                                }
                                print_newt(
                                    "remote HTMX docking re-enabled — approved hubs may dock again",
                                    color,
                                    verbose,
                                );
                            }
                            "status" | "" => {
                                let disabled =
                                    marker.as_ref().is_some_and(|m| m.exists());
                                print_newt(
                                    &format!(
                                        "remote HTMX docking: {}",
                                        if disabled {
                                            "DISABLED (kill-switch on)"
                                        } else {
                                            "enabled"
                                        }
                                    ),
                                    color,
                                    verbose,
                                );
                                if let (Some(dir), Some(cfg)) =
                                    (cfg_dir.as_ref(), newt_core::Config::user_config_path())
                                {
                                    let identity = dir.join("identity.pem");
                                    let (reg, _warn) =
                                        newt_core::dock_registry::load_docks_with_identity(
                                            &cfg, &identity,
                                        );
                                    let live = reg.live();
                                    if live.is_empty() {
                                        println!(
                                            "  approved peers: none (approve with `newt dock approve`)"
                                        );
                                    } else {
                                        println!("  approved peers:");
                                        for d in live {
                                            println!(
                                                "    {} ({}…) {}",
                                                d.peer_label,
                                                &d.peer_agent_fingerprint
                                                    [..12.min(d.peer_agent_fingerprint.len())],
                                                d.scope.as_wire()
                                            );
                                        }
                                    }
                                    println!("  durable revoke: `newt dock revoke-all`");
                                }
                            }
                            other => print_newt(
                                &format!(
                                    "unknown /dock subcommand `{other}` — try disable | enable | status"
                                ),
                                color,
                                verbose,
                            ),
                        }
                        println!();
                        continue;
                    }
                    // #2679: propose a durable `approve.toml` from this session's
                    // flight-recorder capture. Session-scoped — only the caveats
                    // recorded under THIS session survive, so a shared capture
                    // never mixes one session's observed authority with another's.
                    if slash_body == "ocap" || slash_body.starts_with("ocap ") {
                        let save = match crate::parse_ocap_command(slash_body) {
                            Some(crate::OcapCommand::Propose { save }) => save,
                            Some(crate::OcapCommand::Audit) => {
                                let holders = crate::ocap_audit::holders(
                                    mcp.has_stdio_server(),
                                    flock.as_ref().is_some_and(|f| !f.list().is_empty()),
                                );
                                #[cfg(feature = "rich-tui")]
                                let lines = crate::ocap_audit::lines(
                                    &mut permission_state,
                                    &crate::ocap_audit::Journal {
                                        path: permission_log_path.as_deref(),
                                        conversation: &active_conversation_id,
                                    },
                                    &crate::ocap_audit::Session {
                                        holders,
                                        base: cap.caveats(),
                                        ceiling: cap.delegation().map(|d| d.caveats()),
                                    },
                                    interactive,
                                    &ask_surface,
                                    |height| surface.open_panel(PanelMode::Inline(height)),
                                );
                                #[cfg(not(feature = "rich-tui"))]
                                let lines =
                                    crate::ocap_audit::lines(&permission_state, holders.as_ref());
                                for line in lines {
                                    print_newt(&line, color, verbose);
                                }
                                println!();
                                continue;
                            }
                            None => {
                                print_newt(crate::OCAP_USAGE, color, verbose);
                                println!();
                                continue;
                            }
                        };
                        let _ = &active_conversation_id;
                        let user_config = newt_core::Config::user_config_path();
                        let config_path = user_config.as_deref();
                        let session = newt_core::lifecycle::active_session();
                        let lines = match crate::ocap_propose_command_lines(
                            None,
                            config_path,
                            save,
                            session.as_deref(),
                        ) {
                            Ok(lines) => lines,
                            Err(error) => {
                                print_newt(&error.to_string(), color, verbose);
                                println!();
                                continue;
                            }
                        };
                        for line in lines {
                            println!("{line}");
                        }
                        println!();
                        continue;
                    }
                    if slash_body == "permissions worktree-lift" {
                        worktree_session.lift();
                        print_newt("Worktree write restriction lifted for this task; ordinary permissions still apply.", color, verbose);
                        continue;
                    }
                    // #263: review surface for prompted permission decisions.
                    // Read-only by design — promoting an allow to a durable
                    // grant is a human editing [tui.permissions] in config.
                    if slash_body == "permissions"
                        || slash_body == "allow"
                        || slash_body.starts_with("permissions ")
                        || slash_body.starts_with("allow ")
                    {
                        let perm_tail = if let Some(tail) = slash_body.strip_prefix("permissions") {
                            tail.trim()
                        } else if let Some(tail) = slash_body.strip_prefix("allow") {
                            tail.trim()
                        } else {
                            ""
                        };
                        if let Some(tail) = perm_tail.strip_prefix("audit") {
                            let tail = tail.trim();
                            let limit = if tail.is_empty() {
                                50
                            } else {
                                match tail.parse::<usize>() {
                                    Ok(n) => n,
                                    Err(_) => {
                                        print_newt(
                                            "usage: /permissions audit [N] (N must be an integer)",
                                            color,
                                            verbose,
                                        );
                                        println!();
                                        continue;
                                    }
                                }
                            };
                            match permission_log_path.as_deref() {
                                Some(path) => {
                                    let mut lines = permission_audit_lines(path, limit).into_iter();
                                    if let Some(first) = lines.next() {
                                        print_newt(&first, color, verbose);
                                    }
                                    for line in lines {
                                        println!("{line}");
                                    }
                                    if perm_tail.trim() == "audit" {
                                        print_newt(
                                            "showing newest 50 (default). use /permissions audit N",
                                            color,
                                            verbose,
                                        );
                                    }
                                }
                                None => print_newt(
                                    "permission log not configured for this session yet",
                                    color,
                                    verbose,
                                ),
                            }
                            println!();
                            continue;
                        }
                        if perm_tail == "save" {
                            let posture = newt_policy::posture::active_posture();
                            let result = if interactive {
                                crate::permissions::PermissionWorkflow {
                                    state: &mut permission_state,
                                    config_path: permission_config_path.as_deref(),
                                    key_path: key_path.as_deref(),
                                    workspace: std::path::Path::new(workspace),
                                    preset: posture
                                        .as_ref()
                                        .and_then(ActivePosture::permission_clamp),
                                    ceiling: cap.delegation().map(|d| d.caveats()),
                                }
                                .promote(&ask_surface)
                            } else {
                                Err("Saving permissions requires interactive operator confirmation.".into())
                            };
                            print_newt(
                                &result.unwrap_or_else(|error| {
                                    format!("Permission save failed: {error}")
                                }),
                                color,
                                verbose,
                            );
                            println!();
                            continue;
                        }
                        if !perm_tail.is_empty() {
                            print_newt("usage: /permissions [save | audit N]", color, verbose);
                            println!();
                            continue;
                        }
                        let status = permissions_command_lines(
                            &permission_state,
                            prompt_permissions_enabled,
                            permission_log_path.as_deref(),
                            // #307: surface the active posture's preset clamp.
                            newt_policy::posture::active_posture().as_ref(),
                        );
                        // #2009 PR10a / #1979: bare `/permissions` on a rich
                        // TTY opens the chooser, the way `/backends` does. It
                        // renders THESE lines — the verb's own words plus the
                        // audit tail — so the panel and the command cannot
                        // disagree about what the posture is.
                        //
                        // Gated on a real terminal: §3.3's rule is that reads
                        // PRINT on a pipe and never open, so the text path
                        // below still serves `newt solve`, the eval harness
                        // and wyvern unchanged.
                        #[cfg(feature = "rich-tui")]
                        if perm_tail.is_empty()
                            && std::io::IsTerminal::is_terminal(&std::io::stdout())
                        {
                            let posture = newt_policy::posture::active_posture();
                            let mut workflow = crate::permissions::PermissionWorkflow {
                                state: &mut permission_state,
                                config_path: permission_config_path.as_deref(),
                                key_path: key_path.as_deref(),
                                workspace: std::path::Path::new(workspace),
                                preset: posture.as_ref().and_then(ActivePosture::permission_clamp),
                                ceiling: cap.delegation().map(|d| d.caveats()),
                            };
                            match workflow.run_panel(
                                &ask_surface,
                                |height| surface.open_panel(PanelMode::Inline(height)),
                                |state| {
                                    crate::permission_panel_lines(
                                        state,
                                        prompt_permissions_enabled,
                                        permission_log_path.as_deref(),
                                        posture.as_ref(),
                                    )
                                },
                            ) {
                                Ok(messages) => {
                                    for message in messages {
                                        print_newt(&message, color, verbose);
                                    }
                                }
                                Err(e) => print_newt(
                                    &format!("permissions panel error: {e}"),
                                    color,
                                    verbose,
                                ),
                            }
                            reresolve(&mut cfg, color, verbose);
                            surface.save_history();
                            println!();
                            continue;
                        }
                        let mut lines = status.into_iter();
                        if let Some(first) = lines.next() {
                            print_newt(&first, color, verbose);
                        }
                        for line in lines {
                            println!("{line}");
                        }
                        println!();
                        continue;
                    }
                    let slash_command = task.trim_start_matches('/');
                    // #1749: reopen a decision the harness authorized on its
                    // own. This reverses ONLY model adjudication — an operator
                    // answer is not something the harness may discard.
                    if slash_command == "undo-lock" || slash_command.starts_with("undo-lock ") {
                        let arg = slash_command.strip_prefix("undo-lock").unwrap_or("").trim();
                        let ordinal = arg.parse::<usize>().ok();
                        match (ordinal, last_adjudicated.take()) {
                            (Some(ordinal), Some(previous)) => {
                                match previous.intake.undo_lock(ordinal) {
                                    Some(reopened) => {
                                        // #2085 PR-E2: a decision the harness
                                        // adjudicated for itself has been
                                        // handed back to the operator. Recorded
                                        // only on the arm that actually
                                        // reopened one — a bad ordinal changes
                                        // nothing and journals nothing.
                                        crate::event_receipt::decision_reopened(
                                            &active_conversation_id,
                                            ordinal,
                                        );
                                        // #2524 item 7: the batch is no
                                        // longer printed here — the very next
                                        // read (top of loop) is the operator's
                                        // answer to it, so it goes through
                                        // `present_clarification` instead,
                                        // which shows the SAME batch text.
                                        pending_clarification = Some(PendingClarification {
                                            parent: previous.parent,
                                            intake: reopened,
                                        });
                                    }
                                    None => {
                                        last_adjudicated = Some(previous);
                                        print_newt(
                                            "no assumption carries that ordinal — the numbers come from the `Assuming:` lines above",
                                            color,
                                            verbose,
                                        );
                                    }
                                }
                            }
                            (None, previous) => {
                                last_adjudicated = previous;
                                print_newt(
                                    "usage: /settings permissions decisions reopen <n>, where <n> is the ordinal from an `Assuming:` line",
                                    color,
                                    verbose,
                                );
                            }
                            (Some(_), None) => {
                                print_newt("no assumption is open to reopen", color, verbose);
                            }
                        }
                        surface.save_history();
                        println!();
                        continue;
                    }
                    if let ("herdr", action, arg) = typed {
                        let result = approve.command(
                            action,
                            arg,
                            |words| {
                                anyhow::ensure!(
                                    choice.kind != newt_core::BackendKind::Embedded,
                                    "Describing a grant in words needs a selected HTTP inference backend. Try /herdr approve reads or see /help herdr."
                                );
                                crate::approve::draft(words, &choice, &inf_model, &rt)
                            },
                            |operation| {
                                crate::event_receipt::approve_control(&active_conversation_id, operation);
                            },
                        );
                        print_newt(&result.unwrap_or_else(|e| format!("{e:#}")), color, verbose);
                        if action == "approve" {
                            surface.save_history();
                        }
                        continue;
                    }
                    // Operating modes guide how the harness works; they do not
                    // alter the authority posture above.
                    // #3547: choose the tools the runbook engine may use.
                    if slash_command == "devops runbook setup" {
                        // #3645: setup re-pins every saved tool, so a tool
                        // that changes again afterwards is reported again.
                        runbook_hold_notes.clear();
                        let defs = mcp.tool_defs();
                        // #3645: each saved tool is pinned to the digest of
                        // its definition and server. Taken before `test_tool`
                        // borrows `mcp` mutably.
                        let pins = mcp.tool_digests();
                        let runbook_tools = cfg.runbook().tools;
                        let configured: std::collections::BTreeMap<String, newt_core::ToolLevel> =
                            runbook_tools
                                .iter()
                                .map(|(name, entry)| (name.clone(), entry.level()))
                                .collect();
                        // The operator typed `test N` or pressed `t`: one call, no arguments.
                        let mut test_tool = |tool: &str| -> String {
                            let args = serde_json::json!({});
                            match newt_core::agentic::leash_mcp_call(
                                tool,
                                &args,
                                Some(newt_core::agentic::McpGrant::HumanApproved),
                            ) {
                                Ok(leased) => tokio::task::block_in_place(|| {
                                    rt.block_on(newt_core::agentic::McpTools::call(
                                        &mut mcp, &leased,
                                    ))
                                }),
                                Err(e) => e.reason,
                            }
                        };
                        let save =
                            |chosen: &std::collections::BTreeMap<String, newt_core::ToolLevel>| {
                                crate::settings_form::persist_config(|text| {
                                    newt_core::Config::with_runbook_tools(text, chosen, &pins)
                                })
                            };
                        #[cfg(feature = "rich-tui")]
                        let grid = interactive && !defs.is_empty();
                        #[cfg(not(feature = "rich-tui"))]
                        let grid = false;
                        if grid {
                            #[cfg(feature = "rich-tui")]
                            {
                                let mut panel = crate::runbook_panel::RunbookPanel::new(
                                    newt_core::runbook_setup::candidates(&defs, &configured),
                                );
                                loop {
                                    let window = surface
                                        .open_panel(crate::session_worker::PanelMode::Inline(24));
                                    let _ = crate::panel::drive(&mut panel, 24, window.as_ref());
                                    drop(window);
                                    if let Some(n) = panel.take_test() {
                                        let item = &panel.list[n];
                                        panel.note =
                                            if item.level == Some(newt_core::ToolLevel::Read) {
                                                let name = item.name.clone();
                                                format!(
                                                    "{name}: {}",
                                                    newt_core::runbook_setup::test_outcome(
                                                        &test_tool(&name)
                                                    )
                                                )
                                            } else {
                                                "Only a tool set to read can be tested.".into()
                                            };
                                        continue;
                                    }
                                    let text = if panel.saved {
                                        let chosen = newt_core::runbook_setup::levels(&panel.list);
                                        match save(&chosen) {
                                            Ok(()) => format!(
                                                "Saved {} runbook tool(s). They apply to the next turn.",
                                                chosen.len()
                                            ),
                                            Err(e) => format!("Not saved: {e}"),
                                        }
                                    } else {
                                        "Setup cancelled; nothing saved.".to_string()
                                    };
                                    print_newt(&text, color, verbose);
                                    break;
                                }
                            }
                        } else {
                            crate::runbook_setup::run(
                                &defs,
                                &configured,
                                |prompt| match surface.read_line(prompt) {
                                    Ok(ReadOutcome::Line(line)) => Some(line),
                                    _ => None,
                                },
                                &mut test_tool,
                                |text| print_newt(text, color, verbose),
                                save,
                            );
                        }
                        reresolve(&mut cfg, color, verbose);
                        surface.save_history();
                        println!();
                        continue;
                    }
                    if slash_command == "devops" || slash_command.starts_with("devops ") {
                        let arg = slash_command.strip_prefix("devops").unwrap_or("").trim();
                        let result = crate::devops::Command::parse(arg).and_then(|cmd| {
                            if matches!(cmd, crate::devops::Command::Watch(_)) {
                                anyhow::ensure!(
                                    newt_core::ExposureSettings::from(cfg.tool_exposure())
                                        .with_project(session_caveats.bind(workspace, &cfg))
                                        .operator_visible("devops_pane"),
                                    "The current tool profile disables pane sharing."
                                );
                                anyhow::ensure!(
                                    choice.kind != newt_core::BackendKind::Embedded,
                                    "Pane watch requires a selected HTTP inference backend."
                                );
                            }
                            let was_active = devops.is_some();
                            let status = cmd.apply(
                                &mut devops,
                                interactive,
                                &session_cwd,
                                &active_conversation_id,
                                |panes, seconds| {
                                    panes.start_watch(
                                        seconds,
                                        &choice,
                                        &inf_model,
                                        run_allowance.clone(),
                                        &rt,
                                    )
                                },
                            )?;
                            if let Some(action) =
                                cmd.operation().filter(|_| was_active || devops.is_some())
                            {
                                crate::event_receipt::devops_control(
                                    &active_conversation_id,
                                    action,
                                );
                            }
                            Ok(status)
                        });
                        // A new pane remains reachable even if its first watch read fails.
                        if devops.is_some() && active_operating_mode != OperatingMode::DevOps {
                            handle_operating_mode_command(
                                "devops",
                                &mut active_operating_mode,
                                &conversation_mode_states,
                                color,
                                verbose,
                            );
                        } else if devops.is_none() && active_operating_mode == OperatingMode::DevOps
                        {
                            handle_operating_mode_command(
                                "default",
                                &mut active_operating_mode,
                                &conversation_mode_states,
                                color,
                                verbose,
                            );
                        }
                        print_newt(&result.unwrap_or_else(|e| format!("{e:#}")), color, verbose);
                        surface.save_history();
                        continue;
                    }
                    if slash_command == "mode" || slash_command.starts_with("mode ") {
                        let arg = slash_command.strip_prefix("mode").unwrap_or("").trim();
                        let mut words = arg.splitn(2, char::is_whitespace);
                        let arg = if words
                            .next()
                            .is_some_and(|word| word.eq_ignore_ascii_case("devops"))
                        {
                            match crate::devops::DevOps::select(
                                &mut devops,
                                words.next().unwrap_or("").trim(),
                                interactive,
                                &session_cwd,
                                &active_conversation_id,
                            ) {
                                Ok(panes) => print_newt(&panes.status(), color, verbose),
                                Err(e) => {
                                    print_newt(&format!("DevOps: {e:#}"), color, verbose);
                                    continue;
                                }
                            }
                            "devops"
                        } else {
                            arg
                        };
                        handle_operating_mode_command(
                            arg,
                            &mut active_operating_mode,
                            &conversation_mode_states,
                            color,
                            verbose,
                        );
                        surface.save_history();
                        println!();
                        continue;
                    }
                    // #1669 PR-A: the `/tab` family. Text-only in this slice —
                    // no bar, no vi keys, no mouse — so this IS the whole tab
                    // surface, and `/tab` with no argument is the piped-visible
                    // view of tab state.
                    if slash_command == "tab" || slash_command.starts_with("tab ") {
                        let arg = slash_command.strip_prefix("tab").unwrap_or("").trim();
                        // Lean and ephemeral refuse honestly rather than going
                        // silent or reading as an unknown command: the namespace
                        // stays discoverable and the doctrine line explicit.
                        // Tabs are RichTUI presentation over conversation
                        // switching; lean expresses the same capability as
                        // scrolled lines via /resume, /new and /rename.
                        let refusal = crate::tab_switch::tab_surface_refusal(
                            surface_is_rich,
                            ephemeral_session,
                            conversation_store.is_some(),
                        );
                        match (refusal, conversation_store.as_ref()) {
                            (Some(why), _) => print_newt(why, color, verbose),
                            (None, None) => unreachable!(
                                "tab_surface_refusal returns Some when there is no store"
                            ),
                            (None, Some(store)) => match crate::tabs::parse_tab_command(arg) {
                                Err(usage) => print_newt(&usage, color, verbose),
                                Ok(action) => {
                                    apply_tab!(action, store);
                                }
                            },
                        }
                        surface.save_history();
                        println!();
                        continue;
                    }
                    let slash_word = task.trim_start_matches('/');
                    if slash_word == "compress"
                        || slash_word.starts_with("compress ")
                        || slash_word == "compact"
                        || slash_word.starts_with("compact ")
                    {
                        if smart_config.is_some() {
                            print_newt(
                                "Smart harness selects context before each request; originals remain in the durable frame.",
                                color,
                                verbose,
                            );
                            continue;
                        }
                        // Manual compression (Step 18.6, #247): the SAME
                        // prune → boundary → redacted summary → marker
                        // pipeline the loop's triggers call, run because the
                        // user asked — through the session compress_state and
                        // the same summarizer wiring the loop uses.
                        let focus = parse_compress_command(task).unwrap_or(None);
                        let wire = session_wire_view(&memory, &system);
                        // Same capability-derived cap the Summarizing provider
                        // injects — the summary request must not be silently
                        // truncated (F5).
                        let summarizer = build_session_summarizer(
                            &sum_cfg,
                            &cfg,
                            &inf_url,
                            &inf_model,
                            inf_kind,
                            &inf_key,
                            Some(mem_budget),
                            color,
                            run_allowance.clone(),
                        );
                        let active_task =
                            Some(active_operator_task(active_prompt_context.as_ref(), ""))
                                .filter(|task| !task.is_empty())
                                .or_else(|| {
                                    wire.iter()
                                        .rev()
                                        .find(|message| {
                                            message.get("role").and_then(serde_json::Value::as_str)
                                                == Some("user")
                                        })
                                        .and_then(|message| {
                                            message
                                                .get("content")
                                                .and_then(serde_json::Value::as_str)
                                        })
                                })
                                .unwrap_or("");
                        let outcome = tokio::task::block_in_place(|| {
                            rt.block_on(newt_core::compress_user_initiated_for_task(
                                &wire,
                                active_task,
                                focus.as_deref(),
                                Some(&*summarizer),
                                &mut compress_state,
                                newt_core::ManualCompressPolicy::from_context(
                                    cfg.context.as_ref(),
                                    context_manager(&cfg, context_manager_override),
                                ),
                            ))
                        });
                        if outcome.fired {
                            // #2085 PR-E2. Inside `fired`, because a run that
                            // changed nothing is not a compression — the same
                            // rule the notice below obeys ("the caller must not
                            // claim savings"). `how` is the pipeline's own
                            // wording, so the journal and the notice cannot
                            // drift; the route is the verb actually typed, so
                            // `/compress` and `/compact` stay two events.
                            crate::event_receipt::compressed(
                                &active_conversation_id,
                                slash_word.split_whitespace().next().unwrap_or("compress"),
                                outcome.how,
                                outcome.tokens_before,
                                outcome.tokens_after,
                            );
                            // Apply the compressed working set back through
                            // the existing in-memory replace seam so the next
                            // turn actually sends it — a notice claiming
                            // savings that the session never sees would be a
                            // false claim. The durable store keeps the raw
                            // turn record untouched.
                            memory.restore_turns(&wire_messages_to_turns(&outcome.messages));

                            // Manual compaction bypasses the provider loop, so
                            // root its checkpoint explicitly in the currently
                            // active operator receipt. The slash command itself
                            // is not model input and therefore does not mint a
                            // new prompt receipt.
                            let durable_artifact_store_owner =
                                conversation_store.as_ref().map(|store| {
                                    newt_core::agentic::StoreArtifactStore::new(
                                        store,
                                        active_conversation_id.clone(),
                                    )
                                });
                            let artifact_source: Option<&dyn newt_core::agentic::ArtifactSource> =
                                durable_artifact_store_owner
                                    .as_ref()
                                    .map(|store| store as &dyn newt_core::agentic::ArtifactSource)
                                    .or_else(|| {
                                        ephemeral_artifact_store.as_ref().map(|store| {
                                            store as &dyn newt_core::agentic::ArtifactSource
                                        })
                                    });
                            let artifact_sink: Option<&dyn newt_core::agentic::PromptArtifactSink> =
                                durable_artifact_store_owner
                                    .as_ref()
                                    .map(|store| {
                                        store as &dyn newt_core::agentic::PromptArtifactSink
                                    })
                                    .or_else(|| {
                                        ephemeral_artifact_store.as_ref().map(|store| {
                                            store as &dyn newt_core::agentic::PromptArtifactSink
                                        })
                                    });
                            match (active_prompt_context.as_ref(), artifact_sink) {
                                (Some(turn), Some(sink)) => {
                                    let context =
                                        newt_core::agentic::ArtifactReadContext::from_turn(
                                            turn,
                                            artifact_source,
                                        );
                                    if let Err(e) =
                                        newt_core::agentic::record_manual_compaction_checkpoint(
                                            sink, context, &outcome,
                                        )
                                    {
                                        print_newt(
                                            &format!(
                                                "warning: could not record manual compaction checkpoint: {e}"
                                            ),
                                            color,
                                            verbose,
                                        );
                                    }
                                }
                                (None, Some(_)) => print_newt(
                                    "warning: context was compacted without an active prompt receipt; no checkpoint artifact was recorded",
                                    color,
                                    verbose,
                                ),
                                _ => {}
                            }
                        }
                        if let Some(ref notice) = outcome.notice {
                            print_newt(notice, color, verbose);
                        }
                        print_newt(&compress_feedback_message(&outcome), color, verbose);
                        println!();
                        continue;
                    }
                    // `/markdown` and `/detail` retired to `/settings` fields (#3571).
                    let slash_md = task.trim_start_matches('/');
                    if slash_md == "spill" || slash_md.starts_with("spill ") {
                        let configured = spill_lines(&cfg);
                        match parse_spill_command(task) {
                            Ok(command @ (SpillCommand::Last | SpillCommand::Open(_))) => {
                                #[cfg(all(feature = "rich-tui", feature = "live-spill"))]
                                let opened = if !surface_is_rich {
                                    Err(anyhow::anyhow!(
                                        "completed spill viewing requires the Rich TUI"
                                    ))
                                } else {
                                    let spill = match command {
                                        SpillCommand::Open(tail) => completed_spills
                                            .find(&tail)
                                            .map_err(anyhow::Error::from),
                                        _ => completed_spills.latest().ok_or_else(|| {
                                            anyhow::anyhow!(
                                                "no spill is retained yet in this session"
                                            )
                                        }),
                                    };
                                    spill.and_then(|spill| {
                                        crate::transcript_pager::run_output_pager(
                                            &spill,
                                            surface.as_mut(),
                                            terminal_owns_turn,
                                        )
                                        .map_err(anyhow::Error::from)
                                    })
                                };
                                #[cfg(not(all(feature = "rich-tui", feature = "live-spill")))]
                                let opened: anyhow::Result<()> = {
                                    let _ = command;
                                    Err(anyhow::anyhow!(
                                        "completed spill viewing requires a Rich TUI build"
                                    ))
                                };
                                if let Err(e) = opened {
                                    print_newt(&format!("spill viewer: {e}"), color, verbose);
                                }
                                surface.save_history();
                                println!();
                                continue;
                            }
                            // #1640 Layer 1: one pure transition for every
                            // form (crate::apply_spill_command, pinned by
                            // test) — Reset returns BOTH knobs to the surface
                            // defaults.
                            Ok(cmd) => {
                                // The pure transition is unchanged; it
                                // operates on a copy that is written straight
                                // back, so `/spill` and `/settings detail`
                                // cannot hold different values.
                                let mut lines = newt_core::config::session_spill_lines();
                                crate::apply_spill_command(
                                    cmd,
                                    &mut lines,
                                    &mut spill_summary_override,
                                );
                                newt_core::config::set_session_spill_lines(lines);
                            }
                            Err(e) => {
                                print_newt(
                                    &format!(
                                        "error: {e} — use /spill [status|<rows>|reset|summary|excerpt|last|open <id>]"
                                    ),
                                    color,
                                    verbose,
                                );
                                surface.save_history();
                                println!();
                                continue;
                            }
                        }
                        // One status line for every successful form — the same
                        // report, so the four arms cannot drift apart.
                        print_newt(
                            &spill_status(
                                configured,
                                newt_core::config::session_spill_lines(),
                                crate::effective_spill_summary(
                                    crate::summary_recovery_available(
                                        surface_is_rich,
                                        terminal_owns_turn,
                                    ),
                                    spill_summary_override,
                                ),
                                surface_is_rich,
                                live_spill_eligibility(terminal_owns_turn),
                            ),
                            color,
                            verbose,
                        );
                        surface.save_history();
                        println!();
                        continue;
                    }
                    // #1670 (meta-scroller Layer 2): the transcript view. On the
                    // RICH surface a full-screen pager — pinned green spine,
                    // foldable grey tool blocks, the whole stored conversation.
                    // On LEAN, the plain printed spine (`conversation_show_message`)
                    // — the plain-scroller charter: no scroll regions, ever.
                    if slash_md == "transcript" {
                        match conversation_store.as_ref() {
                            Some(store) => match store.exists(&active_conversation_id) {
                                Ok(true) => match store.load(&active_conversation_id) {
                                    Ok(record) if record.turns.is_empty() => print_newt(
                                        "no saved turns yet — the transcript begins after \
                                         the first completed turn.",
                                        color,
                                        verbose,
                                    ),
                                    Ok(record) => {
                                        render_transcript(
                                            &record,
                                            surface_is_rich,
                                            color,
                                            verbose,
                                            surface.as_mut(),
                                            terminal_owns_turn,
                                        );
                                    }
                                    Err(e) => print_newt(
                                        &format!("could not load this conversation: {e}"),
                                        color,
                                        verbose,
                                    ),
                                },
                                Ok(false) => print_newt(
                                    "no saved turns yet — the transcript begins after the \
                                     first completed turn.",
                                    color,
                                    verbose,
                                ),
                                Err(e) => print_newt(
                                    &format!("could not read the conversation store: {e}"),
                                    color,
                                    verbose,
                                ),
                            },
                            None => print_newt(EPHEMERAL_SESSION_NOTICE, color, verbose),
                        }
                        surface.save_history();
                        println!();
                        continue;
                    }

                    // #1387 Phases 2–4: structural nav + retrieval debug + impact.
                    if let Some(parsed) = crate::navigator_cmds::parse_nav_command(task) {
                        match parsed {
                            Ok(cmd) => {
                                finish_nav_warmup(
                                    &rt,
                                    &mut nav_warmup,
                                    &mut where_is_index,
                                    &mut nav_session,
                                );
                                // Iteration #3: a still-building warm-up must not
                                // stall the command either — regex floor now,
                                // full index on a later invocation.
                                if nav_warmup.is_some() {
                                    print_newt(
                                        "repository index is still building — structural \
                                         answers use the regex floor until it finishes",
                                        color,
                                        verbose,
                                    );
                                }
                                if nav_warmup.is_none() {
                                    ensure_nav_indexes(
                                        workspace,
                                        &cfg,
                                        &mut where_is_index,
                                        &mut nav_session,
                                        &index_status,
                                        newt_core::config::context_index_enabled(&cfg),
                                        None,
                                    );
                                }
                                let msg = handle_nav_command(
                                    cmd,
                                    workspace,
                                    &mut nav_session,
                                    where_is_index.as_ref(),
                                    &index_status,
                                );
                                print_newt(&msg, color, verbose);
                            }
                            Err(e) => print_newt(&e, color, verbose),
                        }
                        surface.save_history();
                        println!();
                        continue;
                    }

                    // #1387 Phase 1: Code Navigator `/search` cockpit — same
                    // structured retrieve path as auto-inject + code_search.
                    if slash_md == "search" || slash_md.starts_with("search ") {
                        match parse_search_command(task) {
                            Ok(SearchCommand::Help) => {
                                for line in search_help_text().lines() {
                                    print_newt(line, color, verbose);
                                }
                            }
                            Ok(SearchCommand::Status) => {
                                print_newt(
                                    &newt_core::format_index_status(
                                        &index_status,
                                        &retrieval_steer,
                                    ),
                                    color,
                                    verbose,
                                );
                            }
                            Ok(SearchCommand::Clear) => {
                                retrieval_steer.clear();
                                print_newt(
                                    "cleared session pins/exclusions (applies on next inject)",
                                    color,
                                    verbose,
                                );
                            }
                            Ok(SearchCommand::Preview(n)) => match last_search.as_ref() {
                                Some(r) => print_newt(
                                    &newt_core::format_search_preview(r, n),
                                    color,
                                    verbose,
                                ),
                                None => print_newt(
                                    "no search yet — run /search <query> first",
                                    color,
                                    verbose,
                                ),
                            },
                            Ok(SearchCommand::Model) => match last_search.as_ref() {
                                Some(r) => match newt_core::render_code_evidence(r) {
                                    Some(block) => {
                                        print_newt(
                                            "model view (exact evidence packet):",
                                            color,
                                            verbose,
                                        );
                                        println!("{block}");
                                    }
                                    None => print_newt(
                                        "last search selected no hits for the model packet",
                                        color,
                                        verbose,
                                    ),
                                },
                                None => print_newt(
                                    "no search yet — run /search <query> first",
                                    color,
                                    verbose,
                                ),
                            },
                            Ok(SearchCommand::Rejects) => match last_search.as_ref() {
                                Some(r) => {
                                    print_newt(
                                        &newt_core::format_search_rejects(r),
                                        color,
                                        verbose,
                                    );
                                }
                                None => print_newt(
                                    "no search yet — run /search <query> first",
                                    color,
                                    verbose,
                                ),
                            },
                            Ok(SearchCommand::Pin(n)) => match last_search.as_ref() {
                                Some(r) => match r.hits.get(n.saturating_sub(1)) {
                                    Some(hit) => {
                                        retrieval_steer.pin(hit.clone());
                                        print_newt(
                                            &format!(
                                                "pinned {} for next inject/tool retrieve",
                                                hit.loc_key()
                                            ),
                                            color,
                                            verbose,
                                        );
                                    }
                                    None => print_newt(
                                        &format!("no hit #{n} in last search"),
                                        color,
                                        verbose,
                                    ),
                                },
                                None => print_newt(
                                    "no search yet — run /search <query> first",
                                    color,
                                    verbose,
                                ),
                            },
                            Ok(SearchCommand::Exclude(n)) => match last_search.as_ref() {
                                Some(r) => match r.hits.get(n.saturating_sub(1)) {
                                    Some(hit) => {
                                        let path = hit.chunk.file.clone();
                                        retrieval_steer.exclude_path(path.clone());
                                        print_newt(
                                            &format!(
                                                "excluded path `{path}` from automatic retrieval"
                                            ),
                                            color,
                                            verbose,
                                        );
                                    }
                                    None => print_newt(
                                        &format!("no hit #{n} in last search"),
                                        color,
                                        verbose,
                                    ),
                                },
                                None => print_newt(
                                    "no search yet — run /search <query> first",
                                    color,
                                    verbose,
                                ),
                            },
                            Ok(SearchCommand::Query(query)) => {
                                let manager = context_manager(&cfg, context_manager_override);
                                let features = context_features(
                                    &cfg,
                                    manager,
                                    &context_features_override,
                                    inf_kind,
                                );
                                if !features.semantic {
                                    print_newt(
                                        "semantic feature is off — enable with /context feature semantic on",
                                        color,
                                        verbose,
                                    );
                                } else {
                                    let semantic_cfg =
                                        crate::turn_system::session_semantic_config(&cfg);
                                    if let Some(reason) =
                                        semantic_embedder_unavailable_reason(&semantic_cfg)
                                    {
                                        print_newt(&reason, color, verbose);
                                    } else {
                                        let embedder: std::sync::Arc<dyn newt_core::Embedder> =
                                            std::sync::Arc::from(build_semantic_embedder(
                                                &semantic_cfg,
                                                &inf_url,
                                                inf_kind,
                                                inf_key.as_deref(),
                                            ));
                                        if let Some(n) =
                                            poll_semantic_indexing(&rt, &mut semantic_warmup)
                                        {
                                            print_newt(
                                                &format!(
                                                    "semantic: indexed {n} code chunks (background)"
                                                ),
                                                color,
                                                verbose,
                                            );
                                        } else if semantic_warmup.is_some() {
                                            print_newt(
                                                "semantic index is still embedding in the \
                                                 background — results ride the lexical floor",
                                                color,
                                                verbose,
                                            );
                                        }
                                        if !semantic_indexed {
                                            semantic_indexed = true;
                                            let source_extensions =
                                                resolved_source_extensions(workspace, &cfg);
                                            let (files, manifest) = newt_core::gather_with_manifest(
                                                workspace,
                                                &source_extensions,
                                                newt_core::GatherCaps::default(),
                                            );
                                            // Explicit operator `/search status`, not automatic turn metadata.
                                            let (git_head, dirty) = lightweight_git_meta(
                                                workspace,
                                                &newt_core::Scope::All,
                                            );
                                            index_status.generation =
                                                index_status.generation.saturating_add(1);
                                            index_status.manifest = Some(manifest);
                                            index_status.git_head = git_head;
                                            index_status.dirty = dirty;
                                            if !files.is_empty() {
                                                print_newt(
                                                    &format!(
                                                        "embedding {} files for semantic \
                                                         retrieval in the background…",
                                                        files.len()
                                                    ),
                                                    color,
                                                    verbose,
                                                );
                                                semantic_warmup = Some(spawn_semantic_indexing(
                                                    &rt,
                                                    files,
                                                    std::sync::Arc::clone(&embedder),
                                                    std::sync::Arc::clone(&semantic_index),
                                                    semantic_cfg.on_embed_failure,
                                                ));
                                            }
                                        }
                                        match tokio::task::block_in_place(|| {
                                            rt.block_on(newt_core::retrieve_ranked(
                                                &query,
                                                embedder.as_ref(),
                                                semantic_index.as_ref(),
                                                semantic_cfg.top_k,
                                                Some(&retrieval_steer),
                                                Some(&index_status),
                                            ))
                                        }) {
                                            Some(result) => {
                                                print_newt(
                                                    &newt_core::format_search_hits(&result),
                                                    color,
                                                    verbose,
                                                );
                                                nav_session.turn_counter =
                                                    nav_session.turn_counter.saturating_add(1);
                                                let pins: Vec<_> = retrieval_steer
                                                    .pinned
                                                    .iter()
                                                    .map(|h| h.loc_key())
                                                    .collect();
                                                let ctx_hash =
                                                    newt_core::render_code_evidence(&result)
                                                        .map(|b| {
                                                            newt_core::hash_context(b.as_bytes())
                                                        })
                                                        .unwrap_or_else(|| {
                                                            newt_core::hash_context(
                                                                result
                                                                    .hits
                                                                    .iter()
                                                                    .map(|h| h.loc_key())
                                                                    .collect::<Vec<_>>()
                                                                    .join("\n")
                                                                    .as_bytes(),
                                                            )
                                                        });
                                                nav_session.ledger.record_semantic(
                                                    nav_session.turn_counter,
                                                    &query,
                                                    &result,
                                                    &pins,
                                                    &retrieval_steer.excluded_paths,
                                                    &ctx_hash,
                                                );
                                                nav_session.last_semantic = Some(result.clone());
                                                last_search = Some(result);
                                            }
                                            None => print_newt(
                                                "no code matched — index empty or embed failed",
                                                color,
                                                verbose,
                                            ),
                                        }
                                    }
                                }
                            }
                            Err(e) => print_newt(&format!("error: {e}"), color, verbose),
                        }
                        surface.save_history();
                        println!();
                        continue;
                    }
                    if let Some((verb, _)) = tool_round_limit_command(task) {
                        let configured = cfg
                            .find_model_tuning(&inf_model)
                            .and_then(|t| t.max_tool_rounds)
                            .unwrap_or_else(|| max_tool_rounds(&cfg));
                        // The baseline an override is measured against, installed
                        // where it is derived (#1998) — the same move
                        // `set_active_model_family` makes, and what lets a receipt
                        // say "over a configured 40" rather than just "320".
                        newt_core::tenacity::set_configured_tool_rounds(Some(configured));
                        let explicit_tenacity = newt_core::tenacity::cli_tenacity();
                        match parse_tool_round_limit_command(task) {
                            Ok(command) => {
                                let next = apply_tool_round_limit_command(
                                    configured,
                                    explicit_tenacity,
                                    newt_core::tenacity::session_tool_rounds(),
                                    command,
                                );
                                // #1998: the verb performed the derivation;
                                // the WRITE goes through the one recorded
                                // mutation path, with the alias actually typed
                                // bound into the receipt's address. `Show`
                                // reads and must not record.
                                if command != ToolRoundLimitCommand::Show {
                                    let value = next
                                        .map_or_else(|| "auto".to_string(), |n| n.to_string());
                                    if let Err(refusal) = crate::settings_form::apply_and_record(
                                        crate::settings_form::Field::Rounds,
                                        &value,
                                        &format!("/{verb}"),
                                    ) {
                                        print_newt(&refusal, color, verbose);
                                    }
                                }
                                let status = tool_round_limit_status(
                                    configured,
                                    explicit_tenacity,
                                    newt_core::tenacity::session_tool_rounds(),
                                );
                                let status = match command {
                                    ToolRoundLimitCommand::Reset => {
                                        format!("round override cleared — {status}")
                                    }
                                    ToolRoundLimitCommand::Configured => {
                                        format!("configured/model limit selected — {status}")
                                    }
                                    _ => status,
                                };
                                print_newt(
                                    &status,
                                    color,
                                    verbose,
                                );
                            }
                            Err(e) => print_newt(
                                &format!(
                                    "error: {e} — use /rounds [show|<n>|double|reset|config|unlimited]"
                                ),
                                color,
                                verbose,
                            ),
                        }
                        surface.save_history();
                        println!();
                        continue;
                    }
                    let session_limits = |cfg: &newt_core::Config,
                                          recalled: &newt_core::Caveats,
                                          posture: Option<&ActivePosture>,
                                          plan_active| {
                        operating_mode_caveats(
                            cfg.tool_exposure().read_only,
                            active_operating_mode,
                            plan_active,
                            meet_persona_caveats(
                                effective_caveats(recalled, posture),
                                active_persona.as_ref(),
                            ),
                        )
                    };
                    let next_intake = |plan_active: bool| {
                        // The task is not known yet, so resolve the style and
                        // disposition the way ordinary preparation does for a
                        // stand-in action-shaped task: style from the raw
                        // intake (a pending Auto selection is peeked, never
                        // taken), then the authority clamp.
                        let lexicon = cfg
                            .intake
                            .as_ref()
                            .map(newt_core::IntakeConfig::to_lexicon)
                            .unwrap_or_default();
                        let mut intake = newt_core::agentic::PromptIntake::analyze_with(
                            "Implement the requested change.",
                            &lexicon,
                        );
                        let auto_selected = (active_operating_mode == OperatingMode::Auto
                            && !plan_active
                            && intake.disposition() == newt_core::agentic::PromptDisposition::Act)
                            .then(|| {
                                conversation_mode_states
                                    .auto
                                    .pending_for(&active_conversation_id)
                            })
                            .flatten();
                        let style = effective_operating_mode(
                            active_operating_mode,
                            &intake,
                            plan_active,
                            auto_selected,
                        );
                        apply_operating_mode_to_intake(
                            if plan_active {
                                OperatingMode::Plan
                            } else {
                                active_operating_mode
                            },
                            &mut intake,
                        );
                        attribute_carried_plan_clamp(
                            &mut intake,
                            active_operating_mode,
                            plan_active,
                        );
                        announce_plan_handoff(&mut intake, shepherd_host.as_ref(), &cfg, &choice);
                        (intake, style)
                    };
                    let session_catalog = |project,
                                           caveats: Option<&newt_core::Caveats>,
                                           plan_active,
                                           disposition,
                                           include_lead: bool,
                                           smart_harness: Option<
                        &newt_core::agentic::smart_harness::SmartHarness,
                    >| {
                        // The same derivation the wire loops run, with each
                        // presence flag read from the same session state that
                        // fills the turn's `ChatCtx`.
                        let mut exposure = newt_core::ExposureSettings::from(cfg.tool_exposure())
                            .with_project(project)
                            .for_operating_mode(active_operating_mode)
                            .with_runbook(active_operating_mode, &cfg.runbook());
                        if let Some(caveats) = caveats {
                            exposure = exposure.with_operator_tools(
                                workspace,
                                caveats,
                                run_allowance.is_none(),
                            );
                        }
                        let features = context_features(
                            &cfg,
                            context_manager(&cfg, context_manager_override),
                            &context_features_override,
                            inf_kind,
                        );
                        let semantic = crate::turn_system::session_semantic_config(&cfg);
                        let tools = newt_core::agentic::tool_set::preview_tool_set(
                            &newt_core::agentic::tool_set::ToolSetInputs {
                                mcp: &mcp,
                                advertise: newt_core::agentic::tool_set::Advertise {
                                    save_note: true,
                                    recall: conversation_store.is_some(),
                                    memory_fetch: true,
                                    git_read_scope: None,
                                    scratchpad: features.scratchpad,
                                    code_search: features.semantic
                                        && semantic_embedder_unavailable_reason(&semantic)
                                            .is_none(),
                                    experiential: features.experiential,
                                    scheduled: features.scheduled,
                                    devops: devops.as_ref().is_some_and(|p| p.enabled()),
                                    herdr: herdr_panes.is_some(),
                                    herding: include_lead && herd_enabled && herd_owner.is_some(),
                                    operating_mode: active_operating_mode == OperatingMode::Auto,
                                    plan_mode: true,
                                    plan_mode_active: plan_active,
                                },
                                command_budget,
                                shell_dialect,
                                persona_tools: active_persona
                                    .as_ref()
                                    .and_then(|p| p.profile.tools.as_deref()),
                                smart_harness,
                                disposition,
                                exposure: &exposure,
                                exposure_budget_tokens: last_exposure_budget,
                                estimation: cfg
                                    .context
                                    .as_ref()
                                    .map(|c| c.estimation)
                                    .unwrap_or_default(),
                                openai_compatible: inf_kind == newt_core::BackendKind::Openai,
                            },
                            smart_config.as_ref().map(|cfg| &cfg.adjudication),
                        );
                        (exposure, tools)
                    };
                    // #3569: durable sub-agents, and `/flock shepherd` (what
                    // `/shepherding` was).
                    if crate::commands::flock::names_flock(slash_body) {
                        let capture = || {
                            let route = crate::shepherd_run::follow_route(&cfg, &choice, false)?;
                            let destination = crate::shepherd_run::destination_id(&cfg, &route)?;
                            let recalled = permission_state
                                .recalled_caveats(
                                    cap.caveats(),
                                    cap.delegation().map(|d| d.caveats()),
                                )
                                .map_err(|e| e.to_string())?;
                            let plan_active = conversation_mode_states.plan.is_active();
                            let caveats = session_limits(
                                &cfg,
                                &recalled,
                                newt_policy::posture::active_posture().as_ref(),
                                plan_active,
                            );
                            let (caveats, project) =
                                session_caveats.for_turn(workspace, &cfg, caveats);
                            let smart = session_smart_harness(
                                &mut smart_sessions,
                                smart_config.as_ref(),
                                (&active_conversation_id, || {
                                    memory.build_messages("", "").len() > 2
                                }),
                                (workspace, &caveats),
                                (&inf_url, inf_kind, choice.api),
                            )
                            .map_err(|e| e.to_string())?;
                            let (intake, _) = next_intake(plan_active);
                            let (_, catalog) = session_catalog(
                                project,
                                None,
                                plan_active,
                                intake.disposition(),
                                false,
                                smart.as_deref(),
                            );
                            let tools = catalog
                                .as_array()
                                .into_iter()
                                .flatten()
                                .filter_map(|tool| tool["function"]["name"].as_str())
                                .map(str::to_owned)
                                .collect();
                            Ok(newt_core::agentic::flock::MemberAuthority {
                                caveats,
                                tools,
                                route,
                                destination,
                            })
                        };
                        let reply = crate::commands::flock::run(
                            slash_body,
                            flock.as_deref(),
                            terminal_owns_turn,
                            capture,
                        );
                        if let Some((name, access)) = &reply.started {
                            if let (Some(flock), Some(owner)) = (flock.as_deref(), herd_owner) {
                                if let Some(id) = flock.id_of(name) {
                                    flock.bind_worker(id, owner, access);
                                }
                            }
                            crate::event_receipt::flock_started(name, access);
                        }
                        if let Some(words) = &reply.triage {
                            if model_input_origin.is_operator() {
                                for line in crate::herding::manage(worker_feedback.as_ref(), words)
                                {
                                    print_newt(&line, color, verbose);
                                }
                            }
                        }
                        if let Some(name) = &reply.review {
                            let result = crate::herding::lead(
                                flock.as_deref(),
                                herd_owner,
                                active_prompt_context.as_ref(),
                                herd_enabled && !conversation_mode_states.plan.is_active(),
                            )
                            .ok_or_else(|| {
                                "Worker review unavailable in this conversation".to_string()
                            })
                            .and_then(|lead| {
                                lead.review(name, |r| {
                                    crate::herding::review(
                                        r,
                                        &ask_surface,
                                        worker_feedback.as_ref(),
                                    )
                                })
                            });
                            print_newt(&result.unwrap_or_else(|s| s), color, verbose);
                        }
                        if let Some(name) = &reply.stopped {
                            crate::event_receipt::flock_stopped(name);
                        }
                        for said in &reply.lines {
                            print_newt(said, color, verbose);
                        }
                        println!();
                        continue;
                    }
                    if slash_md == "context" || slash_md.starts_with("context ") {
                        // Step 24.8 (#559) / Step 26.1 (#588): the context-manager
                        // preset selector + composable feature toggles. Only
                        // `standard` / no features are implemented yet; the rest
                        // report "not yet available" (#546 / #582–#586). Dispatch
                        // is a pure, unit-tested helper.
                        let rest = slash_md.strip_prefix("context").unwrap_or("").trim();
                        let sources =
                            memory_fetch_source(None, None, &spill_store, &compaction_store, None);
                        if let Some(result) = context_recorder.command(
                            rest,
                            &sources,
                            surface_is_rich,
                            surface.as_mut(),
                            terminal_owns_turn,
                        ) {
                            match result {
                                Ok(text) if !text.is_empty() => print_newt(&text, color, verbose),
                                Ok(_) => {}
                                Err(error) => print_newt(
                                    &format!("Context browser · {error}"),
                                    color,
                                    verbose,
                                ),
                            }
                            surface.save_history();
                            println!();
                            continue;
                        }
                        if rest == "stats" {
                            // Step 26.2 (#588): the experimentation dashboard —
                            // needs runtime state (live gauge + compression
                            // counters), so it's handled here, not in the pure
                            // dispatch helper.
                            let manager = context_manager(&cfg, context_manager_override);
                            let compaction_policy = compaction_trigger_policy(&cfg);
                            let compaction_policy_source = compaction_trigger_policy_source(&cfg);
                            let features = context_features(
                                &cfg,
                                manager,
                                &context_features_override,
                                inf_kind,
                            );
                            // Step 26.3: surface tool_offload's measured impact.
                            let impact = features.tool_offload.then(|| {
                                use newt_core::SpillStore;
                                (
                                    spill_store.unique_objects(),
                                    spill_store.unique_offloaded_chars(),
                                )
                            });
                            let scratch_impact = features.scratchpad.then(|| {
                                use newt_core::ScratchpadStore;
                                (
                                    scratchpad_store.keys_count(),
                                    scratchpad_store.state_chars(),
                                )
                            });
                            let sem_impact = features.semantic.then(|| {
                                use newt_core::SemanticIndex;
                                (
                                    semantic_index.chunks_indexed(),
                                    semantic_index.indexed_chars(),
                                )
                            });
                            let exp_impact = features.experiential.then(|| {
                                use newt_core::ExperienceStore;
                                (experience_store.count(), experience_store.total_chars())
                            });
                            let plan_impact = features.scheduled.then(|| {
                                use newt_core::StepLedger;
                                (step_ledger.count(), step_ledger.done_count())
                            });
                            for line in context_stats_text(
                                token_gauge,
                                &compress_state.counters(),
                                compaction_policy,
                                compaction_policy_source,
                                features,
                                impact,
                                scratch_impact,
                                sem_impact,
                                exp_impact,
                                plan_impact,
                            ) {
                                print_newt(&line, color, verbose);
                            }
                        } else if rest == "request" {
                            // #2959: preview the next request from an OWNED snapshot.
                            // Shared borrows only: no sink write, store, queued-style
                            // consumption, permission quarantine or inference call is
                            // reachable from here.
                            let posture = newt_policy::posture::active_posture();
                            let preview = permission_state
                                .peek_recalled_caveats(
                                    cap.caveats(),
                                    cap.delegation().map(|d| d.caveats()),
                                )
                                .map_err(|e| e.to_string())
                                .and_then(|recalled| {
                                    let plan_active = conversation_mode_states.plan.is_active();
                                    let caveats = session_limits(&cfg, &recalled, posture.as_ref(), plan_active);
                                    let (caveats, project) = session_caveats.for_turn(workspace, &cfg, caveats);
                                    let (intake, style) = next_intake(plan_active);
                                    let disposition = intake.disposition();
                                    let turn_components = cfg.prompt_components().unwrap_or_default();
                                    let ws_state =
                                        workspace_state_block(workspace, &caveats.fs_read);
                                    let runtime_ctx = runtime_context_parts(
                                        &inf_model,
                                        &inf_url,
                                        inf_kind,
                                        &session_identity,
                                        disposition,
                                    );
                                    let mut controls = session_control_prompt(
                                        active_operating_mode,
                                        style,
                                        posture.as_ref(),
                                    );
                                    if let Some(panes) = &devops {
                                        panes.append_drive_guidance(&mut controls, pane_intent);
                                    }
                                    if let Some(held) = approve.attention() {
                                        controls.push_str(&held);
                                    }
                                    let communication_style = tabs
                                        .active()
                                        .sidecar
                                        .personality
                                        .resolve(
                                            active_persona
                                                .as_ref()
                                                .and_then(|p| p.profile.personality),
                                        )
                                        .prompt_block();
                                    let (exposure, tools) = session_catalog(project, Some(&caveats), plan_active, disposition, true, None);
                                    let preview_sink = newt_core::agentic::request_report::ReportSink::new();
                                    let scoped_system = (exposure.project.is_some() && !matches!(last_override, Ok(Some(_)))).then(|| {
                                        crate::assemble_session_prompt(
                                            workspace,
                                            &memory,
                                            active_persona.as_ref(),
                                            &active_conversation_id,
                                            &cfg,
                                            Some(&preview_sink),
                                            Some(&exposure),
                                        )
                                    });
                                    let turn = crate::turn_system::assemble_turn_system(
                                        &crate::turn_system::TurnSystemParts {
                                            ws_state: &ws_state,
                                            session_cwd: &session_cwd,
                                            runtime: &runtime_ctx,
                            components: &turn_components,
                                            system: scoped_system.as_deref().unwrap_or(&system),
                                            session_controls: &controls,
                                            communication_style: &communication_style,
                                            is_clarification_answer: false,
                                            decision_notes: "",
                                        },
                                    );
                                    // Session annotations (identity/provider labels) plus
                                    // this turn's; a later label replaces an earlier one,
                                    // as `ReportSink::annotate` does.
                                    let mut notes = if scoped_system.is_some() {
                                        preview_sink.snapshot_notes()
                                    } else {
                                        report_sink.snapshot_notes()
                                    };
                                    for n in turn.notes {
                                        notes.retain(|k| k.label != n.label);
                                        notes.push(n);
                                    }
                                    // `card` off sends no second system message.
                                    let mut system_texts = vec![turn.text];
                                    if turn_components.is_on_id("card") {
                                        system_texts.push(
                                            newt_core::agentic::request_preview::active_prompt_card_preview(
                                                &exposure, &intake,
                                            ),
                                        );
                                    }
                                    newt_core::agentic::request_preview::RequestSnapshot {
                                        system_texts,
                                        tools: newt_core::agentic::request_preview::wire_tools(
                                            inf_kind, choice.api, &tools,
                                        ),
                                        notes,
                                        omitted: "the per-turn head blocks (working memory, \
                                            code evidence, experience, plan); the harness's \
                                            observed-report system text. SmartHarness checks \
                                            the conversation when sending. The active-prompt card uses placeholder \
                                            prompt addresses and a stand-in action-shaped task, \
                                            and the tool budget is the last turn's. Anthropic and \
                                            Responses join system messages on the wire; they are \
                                            listed separately here."
                                            .to_string(),
                                    }
                                    .report()
                                    .map_err(|e| e.to_string())
                                });
                            match preview {
                                Ok(report) => {
                                    print_newt(
                                        "next request (preview; nothing sent):",
                                        color,
                                        verbose,
                                    );
                                    for line in report.to_markdown().lines() {
                                        print_newt(line, color, verbose);
                                    }
                                }
                                Err(e) => print_newt(&format!("error: {e}"), color, verbose),
                            }
                        } else if rest == "show" {
                            // Build the outbound message set fresh and render a
                            // compact per-message breakdown so the operator can
                            // see exactly what fills the window right now.
                            let msgs = memory.build_messages("", "");
                            let mut total = 0usize;
                            print_newt("context contents (freshly built):", color, verbose);
                            for (i, m) in msgs.iter().enumerate() {
                                let chars = m.content.chars().count();
                                total += chars;
                                let preview: String =
                                    m.content.chars().take(60).collect::<String>();
                                let preview = preview.replace('\n', " ");
                                print_newt(
                                    &format!(
                                        "  [{i:>2}] {:<9} {chars:>7} chars  {preview}",
                                        m.role.as_str()
                                    ),
                                    color,
                                    verbose,
                                );
                            }
                            print_newt(
                                &format!(
                                    "  total: {} messages, {total} chars (~{} tokens)",
                                    msgs.len(),
                                    total / 4
                                ),
                                color,
                                verbose,
                            );
                        } else {
                            let result = handle_context_command(
                                rest,
                                &cfg,
                                context_manager_override,
                                &context_features_override,
                                inf_kind,
                            );
                            for line in &result.lines {
                                print_newt(line, color, verbose);
                            }
                            if let Some(m) = result.set_manager {
                                context_manager_override = Some(m);
                            }
                            if let Some((f, on)) = result.set_feature {
                                context_features_override.set(f, Some(on));
                            }
                            if let Some(sz) = result.set_budget {
                                context_size_override = if sz == 0 { None } else { Some(sz) };
                            }
                            if let Some(policy) = result.set_compaction_trigger_policy {
                                // Through the SAME writer `/settings
                                // compaction` uses (#2009 PR7), so the verb and
                                // the field cannot set different policies.
                                match policy {
                                    CompactionTriggerPolicyOverride::Set(policy) => {
                                        newt_core::process_env::set_var(
                                            "NEWT_COMPACTION_TRIGGER",
                                            policy.keyword(),
                                        );
                                    }
                                    CompactionTriggerPolicyOverride::Reset => {
                                        newt_core::process_env::remove_var(
                                            "NEWT_COMPACTION_TRIGGER",
                                        );
                                    }
                                }
                            }
                        }
                        surface.save_history();
                        println!();
                        continue;
                    }
                    if let Some(fact) = task.trim_start_matches('/').strip_prefix("remember ") {
                        // Route the fact through MemoryManager::add_note —
                        // the first note-capable provider (NoteStore) wins.
                        match memory.add_note(fact) {
                            Ok(()) => {
                                // #2085 PR-E2: journal the append, not the
                                // note. The size crosses; the operator's words
                                // do not.
                                crate::event_receipt::note_appended(fact.len());
                                print_newt(&format!("Noted: {fact}"), color, verbose);
                            }
                            Err(e) => print_newt(&format!("error: {e}"), color, verbose),
                        }
                        println!();
                        continue;
                    }
                    // `/new` · `/restart` finalize the current conversation and
                    // drop into a fresh one; `/new --keep [title]` SWITCHES to a
                    // fresh one but leaves the outgoing OPEN and resumable
                    // (#1030, #3571; it was `/start`). All stay in the session —
                    // `/exit` · `/quit` · vi `:wq` leave. `/end` is a retired
                    // pointer. The `end_reason`, the message, and (for --keep)
                    // an optional pre-title are what differ.
                    let slash_verb = task.trim_start_matches('/');
                    let (verb, verb_arg) = slash_verb
                        .split_once(char::is_whitespace)
                        .map_or((slash_verb, ""), |(v, a)| (v, a.trim()));
                    let rotation = crate::rotation(verb, verb_arg);
                    if let Some(rotation) = rotation {
                        let reason = rotation.reason;
                        let verb_arg = rotation.title;
                        // #1030: `/new --keep` SWITCHES (leaves the outgoing conversation
                        // OPEN), so it does NOT finalize — skip close-time note
                        // extraction, which is a finalization action (running it on
                        // a still-open conversation also double-extracts when it is
                        // later /resumed and /ended). The finalizers (/new · /end ·
                        // /restart) extract as before; 19.4: extraction runs BEFORE
                        // the reset below wipes the history it reads, and failure
                        // never blocks the reset.
                        if rotation.finalizes() && smart_config.is_none() {
                            let close_complete = build_session_summarizer(
                                &sum_cfg,
                                &cfg,
                                &inf_url,
                                &inf_model,
                                inf_kind,
                                &inf_key,
                                Some(mem_budget),
                                color,
                                run_allowance.clone(),
                            );
                            if let Some(notice) = tokio::task::block_in_place(|| {
                                rt.block_on(run_close_extraction(
                                    extract_on_close,
                                    ephemeral_session,
                                    turns_this_conversation,
                                    &mut memory,
                                    &close_complete,
                                ))
                            }) {
                                print_newt(&notice, color, verbose);
                            }
                        }
                        let outgoing_id = active_conversation_id.clone();
                        // #1030: does the outgoing conversation have a durable
                        // row (an accepted prompt receipt, a completed turn, or
                        // an explicitly titled `/start`)? Prompt-only
                        // conversations survive failed/cancelled inference and
                        // remain resumable. Only an unrecorded or ephemeral
                        // conversation has no row.
                        let outgoing_durable = conversation_store
                            .as_ref()
                            .is_some_and(|store| store.exists(&outgoing_id).unwrap_or(false));
                        if let Some(store) = conversation_store.as_ref() {
                            // `/start` leaves the outgoing conversation OPEN so it
                            // stays resumable via `/resume`; the finalizers mark it
                            // ended (`end_reason`, shown as ✓ in `/resume`). Only
                            // when durable content exists — a truly untouched
                            // conversation has no row to resolve, while a
                            // prompt-only conversation does.
                            if rotation.finalizes() && outgoing_durable {
                                if let Err(e) = store.end_conversation(&outgoing_id, reason) {
                                    print_newt(
                                        &format!("warning: could not mark conversation ended: {e}"),
                                        color,
                                        verbose,
                                    );
                                }
                            }
                            // #1030: hand the outgoing conversation back — this
                            // process is no longer its live owner, so another newt
                            // (or a later /resume) may take it.
                            let _ = store.release(&outgoing_id);
                        }
                        turns_this_conversation = 0;
                        let mut reset_ctx = ConversationResetContext {
                            cfg: &cfg,
                            memory: &mut memory,
                            system: &mut system,
                            conversation_id: &mut active_conversation_id,
                            mode_states: &conversation_mode_states,
                            sink: Some(&*report_sink),
                        };
                        let started = handle_new_conversation(
                            workspace,
                            active_persona.as_ref(),
                            &mut reset_ctx,
                            &mut compress_state,
                            &mut session_opted_fresh,
                            &mut ConversationScopedState {
                                scratchpad: &scratchpad_store,
                                step_ledger,
                                active_prompt_context: &mut active_prompt_context,
                            },
                        );
                        active_prompt_context = None;
                        pending_clarification = None;
                        interrupted_objective = None;
                        ephemeral_artifact_store =
                            session_artifact_store(ephemeral_session, &active_conversation_id)?;
                        // #1662: `/new` starts a new CONVERSATION, not a new
                        // SESSION — the process, the tab, and the Herdr pane are
                        // all unchanged — so it deliberately emits no lifecycle
                        // event and does not touch ownership.
                        //
                        // An earlier revision of this PR re-anchored ownership
                        // here to `active_conversation_id`. That put two
                        // different kinds of identity in one field: startup
                        // stamped a session id, `/new` stamped a conversation
                        // id, and an observer had no way to tell which it held.
                        // A pane that had adopted the session then saw later
                        // events under an id it did not recognize. Ownership is
                        // now set once at startup and never becomes stale
                        // because it never changes.
                        //
                        // Conversation identity is tracked separately (the
                        // store's `active_conversation_id`). If Herdr should one
                        // day display it, that is a distinct field carrying a
                        // distinct id — not a second meaning on this one.
                        // #1030: pre-title a `/start <title>` conversation by
                        // creating its (empty) record up front, so it appears in
                        // `/resume` with that title immediately; the first turn
                        // then appends rather than deriving a title. Then claim the
                        // new conversation for THIS process (a brand-new id — the
                        // claim is always granted).
                        if let Some(store) = conversation_store.as_ref() {
                            if reason == "keep" && !verb_arg.is_empty() {
                                let _ = store.create_with_id(
                                    &active_conversation_id,
                                    verb_arg,
                                    active_persona.as_ref().map(|p| p.name.as_str()),
                                );
                            }
                            let _ = store.claim(&active_conversation_id);
                        }
                        // #1668: `/new` · `/clear` · `/end` · `/restart` ·
                        // `/start` are conversation boundaries too — reset the
                        // session posture to the invocation baseline so the
                        // fresh conversation does not inherit the outgoing
                        // one's pinned backend or dials (review finding 2). A
                        // brand-new conversation has no pin, so this is the
                        // reset half only.
                        let pin_restore = restore_preference_pin(ConversationPreferenceSwitch {
                            store: conversation_store.as_ref(),
                            conversation_id: &active_conversation_id,
                            baseline: &preference_baseline,
                            persona: active_persona.as_ref(),
                            pending: &mut pending_preference_actions,
                            base_provider: &mut base_provider,
                            base_model: &mut base_model,
                            cfg: &cfg,
                            choice: &mut choice,
                            inf_url: &mut inf_url,
                            inf_model: &mut inf_model,
                            inf_kind: &mut inf_kind,
                            inf_key: &mut inf_key,
                            inf_context_window: &mut inf_context_window,
                            color,
                            verbose,
                        });
                        // ADR blocker 4: a conversation switch that could not
                        // establish the incoming pin leaves this tab degraded,
                        // and the loop refuses turns until it is resolved.
                        tabs.active_mut().pin_degraded = pin_restore.degraded;
                        if pin_restore.url_changed {
                            dgx_rx = if verbose {
                                dgx_probe::DgxTelemetry::try_connect(&inf_url)
                                    .map(|d| d.into_sampler(2))
                            } else {
                                None
                            };
                        }
                        // Step 26.4 (#583): drop scratchpad state so a fresh task
                        // never inherits the previous conversation's variables.
                        {
                            use newt_core::ScratchpadStore;
                            scratchpad_store.clear();
                            worktree_session.lift();
                        }
                        // Step 26.5.4 (#582): drop the semantic index + re-arm
                        // indexing so the next task re-indexes (picks up edits).
                        {
                            use newt_core::SemanticIndex;
                            semantic_index.clear();
                            if let Some(warmup) = semantic_warmup.take() {
                                // Iteration #4: a stale-corpus embed must not
                                // keep burning cores into the fresh session.
                                warmup.handle.abort();
                                drop(warmup.job);
                            }
                        }
                        semantic_indexed = false;
                        // #1387: pins/exclusions and search cockpit state are
                        // session-task scoped — clear with the index on /new.
                        retrieval_steer.clear();
                        index_status = newt_core::IndexStatus::default();
                        last_search = None;
                        nav_session.clear();
                        // #1285: drop the where_is index too so /new re-derives it
                        // (picks up file adds/removes on the next turn).
                        where_is_index = None;
                        if let Some(warmup) = nav_warmup.take() {
                            warmup.abort();
                        }
                        nav_warmup = spawn_nav_warmup(
                            &rt,
                            workspace,
                            &cfg,
                            &index_status,
                            newt_core::config::context_index_enabled(&cfg),
                        );
                        // Step 26.6a (#585): the experiential ledger is INTENTIONALLY
                        // NOT cleared here — it is cross-task by design (a later task
                        // reuses earlier lessons). It is dropped only at session end.
                        // Step 26.6b (#586): the plan ledger IS cleared — it is
                        // task-specific (a new task gets a fresh plan).
                        {
                            use newt_core::StepLedger;
                            step_ledger.clear();
                        }
                        let msg = close_out_message(reason, &started, outgoing_durable);
                        print_newt(&msg, color, verbose);
                        surface.save_history();
                        println!();
                        // #1030: /end now finalizes-and-CONTINUES like /new and
                        // /restart (it no longer exits the program) — /exit ·
                        // /quit · vi :wq are the leave-the-session verbs.
                        continue;
                    }
                    // #1030: `/rename <title>` retitles the CURRENT conversation
                    // so it is easy to find later in `/resume` (titles are what
                    // `/resume` lists and searches). Renaming before the first
                    // turn pre-titles an (empty) record so it shows up titled.
                    // `/name <title>` is the ergonomic alias — same path, same
                    // semantics (#1736). Keep `/rename` for backward compat.
                    if verb == "rename" || verb == "name" {
                        match conversation_store.as_ref() {
                            Some(store) => {
                                let title = verb_arg.trim();
                                if title.is_empty() {
                                    print_newt(
                                        &format!("usage: /{verb} <new title>"),
                                        color,
                                        verbose,
                                    );
                                } else {
                                    // #1030: match on exists() so a transient store
                                    // error (SQLITE_BUSY / NFS IO under concurrent-
                                    // newt contention) can NEVER read as "absent" and
                                    // route into create_with_id, whose INSERT OR
                                    // REPLACE would destroy the live conversation and
                                    // CASCADE-drop its turns. The save path guards the
                                    // same hazard with `exists()?`.
                                    match store.exists(&active_conversation_id) {
                                        Ok(true) => {
                                            match store.rename(&active_conversation_id, title) {
                                                Ok(()) => {
                                                    // #2085 PR-E2: the id
                                                    // travels, the title does
                                                    // not. `/rename` and
                                                    // `/name` are two routes.
                                                    crate::event_receipt::conversation_titled(
                                                        verb,
                                                        &active_conversation_id,
                                                        false,
                                                    );
                                                    print_newt(
                                                        &format!(
                                                            "Renamed this conversation to \"{title}\"."
                                                        ),
                                                        color,
                                                        verbose,
                                                    );
                                                }
                                                Err(e) => print_newt(
                                                    &format!("could not rename: {e}"),
                                                    color,
                                                    verbose,
                                                ),
                                            }
                                        }
                                        Ok(false) => match store.create_with_id(
                                            &active_conversation_id,
                                            title,
                                            active_persona.as_ref().map(|p| p.name.as_str()),
                                        ) {
                                            Ok(()) => {
                                                // The create arm is a DIFFERENT
                                                // fact — the row did not exist
                                                // — so it journals as `title`,
                                                // not `rename`.
                                                crate::event_receipt::conversation_titled(
                                                    verb,
                                                    &active_conversation_id,
                                                    true,
                                                );
                                                print_newt(
                                                    &format!(
                                                        "Titled this conversation \"{title}\"."
                                                    ),
                                                    color,
                                                    verbose,
                                                );
                                            }
                                            Err(e) => print_newt(
                                                &format!("could not title: {e}"),
                                                color,
                                                verbose,
                                            ),
                                        },
                                        Err(e) => print_newt(
                                            &format!("could not rename (store error: {e})"),
                                            color,
                                            verbose,
                                        ),
                                    }
                                }
                            }
                            None => print_newt(EPHEMERAL_SESSION_NOTICE, color, verbose),
                        }
                        surface.save_history();
                        println!();
                        continue;
                    }
                    let slash_body = task.trim_start_matches('/');
                    // #2009 PR6b: ONE conversation-ops arm, two doors.
                    // `/conversation <sub>` is retired into `/resume <sub>`;
                    // both parse with the same parser and run the same handler,
                    // so the fold cannot drift. `/resume` alone is BROWSE and is
                    // handled further down — only the named subcommands come
                    // here.
                    if slash_body == "conversation"
                        || slash_body.starts_with("conversation ")
                        || crate::resume_conversation_subcommand(slash_body)
                    {
                        let conversation_id_before = active_conversation_id.clone();
                        // #1669 PR-A blocker 2: `/conversation restore` selects a
                        // conversation, so it goes through the SAME adoption seam
                        // `/resume` uses. Without this it could point a second tab
                        // at a conversation another tab already holds.
                        let restore_target = conversation_command_target(task);
                        let adopted_elsewhere = match (&restore_target, conversation_store.as_ref())
                        {
                            (Some(target), Some(store)) => {
                                let adopted = {
                                    let mut tab_ctx = tab_ctx!(store);
                                    crate::tab_switch::adopt_conversation(
                                        &mut tab_ctx,
                                        &mut tabs,
                                        target,
                                    )
                                };
                                match adopted {
                                    Err(e) => {
                                        print_newt(
                                            &crate::tab_switch::refusal_text(&e),
                                            color,
                                            verbose,
                                        );
                                        true
                                    }
                                    Ok(crate::tab_switch::Adopted::ActivatedExistingTab {
                                        index,
                                        outcome,
                                    }) => {
                                        print_newt(
                                            &format!(
                                                "tab {} — already open there, switched to it",
                                                index + 1
                                            ),
                                            color,
                                            verbose,
                                        );
                                        if let Some(d) = &outcome.degraded {
                                            print_newt(
                                                &format!(
                                                    "{} — turns are refused on this tab until \
                                                     the pin is in force (`/tab retry`)",
                                                    d.summary()
                                                ),
                                                color,
                                                verbose,
                                            );
                                        }
                                        if outcome.url_changed && verbose {
                                            dgx_rx = dgx_probe::DgxTelemetry::try_connect(&inf_url)
                                                .map(|d| d.into_sampler(2));
                                        }
                                        true
                                    }
                                    Ok(_) => false,
                                }
                            }
                            _ => false,
                        };
                        if adopted_elsewhere {
                            surface.save_history();
                            println!();
                            continue;
                        }
                        match conversation_store.as_ref() {
                            Some(store) => {
                                let mut conversation_ctx = ConversationCommandContext {
                                    cfg: &cfg,
                                    store,
                                    persona_store: &persona_store,
                                    workspace,
                                    memory: &mut memory,
                                    system: &mut system,
                                    active_persona: &mut active_persona,
                                    active_conversation_id: &mut active_conversation_id,
                                    compress_state: &mut compress_state,
                                    scratchpad: &scratchpad_store
                                        as &dyn newt_core::ScratchpadStore,
                                    step_ledger: step_ledger as &dyn newt_core::StepLedger,
                                    active_prompt_context: &mut active_prompt_context,
                                    mode_states: &conversation_mode_states,
                                    sink: Some(&*report_sink),
                                };
                                match crate::conversation_op_plan(task) {
                                    // A retired MUTATOR redirects and changes
                                    // nothing — the rule `/thinking` set. A
                                    // retired READ still reads (§3.3), which is
                                    // why this is decided per subcommand and
                                    // not per verb.
                                    Ok(crate::ConversationOpPlan::Redirect(msg)) => {
                                        print_newt(&msg, color, verbose);
                                    }
                                    // Every destructive op asks first, and names
                                    // what is lost. Anything but `yes` deletes
                                    // nothing; a surface that cannot ask (a
                                    // pipe, EOF, Esc) declines rather than
                                    // assuming consent.
                                    Ok(crate::ConversationOpPlan::Confirm { prompt, id }) => {
                                        let answered = crate::confirm_conversation_delete(
                                            &ask_surface,
                                            &prompt,
                                        );
                                        if answered {
                                            show_conversation(handle_conversation_command(
                                                &format!("/conversation delete {id}"),
                                                &mut conversation_ctx,
                                            ));
                                        } else {
                                            print_newt(
                                                "delete cancelled — nothing was removed",
                                                color,
                                                verbose,
                                            );
                                        }
                                    }
                                    Ok(crate::ConversationOpPlan::Run) => {
                                        show_conversation(handle_conversation_command(
                                            task,
                                            &mut conversation_ctx,
                                        ));
                                    }
                                    Err(e) => print_newt(&format!("error: {e}"), color, verbose),
                                }
                            }
                            None => print_newt(EPHEMERAL_SESSION_NOTICE, color, verbose),
                        }
                        if active_conversation_id != conversation_id_before {
                            interrupted_objective = None;
                            let store = conversation_store.as_ref().ok_or_else(|| {
                                anyhow::anyhow!("durable conversation restore lost its store")
                            })?;
                            // #1668: a conversation boundary (`/conversation
                            // restore` AND `/conversation new`) — reset the
                            // session to the invocation baseline, then apply
                            // whatever THIS conversation pinned.
                            let url_changed =
                                restore_preference_pin(ConversationPreferenceSwitch {
                                    store: Some(store),
                                    conversation_id: &active_conversation_id,
                                    baseline: &preference_baseline,
                                    persona: active_persona.as_ref(),
                                    pending: &mut pending_preference_actions,
                                    base_provider: &mut base_provider,
                                    base_model: &mut base_model,
                                    cfg: &cfg,
                                    choice: &mut choice,
                                    inf_url: &mut inf_url,
                                    inf_model: &mut inf_model,
                                    inf_kind: &mut inf_kind,
                                    inf_key: &mut inf_key,
                                    inf_context_window: &mut inf_context_window,
                                    color,
                                    verbose,
                                });
                            tabs.active_mut().pin_degraded = url_changed.degraded.clone();
                            let url_changed = url_changed.url_changed;
                            if url_changed {
                                dgx_rx = if verbose {
                                    dgx_probe::DgxTelemetry::try_connect(&inf_url)
                                        .map(|d| d.into_sampler(2))
                                } else {
                                    None
                                };
                            }
                            pending_clarification = match active_prompt_context.as_ref() {
                                Some(parent) => match rehydrate_pending_clarification(
                                    store,
                                    &active_conversation_id,
                                    parent,
                                ) {
                                    Ok(pending) => pending,
                                    Err(e) => {
                                        return Err(anyhow::anyhow!(
                                            "could not safely restore a pending clarification: {e}"
                                        ));
                                    }
                                },
                                None => None,
                            };
                            if let Some(pending) = pending_clarification.as_ref() {
                                print_newt(&restored_clarification_notice(pending), color, verbose);
                            }
                        }
                        surface.save_history();
                        println!();
                        continue;
                    }
                    // #1030: `/resume` — find and reopen a past conversation,
                    // listed by liveness and searchable. Bare = browse; <query> =
                    // FTS5 search (or an id/prefix to open directly); <n> = pick
                    // the n-th row from the last listing. Reopening is claim-guarded
                    // so a conversation a live newt already holds is refused.
                    // `/recall` is here too: it retired into `/resume find`
                    // (#2009 PR6) and `parse_resume_command` reads it as that,
                    // so the retired verb runs the replacement's code rather
                    // than a second copy of it — one arm, two doors.
                    if slash_body == "resume"
                        || slash_body.starts_with("resume ")
                        || slash_body == "recall"
                        || slash_body.starts_with("recall ")
                    {
                        match conversation_store.as_ref() {
                            Some(store) => {
                                let target: Option<String> = match parse_resume_command(task) {
                                    ResumeCommand::Browse => {
                                        match resume_browse_message(store, &active_conversation_id)
                                        {
                                            Ok((msg, ids)) => {
                                                last_resume_listing = ids;
                                                print_newt(&msg, color, verbose);
                                            }
                                            Err(e) => {
                                                print_newt(&format!("error: {e}"), color, verbose);
                                            }
                                        }
                                        None
                                    }
                                    // #2009 PR6: the read-only half —
                                    // `/resume find` and the retired `/recall`
                                    // it absorbed. It SHOWS and returns None,
                                    // so nothing is reopened; the same
                                    // renderers `/recall` used, unchanged.
                                    ResumeCommand::Find(query) => {
                                        let rendered = if query.is_empty() {
                                            recall_browse_message(store)
                                        } else {
                                            recall_search_message(store, &query)
                                        };
                                        match rendered {
                                            Ok(msg) => print_newt(&msg, color, verbose),
                                            Err(e) => {
                                                print_newt(&format!("error: {e}"), color, verbose);
                                            }
                                        }
                                        None
                                    }
                                    ResumeCommand::Select(n) => {
                                        match n
                                            .checked_sub(1)
                                            .and_then(|i| last_resume_listing.get(i))
                                        {
                                            Some(id) => Some(id.clone()),
                                            None => {
                                                print_newt(
                                                    "no such row — run /resume to list, then /resume <n>",
                                                    color,
                                                    verbose,
                                                );
                                                None
                                            }
                                        }
                                    }
                                    ResumeCommand::Query(token) => {
                                        // #1030/#1671: the SAME consolidated
                                        // resolver startup `--resume <name>`
                                        // uses — id/prefix, then title (exact,
                                        // unique substring), then ambiguity,
                                        // then FTS as the listing fallback.
                                        match crate::resolve_resume_target(&store.list()?, &token) {
                                            crate::ResumeNameResolve::Resolved(id) => Some(id),
                                            crate::ResumeNameResolve::Ambiguous(cands) => {
                                                match resume_ambiguous_message(
                                                    store,
                                                    &token,
                                                    &cands,
                                                    &active_conversation_id,
                                                ) {
                                                    Ok((msg, ids)) => {
                                                        last_resume_listing = ids;
                                                        print_newt(&msg, color, verbose);
                                                    }
                                                    Err(e) => print_newt(
                                                        &format!("error: {e}"),
                                                        color,
                                                        verbose,
                                                    ),
                                                }
                                                None
                                            }
                                            crate::ResumeNameResolve::NotFound => {
                                                match resume_search_message(
                                                    store,
                                                    &token,
                                                    &active_conversation_id,
                                                ) {
                                                    Ok((msg, ids)) => {
                                                        last_resume_listing = ids;
                                                        print_newt(&msg, color, verbose);
                                                    }
                                                    Err(e) => print_newt(
                                                        &format!("error: {e}"),
                                                        color,
                                                        verbose,
                                                    ),
                                                }
                                                None
                                            }
                                        }
                                    }
                                };
                                if let Some(id) = target {
                                    // #1669 PR-A blocker 2: ask the ONE
                                    // tab-aware adoption seam first. It decides
                                    // whether this conversation is already open
                                    // in another tab — in which case that tab
                                    // is ACTIVATED rather than a second tab
                                    // being pointed at the same row.
                                    //
                                    // The two verbs stay distinct: activation
                                    // is baseline reset ⊕ the target's pin and
                                    // is history-independent; resume (below) is
                                    // a sparse overlay over live state.
                                    let adopted = {
                                        let mut tab_ctx = tab_ctx!(store);
                                        crate::tab_switch::adopt_conversation(
                                            &mut tab_ctx,
                                            &mut tabs,
                                            &id,
                                        )
                                    };
                                    let handled = match adopted {
                                        Err(e) => {
                                            print_newt(
                                                &crate::tab_switch::refusal_text(&e),
                                                color,
                                                verbose,
                                            );
                                            true
                                        }
                                        Ok(crate::tab_switch::Adopted::ActivatedExistingTab {
                                            index,
                                            outcome,
                                        }) => {
                                            print_newt(
                                                &format!(
                                                    "tab {} — already open there, switched to it",
                                                    index + 1
                                                ),
                                                color,
                                                verbose,
                                            );
                                            // P1: `!pin` must be visible here
                                            // too — never discovered later by a
                                            // surprise turn refusal.
                                            if let Some(d) = &outcome.degraded {
                                                print_newt(
                                                    &format!(
                                                        "{} — turns are refused on this tab \
                                                         until the pin is in force (`/tab retry`)",
                                                        d.summary()
                                                    ),
                                                    color,
                                                    verbose,
                                                );
                                            }
                                            if outcome.url_changed && verbose {
                                                dgx_rx =
                                                    dgx_probe::DgxTelemetry::try_connect(&inf_url)
                                                        .map(|d| d.into_sampler(2));
                                            }
                                            true
                                        }
                                        Ok(crate::tab_switch::Adopted::AlreadyHere) => false,
                                        Ok(crate::tab_switch::Adopted::ProceedInActiveTab) => false,
                                    };
                                    if handled {
                                        // The seam did the work.
                                    } else if id == active_conversation_id {
                                        // #1030: resuming the CURRENT conversation is a
                                        // no-op — short-circuit so we never release +
                                        // (fail to) re-acquire our own claim, nor reset
                                        // this session's turn count (which would suppress
                                        // its close-time note extraction).
                                        print_newt("already in this conversation.", color, verbose);
                                    } else {
                                        // Claim-guard: refuse to reopen a conversation a
                                        // DIFFERENT live newt holds (that would mix turns).
                                        match store.claim(&id) {
                                            Ok(newt_core::ClaimOutcome::HeldBy { host, pid }) => {
                                                print_newt(
                                                &format!(
                                                    "conversation {} is open in another newt \
                                                     (pid {pid} on {host}) — /resume a different one",
                                                    short_conversation_id(&id)
                                                ),
                                                color,
                                                verbose,
                                            );
                                            }
                                            Ok(newt_core::ClaimOutcome::Claimed) => {
                                                let outgoing = active_conversation_id.clone();
                                                if outgoing != id {
                                                    let _ = store.release(&outgoing);
                                                }
                                                let mut resume_ctx = ConversationCommandContext {
                                                    cfg: &cfg,
                                                    store,
                                                    persona_store: &persona_store,
                                                    workspace,
                                                    memory: &mut memory,
                                                    system: &mut system,
                                                    active_persona: &mut active_persona,
                                                    active_conversation_id:
                                                        &mut active_conversation_id,
                                                    compress_state: &mut compress_state,
                                                    scratchpad: &scratchpad_store
                                                        as &dyn newt_core::ScratchpadStore,
                                                    step_ledger: step_ledger
                                                        as &dyn newt_core::StepLedger,
                                                    active_prompt_context:
                                                        &mut active_prompt_context,
                                                    mode_states: &conversation_mode_states,
                                                    sink: Some(&*report_sink),
                                                };
                                                match resume_session_conversation(
                                                    &mut resume_ctx,
                                                    &id,
                                                ) {
                                                    Ok(banner) => {
                                                        turns_this_conversation = 0;
                                                        interrupted_objective = None;
                                                        // #1668: conversation boundary —
                                                        // reset to the invocation
                                                        // baseline, then apply THIS
                                                        // conversation's pin.
                                                        let pin_restore = restore_preference_pin(
                                                            ConversationPreferenceSwitch {
                                                                store: Some(store),
                                                                conversation_id:
                                                                    &active_conversation_id,
                                                                baseline: &preference_baseline,
                                                                persona: active_persona.as_ref(),
                                                                pending:
                                                                    &mut pending_preference_actions,
                                                                base_provider: &mut base_provider,
                                                                base_model: &mut base_model,
                                                                cfg: &cfg,
                                                                choice: &mut choice,
                                                                inf_url: &mut inf_url,
                                                                inf_model: &mut inf_model,
                                                                inf_kind: &mut inf_kind,
                                                                inf_key: &mut inf_key,
                                                                inf_context_window:
                                                                    &mut inf_context_window,
                                                                color,
                                                                verbose,
                                                            },
                                                        );
                                                        tabs.active_mut().pin_degraded =
                                                            pin_restore.degraded;
                                                        if pin_restore.url_changed {
                                                            dgx_rx = if verbose {
                                                                dgx_probe::DgxTelemetry::try_connect(
                                                                    &inf_url,
                                                                )
                                                                .map(|d| d.into_sampler(2))
                                                            } else {
                                                                None
                                                            };
                                                        }
                                                        pending_clarification = match active_prompt_context.as_ref() {
                                                            Some(parent) => match rehydrate_pending_clarification(
                                                                store,
                                                                &active_conversation_id,
                                                                parent,
                                                            ) {
                                                                Ok(pending) => pending,
                                                                Err(e) => {
                                                                    return Err(anyhow::anyhow!(
                                                                        "could not safely restore a pending clarification: {e}"
                                                                    ));
                                                                }
                                                            },
                                                            None => None,
                                                        };
                                                        show_resume(banner);
                                                        if let Some(pending) =
                                                            pending_clarification.as_ref()
                                                        {
                                                            print_newt(
                                                                &restored_clarification_notice(
                                                                    pending,
                                                                ),
                                                                color,
                                                                verbose,
                                                            );
                                                        }
                                                    }
                                                    Err(e) => {
                                                        // Restore failed — undo the swap: hand
                                                        // `id` back and re-claim the outgoing.
                                                        let _ = store.release(&id);
                                                        if outgoing != id {
                                                            let _ = store.claim(&outgoing);
                                                        }
                                                        print_newt(
                                                            &format!("could not resume: {e}"),
                                                            color,
                                                            verbose,
                                                        );
                                                    }
                                                }
                                            }
                                            Err(e) => print_newt(
                                                &format!("could not claim conversation: {e}"),
                                                color,
                                                verbose,
                                            ),
                                        }
                                    }
                                }
                            }
                            None => print_newt(EPHEMERAL_SESSION_NOTICE, color, verbose),
                        }
                        surface.save_history();
                        println!();
                        continue;
                    }
                    // #1030: /roadmap — author + view a Roadmap→Phase→Plan→Task
                    // tree; /tree renders the active roadmap (alias of /roadmap show).
                    if slash_body == "roadmap"
                        || slash_body.starts_with("roadmap ")
                        || slash_body == "plan"
                        || slash_body.starts_with("plan ")
                        || slash_body == "tree"
                    {
                        // #2009 PR12: `/tree` and `/plan` are retired doors
                        // onto `/roadmap`. A retired READ still reads; a
                        // retired MUTATOR redirects and changes nothing, so a
                        // habitual `/plan done` cannot half-work through a
                        // shim that is supposed to be dying.
                        let retired_door = slash_body == "tree"
                            || slash_body == "plan"
                            || slash_body.starts_with("plan ");
                        let cmd = if slash_body == "tree" {
                            "/roadmap tree".to_string()
                        } else if slash_body == "plan" {
                            "/roadmap".to_string()
                        } else if let Some(rest) = slash_body.strip_prefix("plan ") {
                            format!("/roadmap {rest}")
                        } else {
                            task.to_string()
                        };
                        if retired_door {
                            // `strip_prefix`, not `trim_start_matches('/')`:
                            // this parses a line THIS code just built, it is
                            // not a dispatch interception, and the site pin
                            // counts the latter. Using the interception shape
                            // here would inflate that count for a call that
                            // intercepts nothing.
                            let rest = cmd.strip_prefix('/').unwrap_or(&cmd);
                            let rest = rest.strip_prefix("roadmap").unwrap_or(rest).trim();
                            if !crate::roadmap_subcommand_reads(rest) {
                                print_newt(
                                    &format!(
                                        "/{slash_body} is retired — use `{cmd}` (nothing changed)"
                                    ),
                                    color,
                                    verbose,
                                );
                                surface.save_history();
                                println!();
                                continue;
                            }
                        }
                        match conversation_store.as_ref() {
                            Some(store) => {
                                match handle_roadmap_command(
                                    &cmd,
                                    store,
                                    &mut active_roadmap_id,
                                    &active_conversation_id,
                                    workspace,
                                ) {
                                    Ok(outcome) => {
                                        print_newt(&outcome.message, color, verbose);
                                        // #1030 resume-to-cursor: /roadmap next on a bound Plan
                                        // node switches to that node's conversation (same
                                        // claim-guarded restore as /resume).
                                        if let Some(target) = outcome.switch_to {
                                            // #1669 PR-A blocker 2: roadmap
                                            // navigation selects a conversation
                                            // too, so it asks the same seam.
                                            let adopted = {
                                                let mut tab_ctx = tab_ctx!(store);
                                                crate::tab_switch::adopt_conversation(
                                                    &mut tab_ctx,
                                                    &mut tabs,
                                                    &target,
                                                )
                                            };
                                            let elsewhere = match adopted {
                                                Err(e) => {
                                                    print_newt(
                                                        &crate::tab_switch::refusal_text(&e),
                                                        color,
                                                        verbose,
                                                    );
                                                    true
                                                }
                                                Ok(
                                                    crate::tab_switch::Adopted::ActivatedExistingTab {
                                                        index,
                                                        ..
                                                    },
                                                ) => {
                                                    print_newt(
                                                        &format!(
                                                            "tab {} — that node's conversation is \
                                                             already open there, switched to it",
                                                            index + 1
                                                        ),
                                                        color,
                                                        verbose,
                                                    );
                                                    true
                                                }
                                                Ok(_) => false,
                                            };
                                            if elsewhere {
                                                // handled by the seam
                                            } else if target != active_conversation_id {
                                                match store.claim(&target) {
                                                    Ok(newt_core::ClaimOutcome::HeldBy {
                                                        host,
                                                        pid,
                                                    }) => print_newt(
                                                        &format!(
                                                            "that node's conversation is open in \
                                                             another newt (pid {pid} on {host}) — \
                                                             not switching",
                                                        ),
                                                        color,
                                                        verbose,
                                                    ),
                                                    Ok(newt_core::ClaimOutcome::Claimed) => {
                                                        let outgoing =
                                                            active_conversation_id.clone();
                                                        let _ = store.release(&outgoing);
                                                        let mut ctx = ConversationCommandContext {
                                                            cfg: &cfg,
                                                            store,
                                                            persona_store: &persona_store,
                                                            workspace,
                                                            memory: &mut memory,
                                                            system: &mut system,
                                                            active_persona: &mut active_persona,
                                                            active_conversation_id:
                                                                &mut active_conversation_id,
                                                            compress_state: &mut compress_state,
                                                            scratchpad: &scratchpad_store
                                                                as &dyn newt_core::ScratchpadStore,
                                                            step_ledger: step_ledger
                                                                as &dyn newt_core::StepLedger,
                                                            active_prompt_context:
                                                                &mut active_prompt_context,
                                                            mode_states: &conversation_mode_states,
                                                            sink: Some(&*report_sink),
                                                        };
                                                        match resume_session_conversation(
                                                            &mut ctx, &target,
                                                        ) {
                                                            Ok(banner) => {
                                                                turns_this_conversation = 0;
                                                                interrupted_objective = None;
                                                                // #1668: conversation
                                                                // boundary — reset to the
                                                                // invocation baseline, then
                                                                // apply THIS conversation's
                                                                // pin.
                                                                let url_changed =
                                                                    restore_preference_pin(
                                                                        ConversationPreferenceSwitch {
                                                                            store: Some(store),
                                                                            conversation_id: &active_conversation_id,
                                                                            baseline: &preference_baseline,
                                                                            persona: active_persona.as_ref(),
                                                                            pending: &mut pending_preference_actions,
                                                                            base_provider: &mut base_provider,
                                                                            base_model: &mut base_model,
                                                                            cfg: &cfg,
                                                                            choice: &mut choice,
                                                                            inf_url: &mut inf_url,
                                                                            inf_model: &mut inf_model,
                                                                            inf_kind: &mut inf_kind,
                                                                            inf_key: &mut inf_key,
                                                                            inf_context_window: &mut inf_context_window,
                                                                            color,
                                                                            verbose,
                                                                        },
                                                                    );
                                                                tabs.active_mut().pin_degraded =
                                                                    url_changed.degraded.clone();
                                                                let url_changed =
                                                                    url_changed.url_changed;
                                                                if url_changed {
                                                                    dgx_rx = if verbose {
                                                                        dgx_probe::DgxTelemetry::try_connect(&inf_url)
                                                                            .map(|d| d.into_sampler(2))
                                                                    } else {
                                                                        None
                                                                    };
                                                                }
                                                                pending_clarification = match active_prompt_context.as_ref() {
                                                                    Some(parent) => match rehydrate_pending_clarification(
                                                                        store,
                                                                        &active_conversation_id,
                                                                        parent,
                                                                    ) {
                                                                        Ok(pending) => pending,
                                                                        Err(e) => {
                                                                            return Err(anyhow::anyhow!(
                                                                                "could not safely restore a pending clarification: {e}"
                                                                            ));
                                                                        }
                                                                    },
                                                                    None => None,
                                                                };
                                                                show_resume(banner);
                                                                if let Some(pending) =
                                                                    pending_clarification.as_ref()
                                                                {
                                                                    print_newt(
                                                                        &restored_clarification_notice(pending),
                                                                        color,
                                                                        verbose,
                                                                    );
                                                                }
                                                            }
                                                            Err(e) => {
                                                                let _ = store.release(&target);
                                                                let _ = store.claim(&outgoing);
                                                                print_newt(
                                                                    &format!(
                                                                        "could not resume: {e}"
                                                                    ),
                                                                    color,
                                                                    verbose,
                                                                );
                                                            }
                                                        }
                                                    }
                                                    Err(e) => print_newt(
                                                        &format!(
                                                            "could not claim conversation: {e}"
                                                        ),
                                                        color,
                                                        verbose,
                                                    ),
                                                }
                                            }
                                        }
                                    }
                                    Err(e) => print_newt(&format!("error: {e}"), color, verbose),
                                }
                            }
                            None => print_newt(EPHEMERAL_SESSION_NOTICE, color, verbose),
                        }
                        surface.save_history();
                        println!();
                        continue;
                    }
                    if slash_body == "persona" || slash_body.starts_with("persona ") {
                        // `handle_persona_command` rotates `active_conversation_id`
                        // itself for the cases that start a new conversation
                        // (clear / set without --keep-context), so the per-session
                        // plan path follows (issue #220).
                        let persona_name_before = active_persona.as_ref().map(|p| p.name.clone());
                        let conversation_id_before = active_conversation_id.clone();
                        let mut reset_ctx = ConversationResetContext {
                            cfg: &cfg,
                            memory: &mut memory,
                            system: &mut system,
                            conversation_id: &mut active_conversation_id,
                            mode_states: &conversation_mode_states,
                            sink: Some(&*report_sink),
                        };
                        match handle_persona_command(
                            task,
                            workspace,
                            &persona_store,
                            &mut active_persona,
                            &mut reset_ctx,
                        ) {
                            Ok(msg) => print_newt(&msg, color, verbose),
                            Err(e) => print_newt(&format!("error: {e}"), color, verbose),
                        }
                        if active_conversation_id != conversation_id_before {
                            active_prompt_context = None;
                            pending_clarification = None;
                            interrupted_objective = None;
                            ephemeral_artifact_store =
                                session_artifact_store(ephemeral_session, &active_conversation_id)?;
                            // #1668 review-2 finding 1: `/persona clear` and
                            // `/persona set <name>` (without --keep-context)
                            // ROTATE the conversation id, which makes them
                            // conversation switches every bit as much as
                            // `/new` — and therefore subject to the same rule:
                            // reset the projected preference cells to the
                            // invocation baseline, and drop actions marked for
                            // the OUTGOING conversation so they cannot land on
                            // the incoming row. Without this the outgoing
                            // conversation's pinned dials stayed installed and
                            // silently outranked the incoming persona's own
                            // declared cognition/initiative (the CLI layer sits
                            // above the persona layer in `effective_*`).
                            //
                            // The freshly-minted conversation has no stored
                            // pin, so this is the reset half only — the same
                            // call the `/new` family makes above, deliberately
                            // reusing that seam rather than open-coding a
                            // second reset that could drift from it.
                            let url_changed =
                                restore_preference_pin(ConversationPreferenceSwitch {
                                    store: conversation_store.as_ref(),
                                    conversation_id: &active_conversation_id,
                                    baseline: &preference_baseline,
                                    persona: active_persona.as_ref(),
                                    pending: &mut pending_preference_actions,
                                    base_provider: &mut base_provider,
                                    base_model: &mut base_model,
                                    cfg: &cfg,
                                    choice: &mut choice,
                                    inf_url: &mut inf_url,
                                    inf_model: &mut inf_model,
                                    inf_kind: &mut inf_kind,
                                    inf_key: &mut inf_key,
                                    inf_context_window: &mut inf_context_window,
                                    color,
                                    verbose,
                                });
                            tabs.active_mut().pin_degraded = url_changed.degraded.clone();
                            let url_changed = url_changed.url_changed;
                            if url_changed && verbose {
                                dgx_rx = dgx_probe::DgxTelemetry::try_connect(&inf_url)
                                    .map(|d| d.into_sampler(2));
                            }
                        }
                        // FR-4 (#1041): only warn when this command actually
                        // activated a (possibly new) persona — not on every
                        // `/persona show`/`list` re-check of an unchanged one.
                        if active_persona.as_ref().map(|p| &p.name) != persona_name_before.as_ref()
                        {
                            warn_on_missing_bound_skills(
                                active_persona.as_ref(),
                                &cfg,
                                color,
                                verbose,
                            );
                            // Persona backend auto-route: repoint the session's
                            // wire target to the new persona's `backend:` (if any),
                            // exactly as `/backends <name>` would; a persona with no
                            // backend (or a cleared one) reverts to the baseline.
                            let url_changed = apply_persona_backend(
                                active_persona.as_ref(),
                                &base_provider,
                                &base_model,
                                &cfg,
                                &mut choice,
                                &mut inf_url,
                                &mut inf_model,
                                &mut inf_kind,
                                &mut inf_key,
                                &mut inf_context_window,
                                color,
                                verbose,
                            );
                            if url_changed && verbose {
                                dgx_rx = dgx_probe::DgxTelemetry::try_connect(&inf_url)
                                    .map(|d| d.into_sampler(2));
                            }
                        }
                        surface.save_history();
                        println!();
                        continue;
                    }
                    if slash_body == "loadout" || slash_body.starts_with("loadout ") {
                        // The audit companion to `/config`: show the active loadout's
                        // declared axes vs what actually resolved this session. Needs
                        // live session state (resolved model/endpoint, active profile,
                        // persona), so it lives here rather than in `dispatch_slash`.
                        let arg = slash_body.strip_prefix("loadout").unwrap_or("").trim();
                        if arg.is_empty() || arg == "show" {
                            let loadout_name =
                                std::env::var("NEWT_LOADOUT").ok().filter(|s| !s.is_empty());
                            let loadout = loadout_name.as_deref().and_then(|n| cfg.loadouts.get(n));
                            // Recompute the profile pick (pure) for its provenance.
                            let profile_env = std::env::var("NEWT_PROFILE").ok();
                            let bundle_env = std::env::var("NEWT_BUNDLE").ok();
                            let pick = cfg
                                .pick_active_profile(
                                    profile_env.as_deref(),
                                    bundle_env.as_deref(),
                                    choice
                                        .capabilities
                                        .family_for_route(
                                            &choice.route_destination(),
                                            choice.principal(),
                                        )
                                        .map(str::to_string)
                                        .as_deref(),
                                )
                                .ok()
                                .flatten();
                            let view = LoadoutView {
                                name: loadout_name.as_deref(),
                                loadout,
                                inf_url: &inf_url,
                                inf_model: &inf_model,
                                profile_pick: pick.as_ref(),
                                persona: active_persona.as_ref().map(|p| p.name.as_str()),
                            };
                            print_newt(&view.render(), color, verbose);
                        } else {
                            print_newt(
                                &format!("unknown /loadout subcommand '{arg}' — try /loadout show"),
                                color,
                                verbose,
                            );
                        }
                        surface.save_history();
                        println!();
                        continue;
                    }
                    // #1665: bare `/psyche` IS the panel now (`psyche edit` stays
                    // as a muscle-memory alias). The panel needs a rich-tui TTY;
                    // otherwise bare `/psyche` falls through to dispatch_slash,
                    // which renders the text status view — so piped, headless,
                    // and lean sessions keep a working `/psyche` with zero noise.
                    // Token-wise match (review v2 on #1665): `/psyche  edit`
                    // with doubled spaces is still the alias, while
                    // `/psyche edit extra` is NOT (it falls through to the
                    // dispatch usage error rather than silently dropping the
                    // extra argument).
                    // (Shared by the psyche panel gate here and the backend
                    // panel gate below, #1667.)
                    let panel_tokens: Vec<&str> = slash_body.split_whitespace().collect();
                    #[cfg(feature = "rich-tui")]
                    macro_rules! manage_caveats {
                        () => {{
                            let window = surface.open_panel(
                                PanelMode::Inline(crate::tools_panel::height()),
                            );
                            let status = match session_caveats.edit(window) {
                                Ok(true) => session_caveats.describe(workspace, &cfg),
                                Ok(false) => "Caveats unchanged.".to_owned(),
                                Err(error) => format!(
                                    "Caveats unavailable ({error}). Use /settings caveats developer or review."
                                ),
                            };
                            print_newt(&status, color, verbose);
                        }};
                    }
                    if let ["settings", "caveats", rest @ ..] = panel_tokens.as_slice() {
                        #[cfg(feature = "rich-tui")]
                        if rest.is_empty() && std::io::IsTerminal::is_terminal(&std::io::stdout()) {
                            manage_caveats!();
                            surface.save_history();
                            println!();
                            continue;
                        }
                        match session_caveats.change(rest) {
                            Ok(()) => print_newt(
                                &session_caveats.describe(workspace, &cfg),
                                color,
                                verbose,
                            ),
                            Err(reason) => print_newt(reason, color, verbose),
                        }
                        surface.save_history();
                        println!();
                        continue;
                    }
                    // #2938: `/settings system-prompt edit` needs the terminal
                    // (the editor) and the live system prompt, so it is the
                    // session's, ahead of the typed form (which refuses it).
                    if panel_tokens.as_slice() == ["settings", "system-prompt", "edit"] {
                        use crate::system_prompt_edit::{self as spe, Outcome};
                        let target = cfg.system_prompt_file().or_else(spe::default_target);
                        let Some(target) = target else {
                            print_newt(
                                "no config directory to keep a system prompt in; set [prompt] file",
                                color,
                                verbose,
                            );
                            continue;
                        };
                        let mut io = spe::RealIo::new(|cmd: &str| {
                            surface.run_bang_escape(cmd, color, verbose)
                        });
                        match spe::run(&mut io, &target, &system) {
                            Ok(Outcome::Saved) => {
                                let path = target.display().to_string();
                                let _ = crate::settings_form::apply_and_record(
                                    crate::settings_form::Field::SystemPrompt,
                                    &path,
                                    "/settings system-prompt edit",
                                );
                                refresh_prompt_override!();
                                let keep = if cfg.prompt.as_ref().is_some_and(|p| p.file.is_some())
                                {
                                    String::new()
                                } else {
                                    format!(
                                        " (add [prompt] file = \"{path}\" to keep it next session)"
                                    )
                                };
                                print_newt(&format!("system prompt saved to {path}: the next request sends exactly this file{keep}"), color, verbose);
                            }
                            Ok(Outcome::Unchanged) => {
                                print_newt(
                                    "system prompt unchanged; nothing saved",
                                    color,
                                    verbose,
                                );
                            }
                            Ok(Outcome::Empty) => print_newt(
                                "the editor left nothing; keeping the previous system prompt",
                                color,
                                verbose,
                            ),
                            Err(error) => print_newt(
                                &format!("system prompt edit failed: {error:#}"),
                                color,
                                verbose,
                            ),
                        }
                        println!();
                        continue;
                    }
                    // Bare `/settings` IS the panel on a rich-tui TTY — the
                    // chooser `slash_registry` has classified this family as
                    // since #1981, now that #1986/#2020 supply a region to draw
                    // in. Everything else keeps the typed form: a deep link
                    // (`/settings rounds 40`) is one write with no question to
                    // ask, and a piped / headless / lean session has no region,
                    // which the plain-scroller rule requires keep working.
                    // Set by the settings panel's backend row, and the only
                    // reason that arm does not `continue`: the operator walked
                    // through a door, so the `/backends` arm below runs as if
                    // they had typed it — one commit path, not two.
                    #[cfg(feature = "rich-tui")]
                    let mut walked_to_backends = false;
                    // #2932: the tool checklist. Opened by `/settings tools`
                    // directly, or by Enter on the settings panel's `tools`
                    // row. It REPORTS a choice; the write goes through
                    // `settings_form::apply_and_record` — the one mutation
                    // path, receipted — and then `cfg` is re-resolved so the
                    // next turn's catalog, prompt and caveats all follow, and
                    // the footer is told at once rather than at the next loop
                    // head.
                    #[cfg(feature = "rich-tui")]
                    macro_rules! manage_tools {
                        () => {{
                            let mut panel =
                                crate::tools_panel::ToolsPanel::new(&cfg.tool_exposure());
                            let choice = crate::tools_panel::run(&mut panel, |draft| {
                                let height = crate::tools_panel::height();
                                // Release the checklist's terminal before opening the picker.
                                {
                                    let window = surface.open_panel(PanelMode::Inline(height));
                                    crate::panel::drive(draft, height, window.as_ref())?;
                                }
                                if draft.caveats_requested {
                                    manage_caveats!();
                                }
                                Ok(())
                            });
                            match choice {
                                Ok(Some(choice)) => {
                                    let writes = choice
                                        .tools
                                        .map(|v| (crate::settings_form::Field::Tools, v))
                                        .into_iter()
                                        .chain(choice.read_only.map(|v| {
                                            (crate::settings_form::Field::ReadOnly, v.to_string())
                                        }));
                                    for (field, value) in writes {
                                        match crate::settings_form::apply_and_record(
                                            field,
                                            &value,
                                            "/settings tools",
                                        ) {
                                            Ok(line) | Err(line) => {
                                                print_newt(&line, color, verbose)
                                            }
                                        }
                                    }
                                    reresolve(&mut cfg, color, verbose);
                                    surface.set_tool_policy(
                                        session_caveats.label(cfg.tool_exposure().status_label()),
                                    );
                                }
                                Ok(None) if panel.caveats_requested => {}
                                Ok(None) => print_newt("tools: cancelled", color, verbose),
                                Err(error) => print_newt(
                                    &format!(
                                        "tools panel unavailable ({error}); \
                                         use /settings tools <all|pi|a,b,c>"
                                    ),
                                    color,
                                    verbose,
                                ),
                            }
                        }};
                    }
                    // #3370: the shepherd seat picker. It writes the seat
                    // through the receipted settings path itself; a run reads
                    // the seat when it starts, and the session's own backend
                    // and model are not touched, so nothing here re-resolves.
                    #[cfg(feature = "rich-tui")]
                    macro_rules! manage_seat {
                        ($field:expr) => {{
                            for line in crate::seat_picker::run(
                                $field,
                                &cfg,
                                &choice,
                                &ask_surface,
                                &mut |rows: u16| surface.open_panel(PanelMode::Inline(rows)),
                            ) {
                                print_newt(&line, color, verbose);
                            }
                        }};
                    }
                    // #2933: the system prompt component checklist. Like the tools
                    // panel it REPORTS a choice; each change is one `on|off <id>`
                    // through the receipted settings path, then `cfg` is
                    // re-resolved and the prompt rebuilt before the next turn.
                    #[cfg(feature = "rich-tui")]
                    if panel_tokens.as_slice() == ["settings", "system-prompt", "components"]
                        && std::io::IsTerminal::is_terminal(&std::io::stdout())
                    {
                        let window = surface
                            .open_panel(PanelMode::Inline(crate::components_panel::height()));
                        // A config that does not resolve has no components to show.
                        let set = match crate::prompt_components_form::current() {
                            Ok(set) => set,
                            Err(e) => {
                                print_newt(
                                    &format!("components panel unavailable: {e}"),
                                    color,
                                    verbose,
                                );
                                continue;
                            }
                        };
                        let mut panel = crate::components_panel::ComponentsPanel::new(
                            &set,
                            &crate::prompt_components_form::visible,
                        );
                        match crate::components_panel::run(&mut panel, window) {
                            Ok(Some(choice)) => {
                                for (id, on) in choice {
                                    let value = format!("{} {id}", if on { "on" } else { "off" });
                                    match crate::settings_form::apply_and_record(
                                        crate::settings_form::Field::SystemPrompt,
                                        &value,
                                        "/settings system-prompt components",
                                    ) {
                                        Ok(line) | Err(line) => print_newt(&line, color, verbose),
                                    }
                                }
                                // The accepted-config path the Tools panel takes, also after
                                // rejected writes: never defaults.
                                reresolve(&mut cfg, color, verbose);
                                refresh_prompt_override!();
                            }
                            Ok(None) => print_newt("components: cancelled", color, verbose),
                            Err(error) => print_newt(
                                &format!(
                                    "components panel unavailable ({error}); \
                                     use /settings system-prompt on|off <id>"
                                ),
                                color,
                                verbose,
                            ),
                        }
                        surface.save_history();
                        println!();
                        continue;
                    }
                    #[cfg(feature = "rich-tui")]
                    if panel_tokens.as_slice() == ["settings", "tools"]
                        && std::io::IsTerminal::is_terminal(&std::io::stdout())
                    {
                        manage_tools!();
                        surface.save_history();
                        println!();
                        continue;
                    }
                    // A bare seat opens its picker; with a value it is the
                    // typed setting, below.
                    #[cfg(feature = "rich-tui")]
                    if let Some(field) = crate::seat_picker::requested(panel_tokens.as_slice())
                        .filter(|_| std::io::IsTerminal::is_terminal(&std::io::stdout()))
                    {
                        manage_seat!(field);
                        surface.save_history();
                        println!();
                        continue;
                    }
                    #[cfg(feature = "rich-tui")]
                    if panel_tokens.as_slice() == ["settings"]
                        && std::io::IsTerminal::is_terminal(&std::io::stdout())
                    {
                        // Resolved BEFORE the panel opens, like /psyche's
                        // spinner: the list is a network fetch, and a panel
                        // that made one in its draw loop would freeze the
                        // terminal for as long as the backend took to answer.
                        let models = commands::model::served_choices(&cfg);
                        let current_model = resolve_backend_choice(&cfg)
                            .ok()
                            .map(|c| c.display_model().to_string())
                            .unwrap_or_default();
                        // #2567: the Inference section, resolved once with
                        // the turn loop's own resolvers before the panel opens.
                        let inference_rows = crate::inference_panel::gather(
                            &cfg,
                            &choice,
                            &inf_model,
                            &inf_url,
                            inf_key.as_deref(),
                            inf_context_window,
                            &cap_cache.get(&cap_id).cloned().unwrap_or_default(),
                            &community_tunings,
                            recovered_context_windows.get(&cap_id).copied(),
                            context_size_override,
                            token_gauge,
                        );
                        let mut initial_section = None;
                        loop {
                            let mut walked_to_permissions = false;
                            let mut walked_to_workspaces = false;
                            let mut walked_to_mcp = false;
                            let mut walked_to_picker = None;
                            let window = surface
                                .open_panel(PanelMode::Inline(settings_panel::panel_height()));
                            // #2009 PR13: the Audit section's rows. The fs read
                            // is here; the verification and the rendering are in
                            // `receipt_audit_lines`, so a row cannot be printed
                            // without saying whether it still verifies.
                            let audit_rows = newt_core::settings_receipt::receipt_path()
                                .and_then(|p| std::fs::read_to_string(p).ok())
                                .map_or_else(
                                    || vec!["no settings receipts yet".to_string()],
                                    |body| crate::lines_panel::receipt_audit_lines(&body),
                                );
                            match settings_panel::run(
                                choice
                                    .declared
                                    .then(|| choice.name.clone())
                                    .or_else(|| active_backend_name(&cfg)),
                                models.clone(),
                                current_model.clone(),
                                audit_rows,
                                inference_rows.clone(),
                                initial_section,
                                window,
                            ) {
                                Ok(outcome) => {
                                    let (lines, model) = match outcome {
                                        settings_panel::Outcome::Applied { lines, model } => {
                                            (lines, model)
                                        }
                                        settings_panel::Outcome::OpenMcp { lines, model } => {
                                            walked_to_mcp = true;
                                            (lines, model)
                                        }
                                        settings_panel::Outcome::OpenPicker {
                                            field,
                                            lines,
                                            model,
                                        } => {
                                            walked_to_picker = Some(field);
                                            (lines, model)
                                        }
                                        settings_panel::Outcome::OpenPermissions {
                                            lines,
                                            model,
                                        } => {
                                            walked_to_permissions = true;
                                            (lines, model)
                                        }
                                        settings_panel::Outcome::OpenWorkspaces {
                                            lines,
                                            model,
                                        } => {
                                            walked_to_workspaces = true;
                                            (lines, model)
                                        }
                                        settings_panel::Outcome::OpenBackends { lines, model } => {
                                            walked_to_backends = true;
                                            (lines, model)
                                        }
                                    };
                                    for line in lines {
                                        print_newt(&line, color, verbose);
                                    }
                                    // The pick goes through `/model`'s own path,
                                    // which validates the name against what the
                                    // backend serves and refuses (with a
                                    // suggestion) if it does not — the same
                                    // handling `/psyche`'s spinner pick gets.
                                    if let Some(model) = model {
                                        commands::model::apply_model_choice(&model, color, verbose);
                                    }
                                }
                                // A panel that could not open is not a dead end:
                                // say why once and let the typed form ask, rather
                                // than leaving the operator with no way to change a
                                // setting on this terminal.
                                Err(error) => {
                                    print_newt(
                                        &format!(
                                            "settings panel unavailable ({error}); asking instead"
                                        ),
                                        color,
                                        verbose,
                                    );
                                    // The session's existing seam — the same one
                                    // `dispatch_slash_with_ask` hands the form, so
                                    // the fallback asks exactly where a `/settings`
                                    // typed anywhere else would.
                                    for line in crate::settings_form::run(&ask_surface, "") {
                                        print_newt(&line, color, verbose);
                                    }
                                }
                            }
                            reresolve(&mut cfg, color, verbose);
                            #[cfg(all(unix, feature = "rich-tui"))]
                            configure_frame(&cfg);
                            // Ordinary Apply returns before the typed slash-command
                            // refresh. Update the live route and editor here too.
                            let _ = refresh_backend(
                                &cfg,
                                &mut choice,
                                &mut inf_url,
                                &mut inf_model,
                                &mut inf_kind,
                                &mut inf_key,
                                &mut inf_context_window,
                                color,
                                verbose,
                            );
                            repick_active_profile(
                                &cfg,
                                &choice,
                                &mut active_profile,
                                color,
                                verbose,
                            );
                            surface.reload()?;
                            is_vi = resolve_edit_mode() == newt_core::EditMode::Vi;
                            if let Some(field) = walked_to_picker {
                                if field == crate::settings_form::Field::Tools {
                                    manage_tools!();
                                } else {
                                    manage_seat!(field);
                                }
                                initial_section = Some('s');
                                continue;
                            }
                            if walked_to_workspaces {
                                manage_workspaces!();
                                initial_section = Some('w');
                                continue;
                            }
                            if walked_to_mcp {
                                manage_mcp!();
                                initial_section = Some('m');
                                continue;
                            }
                            if walked_to_permissions {
                                let posture = newt_policy::posture::active_posture();
                                let mut workflow = crate::permissions::PermissionWorkflow {
                                    state: &mut permission_state,
                                    config_path: permission_config_path.as_deref(),
                                    key_path: key_path.as_deref(),
                                    workspace: std::path::Path::new(workspace),
                                    preset: posture
                                        .as_ref()
                                        .and_then(ActivePosture::permission_clamp),
                                    ceiling: cap.delegation().map(|d| d.caveats()),
                                };
                                match workflow.run_panel(
                                    &ask_surface,
                                    |height| surface.open_panel(PanelMode::Inline(height)),
                                    |state| {
                                        crate::permission_panel_lines(
                                            state,
                                            prompt_permissions_enabled,
                                            permission_log_path.as_deref(),
                                            posture.as_ref(),
                                        )
                                    },
                                ) {
                                    Ok(messages) => {
                                        for message in messages {
                                            print_newt(&message, color, verbose);
                                        }
                                    }
                                    Err(error) => print_newt(
                                        &format!("Permission settings: {error}"),
                                        color,
                                        verbose,
                                    ),
                                }
                                reresolve(&mut cfg, color, verbose);
                                initial_section = Some('p');
                                continue;
                            }
                            break;
                        }
                        if !walked_to_backends {
                            surface.save_history();
                            println!();
                            continue;
                        }
                    }
                    // TWO routes open this panel, and the receipt records which
                    // one the operator typed — so the route is captured here,
                    // where the distinction still exists, rather than guessed
                    // inside the panel.
                    let psyche_route = match panel_tokens.as_slice() {
                        ["psyche", "edit"] => Some("/psyche edit"),
                        ["psyche"]
                            if cfg!(feature = "rich-tui")
                                && std::io::IsTerminal::is_terminal(&std::io::stdout()) =>
                        {
                            Some("/psyche")
                        }
                        _ => None,
                    };
                    let wants_psyche_panel = psyche_route.is_some();
                    if wants_psyche_panel {
                        // The harness config panel (#14): a transient overlay for
                        // the psyche operator dials. It applies dials through the
                        // same globals the slash commands do (picked up next turn,
                        // no re-resolve); persona select + save come back for us to
                        // act on, since the session owns that state. Rich-tui only —
                        // the lean build has no ratatui surface, so it points at the
                        // text /psyche + per-dial commands instead.
                        #[cfg(feature = "rich-tui")]
                        {
                            use config_panel::{PanelOutcome, PersonaAction, PersonaChoice};
                            // review-3 §3: hand the panel each persona's declarations
                            // so it can PROJECT the selected persona's effective
                            // posture, plus the config/family initiative base.
                            let personas = PersonaChoice::for_panel(
                                persona_store
                                    .list()
                                    .map(|v| {
                                        v.into_iter()
                                            .filter_map(|s| persona_store.load(&s.name).ok())
                                            .collect()
                                    })
                                    .unwrap_or_default(),
                                active_persona.as_ref(),
                            );
                            // review-3 §3: the projection fallback for a persona that
                            // declares no backend is the operator BASELINE — what
                            // apply_persona_backend reverts to — NOT the outgoing
                            // persona's current backend.
                            let backend = base_provider.clone();
                            let current_persona = active_persona.as_ref().map(|p| p.name.clone());
                            let base_initiative = newt_core::initiative::base_initiative();
                            let initiative_from_family =
                                newt_core::initiative::model_default_initiative().is_some();
                            // review-3 §1: the ONLY filesystem I/O, injected so a failed
                            // write keeps the panel open and mutates nothing. Report the
                            // store's NORMALIZED (on-disk) name so the confirmation
                            // matches the written file.
                            let persist =
                                |name: &str, content: &str, overwrite: bool| match persona_store
                                    .save(name, content, overwrite)
                                {
                                    Ok(path) => config_panel::SaveResult::Saved {
                                        name: path
                                            .file_stem()
                                            .map(|s| s.to_string_lossy().into_owned())
                                            .unwrap_or_else(|| name.to_string()),
                                    },
                                    Err(PersonaSaveError::Exists) => {
                                        config_panel::SaveResult::Exists {
                                            name: name.to_string(),
                                        }
                                    }
                                    Err(PersonaSaveError::InvalidName(m)) => {
                                        config_panel::SaveResult::InvalidName(m)
                                    }
                                    Err(PersonaSaveError::Io(e)) => {
                                        config_panel::SaveResult::Failed(e)
                                    }
                                };
                            // #1666: the model spinner's option list — fetched
                            // HERE (the panel stays network-free) via the same
                            // seam /models uses, tagged with cached conformance
                            // symbols. An unreachable backend → None → the row
                            // renders but won't dial.
                            let panel_choice = resolve_backend_choice(&cfg).ok();
                            let served_models = commands::model::served_choices(&cfg);
                            // Rows on the real terminal under a cockpit, `None`
                            // elsewhere — like every other panel (#2489).
                            let panel_window =
                                if std::io::IsTerminal::is_terminal(&std::io::stdout()) {
                                    surface
                                        .open_panel(PanelMode::Inline(config_panel::PANEL_HEIGHT))
                                } else {
                                    None
                                };
                            let outcome = run_psyche_panel(
                                config_panel::PanelSeed {
                                    via: psyche_route.unwrap_or("/psyche"),
                                    personas,
                                    current_persona,
                                    backend,
                                    base_initiative,
                                    initiative_from_family,
                                    personality: tabs.active().sidecar.personality,
                                    models: served_models,
                                    current_model: panel_choice
                                        .as_ref()
                                        .map(|pc| pc.display_model().to_string())
                                        .unwrap_or_default(),
                                },
                                persist,
                                panel_window,
                                color,
                                verbose,
                            );
                            // Commit (review-3 §1/§2): the file (if any) was persisted
                            // inside the panel; dials were applied inside run() on an
                            // explicit apply. Here we report the save, apply the persona
                            // action, reroute the backend, route the model pick through
                            // the /model path, then report the committed posture from
                            // FRESH runtime state (never the working copy).
                            let (
                                persona_action,
                                saved_name,
                                chosen_model,
                                personality_edits,
                                applied,
                            ) = match outcome {
                                PanelOutcome::Cancelled => (None, None, None, vec![], false),
                                PanelOutcome::Saved { name } => {
                                    (None, Some(name), None, vec![], false)
                                }
                                PanelOutcome::Applied {
                                    persona,
                                    model,
                                    personality,
                                } => (Some(persona), None, model, personality, true),
                                PanelOutcome::SavedAndApplied {
                                    name,
                                    persona,
                                    model,
                                    personality,
                                } => (Some(persona), Some(name), model, personality, true),
                            };
                            if let Some(name) = &saved_name {
                                print_newt(&format!("saved persona '{name}'"), color, verbose);
                            }
                            // #1665: a cancelled / no-op visit prints nothing —
                            // bare /psyche opens the panel, so browse-and-leave
                            // must be as quiet as never having opened it. (A
                            // lone :w still reports its save above.)
                            if applied {
                                if let Some(action) = persona_action {
                                    let persona_command = match action {
                                        PersonaAction::Keep => None,
                                        PersonaAction::Clear => Some("persona clear".to_string()),
                                        PersonaAction::Switch(name) => {
                                            Some(format!("persona set {name} --keep-context"))
                                        }
                                    };
                                    if let Some(cmd) = persona_command {
                                        // #1668 review-2 finding 3: the panel
                                        // has ALREADY marked its dirty dials
                                        // (PanelState::apply) for the
                                        // conversation the operator was in
                                        // when they pressed Enter. `persona
                                        // clear` rotates the conversation id,
                                        // so draining at the loop top would
                                        // write those dials onto the WRONG
                                        // (incoming) row. Settle them against
                                        // the outgoing conversation first —
                                        // the action belongs to where it was
                                        // taken.
                                        if let Err(warning) = persist_preference_actions(
                                            conversation_store.as_ref(),
                                            &active_conversation_id,
                                            &mut pending_preference_actions,
                                            &mut base_provider,
                                            &mut base_model,
                                        ) {
                                            print_newt(
                                                &format!("warning: {warning}"),
                                                color,
                                                verbose,
                                            );
                                        }
                                        let conversation_id_before = active_conversation_id.clone();
                                        let mut reset_ctx = ConversationResetContext {
                                            cfg: &cfg,
                                            memory: &mut memory,
                                            system: &mut system,
                                            conversation_id: &mut active_conversation_id,
                                            mode_states: &conversation_mode_states,
                                            sink: Some(&*report_sink),
                                        };
                                        let msg = match handle_persona_command(
                                            &cmd,
                                            workspace,
                                            &persona_store,
                                            &mut active_persona,
                                            &mut reset_ctx,
                                        ) {
                                            Ok(msg) => msg,
                                            Err(e) => {
                                                print_newt(&format!("error: {e}"), color, verbose);
                                                surface.save_history();
                                                println!();
                                                continue; // no style apply/receipt for a failed selection
                                            }
                                        };
                                        if active_conversation_id != conversation_id_before {
                                            interrupted_objective = None;
                                        }
                                        print_newt(&msg, color, verbose);
                                        let _ = apply_persona_backend(
                                            active_persona.as_ref(),
                                            &base_provider,
                                            &base_model,
                                            &cfg,
                                            &mut choice,
                                            &mut inf_url,
                                            &mut inf_model,
                                            &mut inf_kind,
                                            &mut inf_key,
                                            &mut inf_context_window,
                                            color,
                                            verbose,
                                        );
                                    }
                                }
                                // A persona clear starts a new conversation. Reset
                                // the tab before applying only the explicitly edited
                                // axes; do not resurrect its old untouched overrides.
                                tabs.active_mut().hold_conversation(&active_conversation_id);
                                if !personality_edits.is_empty() {
                                    let current = &mut tabs.active_mut().sidecar.personality;
                                    let mut next = *current;
                                    for (kind, level) in personality_edits {
                                        next.set(kind, level);
                                    }
                                    let message = crate::settings_form::apply_personality(
                                        current,
                                        next,
                                        psyche_route.unwrap_or("/psyche"),
                                    );
                                    print_newt(&message, color, verbose);
                                }
                                // #1666: the model pick goes through the /model
                                // path — same #1122 served-validation gate, same
                                // #545 persistence rules, same Ollama warmup.
                                // AFTER the persona reroute deliberately: a visit
                                // that switched persona (new backend) AND picked
                                // a model validates the pick against the NEW
                                // backend — served → applies; not served → the
                                // gate refuses with its usual message.
                                if let Some(model) = &chosen_model {
                                    commands::model::apply_model_choice(model, color, verbose);
                                    // The panel path `continue`s BEFORE the loop's
                                    // post-command refresh, so do here what the
                                    // /model slash path gets there: repoint the
                                    // session at the (possibly) new model. The
                                    // URL cannot change on a model pick, so the
                                    // DGX re-probe is deliberately skipped.
                                    //
                                    // #1668: the operator baseline is NOT
                                    // re-derived from env here. `apply_model_choice`
                                    // already marked the model axis past its
                                    // validation gate, and the loop's single drain
                                    // owns the baseline — re-reading env would
                                    // rebuild the (provider, model) pair from two
                                    // independently-mutated sources and could pair
                                    // the operator's provider with a persona
                                    // backend's model.
                                    reresolve(&mut cfg, color, verbose);
                                    let _ = refresh_backend(
                                        &cfg,
                                        &mut choice,
                                        &mut inf_url,
                                        &mut inf_model,
                                        &mut inf_kind,
                                        &mut inf_key,
                                        &mut inf_context_window,
                                        color,
                                        verbose,
                                    );
                                    repick_active_profile(
                                        &cfg,
                                        &choice,
                                        &mut active_profile,
                                        color,
                                        verbose,
                                    );
                                }
                                // Recompute + report from FRESH runtime state (§2).
                                // #1139: one resolved snapshot is the single source
                                // for this apply line — the same render `/psyche` and
                                // `solve` read, not a re-derivation of each dial here.
                                let snap = newt_core::RuntimeSettingsSnapshot::resolve(
                                    &cfg,
                                    active_persona.as_ref().map(|p| p.name.as_str()),
                                    active_persona
                                        .as_ref()
                                        .and_then(|p| p.profile.backend.as_deref()),
                                );
                                let configured_rounds = cfg
                                    .find_model_tuning(&inf_model)
                                    .and_then(|t| t.max_tool_rounds)
                                    .unwrap_or_else(|| max_tool_rounds(&cfg));
                                let summary = psyche_apply_summary(
                                    &snap.summary(),
                                    configured_rounds,
                                    newt_core::tenacity::cli_tenacity(),
                                    newt_core::tenacity::session_tool_rounds(),
                                );
                                print_newt(&summary, color, verbose);
                            }
                        }
                        #[cfg(not(feature = "rich-tui"))]
                        print_newt(
                            "the psyche panel needs the rich TUI build with an interactive \
                             terminal — use /psyche status for the text view, or /psyche \
                             cognition / tenacity / initiative <level> to change the dials.",
                            color,
                            verbose,
                        );
                        surface.save_history();
                        println!();
                        continue;
                    }
                    // #1667: bare `/backend` (and `/backends`, its alias) IS the
                    // backend panel on a rich interactive terminal — one surface
                    // to choose, edit, add, and remove backends. With arguments,
                    // piped, or on the lean build, both commands fall through to
                    // dispatch_slash unchanged: the text list, the named switch,
                    // and the kind toggle keep working exactly as before.
                    // Bare `/model` and `/models` on a rich TTY open the PICKER —
                    // arrow to a model, Enter to switch, Esc to leave. The
                    // list was already printed; what was missing was any way
                    // to act on it, so the answer to "which model?" was a
                    // second command and an exact spelling.
                    //
                    // With arguments, piped, or on the lean build this falls
                    // through to `dispatch_slash` unchanged: `/model <name>`
                    // switches, `/models capabilities` prints the matrix, and
                    // the plain list still serves the headless tier that
                    // `plain_scroller_tui.md` protects.
                    #[cfg(feature = "rich-tui")]
                    if models_panel::requested(panel_tokens.as_slice())
                        && std::io::IsTerminal::is_terminal(&std::io::stdout())
                    {
                        let cfg_now = cfg.clone();
                        if let Ok(panel_choice) = crate::resolve_backend_choice(&cfg_now) {
                            let measured = cfg_now
                                .footprint_backend(&panel_choice.url)
                                .and_then(|backend| {
                                    let Some(command) =
                                        backend.and_then(|b| b.footprint.as_deref())
                                    else {
                                        return Ok(None);
                                    };
                                    let recalled = permission_state
                                        .recalled_caveats(
                                            cap.caveats(),
                                            cap.delegation().map(|d| d.caveats()),
                                        )
                                        .map_err(|e| format!("Provider grants unavailable: {e}"))?;
                                    let grants = session_limits(
                                        &cfg_now,
                                        &recalled,
                                        newt_policy::posture::active_posture().as_ref(),
                                        conversation_mode_states.plan.is_active(),
                                    );
                                    Ok(Some((command, grants)))
                                })
                                .unwrap_or_else(|reason| {
                                    print_newt(
                                        &format!("{reason} — using rough sizes"),
                                        color,
                                        verbose,
                                    );
                                    None
                                });
                            let provider = measured.as_ref().map(|(command, grants)| {
                                (*command, std::path::Path::new(workspace), grants)
                            });
                            let panel_window =
                                surface.open_panel(PanelMode::Inline(models_panel::panel_height()));
                            match models_panel::choose(&panel_choice, panel_window, provider) {
                                Err(e) => {
                                    print_newt(&format!("models panel error: {e}"), color, verbose);
                                }
                                Ok(None) => {}
                                Ok(Some(pick)) => {
                                    crate::commands::model::apply_scoped_model(
                                        &pick.name,
                                        pick.scope,
                                        Some(&panel_choice),
                                        color,
                                        verbose,
                                    );
                                    // This panel returns before the normal
                                    // post-slash refresh. Repoint the live
                                    // session as well as the saved choice.
                                    reresolve(&mut cfg, color, verbose);
                                    let _ = refresh_backend(
                                        &cfg,
                                        &mut choice,
                                        &mut inf_url,
                                        &mut inf_model,
                                        &mut inf_kind,
                                        &mut inf_key,
                                        &mut inf_context_window,
                                        color,
                                        verbose,
                                    );
                                    repick_active_profile(
                                        &cfg,
                                        &choice,
                                        &mut active_profile,
                                        color,
                                        verbose,
                                    );
                                }
                            }
                        }
                        surface.save_history();
                        println!();
                        continue;
                    }

                    #[cfg(feature = "rich-tui")]
                    if (walked_to_backends
                        || matches!(panel_tokens.as_slice(), ["backend"] | ["backends"]))
                        && std::io::IsTerminal::is_terminal(&std::io::stdout())
                    {
                        use backend_panel::BackendSelection;
                        // Rows on the real terminal when a cockpit is mounted;
                        // `None` on every other surface, which keeps the
                        // panel's own stdout path. Held for the panel's whole
                        // life — dropping it is what releases the rows and
                        // repaints the chat block.
                        let panel_window =
                            surface.open_panel(PanelMode::Inline(backend_panel::PANEL_HEIGHT));
                        let close = match backend_chooser::choose(&cfg, panel_window) {
                            Ok(close) => close,
                            // A mid-panel terminal failure still hands back the
                            // file operations that already committed, so they
                            // are reported and cfg is re-resolved (review §5/§12).
                            Err(e) => {
                                print_newt(
                                    &format!("backend panel error: {}", e.error),
                                    color,
                                    verbose,
                                );
                                e.close
                            }
                        };
                        // Commit: report the file operations that already
                        // happened in-loop, apply the chooser pick through the
                        // SAME path the slash forms use, then replicate the
                        // loop's post-command refresh below. A cancelled no-op
                        // visit prints nothing — browse-and-leave is as quiet
                        // as never opening the panel (#1665 discipline).
                        for note in &close.changes {
                            print_newt(note, color, verbose);
                        }
                        let mut files_changed = !close.changes.is_empty();
                        let mut applied = false;
                        if let Some(sel) = &close.apply {
                            match sel {
                                BackendSelection::Named(name) => {
                                    // EXACTLY `/backends <name>`: NEWT_PROVIDER,
                                    // stale NEWT_DGX_MODEL cleared, #545 persist
                                    // unless ephemeral — one shared path.
                                    applied =
                                        commands::model::apply_backend_choice(name, color, verbose);
                                    // The remove-active / remove-default
                                    // transaction: the new selection is applied
                                    // FIRST (env + settings), then the old
                                    // drop-in is deleted — and because `name` is
                                    // the backend that just became the session's,
                                    // it is also the repoint target for
                                    // config.toml's `default_backend`, so the
                                    // durable pointer can never be left dangling
                                    // (review §2/§7/§11). A failed delete after a
                                    // successful switch leaves a valid (just
                                    // untidy) state, reported visibly.
                                    if applied {
                                        if let Some(old) = &close.remove_after_apply {
                                            match newt_core::Config::user_config_path()
                                                .ok_or_else(|| {
                                                    anyhow::anyhow!("no user config directory")
                                                })
                                                .and_then(|p| {
                                                    setup::remove_panel_backend(
                                                        &p,
                                                        old,
                                                        Some(name.as_str()),
                                                    )
                                                }) {
                                                Ok(notes) => {
                                                    files_changed = true;
                                                    print_newt(
                                                        &format!("removed backend '{old}'"),
                                                        color,
                                                        verbose,
                                                    );
                                                    for note in notes {
                                                        print_newt(&note, color, verbose);
                                                    }
                                                }
                                                Err(e) => print_newt(
                                                    &format!(
                                                        "could not remove backend '{old}': {e:#}"
                                                    ),
                                                    color,
                                                    verbose,
                                                ),
                                            }
                                        }
                                    }
                                }
                                BackendSelection::Kind(kind) => {
                                    // EXACTLY `/backend <kind>`: session-only
                                    // NEWT_BACKEND toggle — same shared path.
                                    commands::model::apply_backend_kind(kind, "", color, verbose);
                                    applied = true;
                                }
                            }
                        }
                        if applied || files_changed {
                            // The panel path `continue`s BEFORE the loop's
                            // post-command refresh, so do here what the slash
                            // path gets there: re-resolve cfg and repoint the
                            // session. A backend switch CAN change the URL, so
                            // mirror the real post-dispatch DGX handling too —
                            // re-probe telemetry only when the URL changed
                            // (verbose-only; dropping the old receiver stops
                            // the previous background sampler, #412/#414).
                            reresolve(&mut cfg, color, verbose);
                            let url_changed = refresh_backend(
                                &cfg,
                                &mut choice,
                                &mut inf_url,
                                &mut inf_model,
                                &mut inf_kind,
                                &mut inf_key,
                                &mut inf_context_window,
                                color,
                                verbose,
                            );
                            repick_active_profile(
                                &cfg,
                                &choice,
                                &mut active_profile,
                                color,
                                verbose,
                            );
                            if url_changed {
                                dgx_rx = if verbose {
                                    dgx_probe::DgxTelemetry::try_connect(&inf_url)
                                        .map(|d| d.into_sampler(2))
                                } else {
                                    None
                                };
                            }
                        }
                        // Successful panel picks run through the same helpers as
                        // slash commands and mark their exact preference axes.
                        // The next loop iteration drains those actions into the
                        // conversation pin and operator baseline. Merely browsing
                        // or cancelling the panel marks nothing.
                        surface.save_history();
                        println!();
                        continue;
                    }
                    // A form's questions go through the SAME seam the
                    // permission gate uses, so the cockpit dims the mounted
                    // chevron, reserves the modal's rows, and stops repainting
                    // its clock while the operator answers. Asking on this
                    // thread's terminal instead is what left two live prompts
                    // painted over each other.
                    // #2009 PR4b: `/settings mode <style>` writes the session
                    // mode through core, where this loop cannot see the write
                    // happen. Choosing a style explicitly must also supersede
                    // any stale model-selected one — the consequence the
                    // `/mode` arm performs inline — and those states are
                    // conversation-scoped and owned HERE.
                    //
                    // So the value has one writer and its consequence has one
                    // named boundary, joined by observing the value rather than
                    // by a second setter reaching into this loop's state. This
                    // is the same explicit-boundary discipline `/new`, persona
                    // rotation and restore already use; it adds a boundary, it
                    // does not replace them with an observer.
                    let mode_before = newt_core::operating_mode::session_operating_mode();
                    let cont = dispatch_slash_with_ask(
                        task,
                        workspace,
                        color,
                        verbose,
                        markdown_enabled(&cfg, color),
                        Some(&ask_surface),
                    )?;
                    let mode_after = newt_core::operating_mode::session_operating_mode();
                    if mode_after != mode_before {
                        let mode_after = if mode_after == OperatingMode::DevOps {
                            match crate::devops::DevOps::select(
                                &mut devops,
                                "",
                                interactive,
                                &session_cwd,
                                &active_conversation_id,
                            ) {
                                Ok(panes) => {
                                    print_newt(&panes.status(), color, verbose);
                                    mode_after
                                }
                                Err(e) => {
                                    print_newt(&format!("DevOps: {e:#}"), color, verbose);
                                    newt_core::operating_mode::set_session_operating_mode(
                                        mode_before,
                                    );
                                    mode_before
                                }
                            }
                        } else {
                            mode_after
                        };
                        active_operating_mode = mode_after;
                        conversation_mode_states.clear();
                    }
                    surface.save_history();
                    // Skip config reload and terminal reinit when exiting — unnecessary
                    // work that can hang if the terminal is in a degraded state.
                    if !cont {
                        clean_exit = true;
                        break;
                    }
                    // Re-read config after a slash command (config.toml may have changed).
                    // This is the ONE intentional refresh — re-resolve `cfg` so the
                    // session picks up edits, then derive everything from it.
                    // Permissions can only NARROW within a session; a widening
                    // request is clamped (restart to widen — see SessionCapability).
                    reresolve(&mut cfg, color, verbose);
                    #[cfg(all(unix, feature = "rich-tui"))]
                    configure_frame(&cfg);
                    refresh_prompt_override!();
                    // Ephemeral is a session-wide decision (17.7): a config
                    // refresh never re-grows a store handle mid-session.
                    if !ephemeral_session {
                        conversation_store = Some(conversation_store_for(workspace, &cfg)?);
                    }
                    let url_changed = refresh_backend(
                        &cfg,
                        &mut choice,
                        &mut inf_url,
                        &mut inf_model,
                        &mut inf_kind,
                        &mut inf_key,
                        &mut inf_context_window,
                        color,
                        verbose,
                    );
                    repick_active_profile(&cfg, &choice, &mut active_profile, color, verbose);
                    // Re-probe DCGM ONLY when the backend URL actually changed
                    // (and only in verbose mode, where the snapshot is shown).
                    // `try_connect` is a blocking ~3s network call (issue #412);
                    // a `/vi`/`/emacs` toggle never changes the URL. Dropping the
                    // old receiver stops the previous background sampler (#414).
                    if url_changed {
                        dgx_rx = if verbose {
                            dgx_probe::DgxTelemetry::try_connect(&inf_url)
                                .map(|d| d.into_sampler(2))
                        } else {
                            None
                        };
                    }
                    // Review P1#2 (the baseline a later `/persona clear` reverts
                    // to) is now maintained by the #1668 drain at the head of the
                    // loop, from the operator ACTIONS the commands marked — not by
                    // re-reading env after a command whose NAME looks like a
                    // backend command. That name test matched a bare `/backends`
                    // LISTING too, so under an active persona it absorbed the
                    // persona's route into the operator baseline (2026-08-13
                    // review, findings 1 and 7); marking at the success sites
                    // makes that unrepresentable.
                    if cap.reapply(resolve_tui(&cfg), workspace) {
                        print_newt(
                            "permissions can only narrow within a session — restart newt to widen",
                            color,
                            verbose,
                        );
                    }
                    mcp.fs_bindings = cap.fs_bindings.clone();
                    // A `/vi` / `/emacs` switch set NEWT_EDIT_MODE; rebuild the
                    // surface from fresh config so the next read uses the new
                    // mode, then keep is_vi in sync for the next prompt.
                    surface.reload()?;
                    is_vi = resolve_edit_mode() == newt_core::EditMode::Vi;
                    println!();
                    continue;
                } else if model_input_origin.is_operator()
                    && matches!(task.as_str(), "exit" | "quit")
                {
                    clean_exit = true;
                    break;
                } else if let Some(refusal) =
                    crate::tab_switch::degraded_turn_refusal(tabs.active().pin_degraded.as_ref())
                {
                    // #1669 PR-A (item 5) — CONTRACT: while a tab's pinned
                    // posture is not in force, the operator prompt is NOT
                    // ACCEPTED. Nothing durable is written for it.
                    //
                    // Chosen over "accept durably, refuse inference" because the
                    // prompt receipt chain is the conversation's authority
                    // lineage: admitting a prompt that never ran would leave a
                    // receipt whose ancestry, current-objective and clarification
                    // state describe a turn that does not exist, and `/resume`
                    // would later rehydrate it as real.
                    //
                    // Placed AFTER every slash and `!host` command has been
                    // dispatched above, BEFORE `begin_model_prompt`, so the
                    // recovery commands stay reachable: `/tab retry`,
                    // `/backends`, `/psyche` and `/tab` all still work.
                    print_newt(&refusal, color, verbose);
                    println!();
                    if matches!(model_input_origin, ModelInputOrigin::FlockTask { .. }) {
                        flock_gate.yield_to_operator();
                    }
                    continue;
                } else {
                    if FallbackSession::enter_conversation(
                        &mut fallback_session,
                        &mut parked_fallbacks,
                        &active_conversation_id,
                        &choice,
                    ) {
                        choice = resolve_backend_choice(&cfg).map_err(anyhow::Error::msg)?;
                        adopt_backend_choice(&mut choice, None);
                        publish_backend_route(
                            &choice,
                            &mut inf_url,
                            &mut inf_model,
                            &mut inf_kind,
                            &mut inf_key,
                            &mut inf_context_window,
                        );
                    }
                    if let Some(lease) = fallback_session.take() {
                        let pinned = sovereign_route_pinned()
                            || conversation_route_pinned(
                                base_provider.as_deref(),
                                base_model.as_deref(),
                                conversation_store.as_ref(),
                                &active_conversation_id,
                            );
                        fallback_session = lease.resume(
                            &mut choice,
                            resolve_backend_choice(&cfg),
                            &cfg,
                            std::time::SystemTime::now(),
                            pinned,
                            |line| print_newt(&line, color, verbose),
                        )?;
                        publish_backend_route(
                            &choice,
                            &mut inf_url,
                            &mut inf_model,
                            &mut inf_kind,
                            &mut inf_key,
                            &mut inf_context_window,
                        );
                    }
                    // Past every interception (`!shell`, `/command`, help,
                    // `exit`): this line IS a model turn. Announce Working now
                    // — and only now — so commands never flip the pane state.
                    newt_core::lifecycle::emit(newt_core::lifecycle::LifecycleEvent::TurnStarted);
                    {
                        // Durable ingress is the FIRST operation in the final
                        // model-input branch. It precedes hardware probes,
                        // retrieval, inference, and every tool-capable path. Raw
                        // bytes are the accepted surface line; model bytes are the
                        // exact normalized `task` sent below.
                        match begin_model_prompt(
                            PromptIngress {
                                durable: conversation_store.as_ref(),
                                ephemeral: &ephemeral_prompt_store,
                            },
                            &active_conversation_id,
                            &conversation_title_from_task(&task),
                            active_persona.as_ref().map(|p| p.name.as_str()),
                            line.as_bytes(),
                            task.as_bytes(),
                            &model_input_origin,
                        ) {
                            Ok(context) => {
                                // Receipt creation is the durable acceptance point.
                                // A fresh substantive operator ask supersedes the
                                // old capped objective here; a bare continuation was
                                // upgraded above and deliberately retains the link.
                                consume_interrupted_objective_for_accepted_prompt(
                                    &mut interrupted_objective,
                                    &model_input_origin,
                                );
                                // A3/W6: record the durable turn a web-injected prompt
                                // became — the additive, auditable "entered via web"
                                // proof (the receipt itself stays origin=operator, so
                                // no CHECK migration). Best-effort: a link failure must
                                // never abort a turn that was already durably minted.
                                if let (ModelInputOrigin::WebInjected { inbox_id }, Some(store)) =
                                    (&model_input_origin, conversation_store.as_ref())
                                {
                                    let _ = store.link_inbox_delivery(
                                        inbox_id,
                                        &context.submitted_prompt().id().to_string(),
                                    );
                                }
                                active_prompt_context = Some(context);
                            }
                            Err(e) => {
                                active_prompt_context = None;
                                print_newt(
                                    &format!(
                                        "prompt not sent: prompt receipt creation failed ({e})"
                                    ),
                                    color,
                                    verbose,
                                );
                                println!();
                                if matches!(model_input_origin, ModelInputOrigin::FlockTask { .. })
                                {
                                    flock_gate.yield_to_operator();
                                }
                                continue;
                            }
                        }
                    }

                    // Freeze one resolved binding for this accepted turn: its
                    // guidance, dispatch caveats and grant clamp must agree.
                    let turn_posture = newt_policy::posture::active_posture();

                    // Prompt comprehension is deliberately after receipt
                    // creation (so every manifest has a durable origin) and
                    // before hardware discovery, retrieval, inference, or any
                    // tool-capable path. A direct answer is resolved against
                    // the pending manifest, not reclassified in isolation.
                    let is_clarification_answer = matches!(
                        &model_input_origin,
                        ModelInputOrigin::OperatorContinuation { .. }
                    );
                    // #1260: disposition inference honors the operator's
                    // `[intake]` lexicon overrides (built-in defaults when
                    // unset) — the keyword lists and `?`-fallback are config,
                    // not code.
                    let intake_lexicon = cfg
                        .intake
                        .as_ref()
                        .map(newt_core::IntakeConfig::to_lexicon)
                        .unwrap_or_default();
                    let (mut prompt_intake, turn_operating_mode) = comprehend_accepted_prompt(
                        &model_input_origin,
                        &task,
                        pending_clarification.as_ref(),
                        active_prompt_context.as_ref(),
                        &mut recorded_dispositions,
                        &intake_lexicon,
                        |intake| {
                            // A model-selected Auto style is a one-shot
                            // instruction for the next action-shaped turn.
                            // Protected intake does not consume it; it remains
                            // pending until an Act turn or an explicit
                            // conversation/mode boundary clears it.
                            let plan_mode_active = conversation_mode_states.plan.is_active();
                            let auto_selected = (active_operating_mode == OperatingMode::Auto
                                && !plan_mode_active
                                && intake.disposition()
                                    == newt_core::agentic::PromptDisposition::Act)
                                .then(|| {
                                    conversation_mode_states
                                        .auto
                                        .take_for(&active_conversation_id)
                                })
                                .flatten();
                            let style = effective_operating_mode(
                                active_operating_mode,
                                intake,
                                plan_mode_active,
                                auto_selected,
                            );
                            let authority_mode = if plan_mode_active {
                                OperatingMode::Plan
                            } else {
                                active_operating_mode
                            };
                            (style, authority_mode)
                        },
                    );
                    attribute_carried_plan_clamp(
                        &mut prompt_intake,
                        active_operating_mode,
                        conversation_mode_states.plan.is_active(),
                    );
                    announce_plan_handoff(
                        &mut prompt_intake,
                        shepherd_host.as_ref(),
                        &cfg,
                        &choice,
                    );
                    // Plan-before-act: the implementing turn an approval
                    // seeded carries the operator's decision, so the
                    // executor must not ask about the same plan again when
                    // the model records it in the ledger. Any other origin
                    // clears the flag.
                    conversation_mode_states
                        .plan
                        .set_implementing_approved(implements_approved_plan(&model_input_origin));

                    // #1749: the deterministic detector says a decision MIGHT
                    // exist; one bounded, tool-less side call says whether the
                    // operator delegated it. The harness owns the transition —
                    // the model can only move Pending -> AuthorizedAssumption,
                    // and every failure path leaves the candidate pending. This
                    // runs before the manifest artifact so the durable record
                    // reflects the locks, and before the Ask handoff so a
                    // delegated decision never reaches the operator as a
                    // question. Off headless: an assumption nobody reads is
                    // indistinguishable from a silent guess.
                    let adjudication_enabled = cfg
                        .intake
                        .as_ref()
                        .map(|intake| {
                            intake.adjudicate_decisions_enabled(
                                newt_core::tty::LineCaps::detect().can_own(),
                            )
                        })
                        .unwrap_or_else(|| newt_core::tty::LineCaps::detect().can_own());
                    if adjudication_enabled
                        && prompt_intake.disposition() == newt_core::agentic::PromptDisposition::Ask
                        && !prompt_intake.adjudication_candidates().is_empty()
                    {
                        let adjudicator = crate::build_adjudicator(
                            &cfg,
                            &inf_url,
                            &inf_model,
                            inf_kind,
                            &inf_key,
                            Some(mem_budget),
                            color,
                        );
                        let (adjudicated, failure) = with_side_call_activity(
                            newt_core::tty::LineCaps::detect(),
                            SIDE_CALL_CHECKING,
                            color,
                            || {
                                tokio::task::block_in_place(|| {
                                    rt.block_on(newt_core::agentic::adjudicate_decisions(
                                        &prompt_intake,
                                        &adjudicator,
                                    ))
                                })
                            },
                        );
                        prompt_intake = adjudicated;
                        // A silent degrade is indistinguishable from a feature
                        // that never ran. Say so, then fall through to the
                        // ordinary clarification batch.
                        if let Some(failure) = failure {
                            print_newt(failure.explain(), color, verbose);
                        }
                        for notice in prompt_intake.authorized_assumption_notices() {
                            print_newt(&notice, color, verbose);
                        }
                        if prompt_intake.authorized_assumption_count() > 0 {
                            println!();
                            last_adjudicated =
                                active_prompt_context
                                    .clone()
                                    .map(|parent| PendingClarification {
                                        parent: Box::new(parent),
                                        intake: prompt_intake.clone(),
                                    });
                        }
                    }

                    // The manifest artifact deliberately contains only bounded
                    // counts and digests. It is written before an Ask handoff
                    // and before Act inference so a later compacted or resumed
                    // session can audit why the harness chose its disposition.
                    {
                        let durable_artifact_store_owner =
                            conversation_store.as_ref().map(|store| {
                                newt_core::agentic::StoreArtifactStore::new(
                                    store,
                                    active_conversation_id.clone(),
                                )
                            });
                        let artifact_source: Option<&dyn newt_core::agentic::ArtifactSource> =
                            durable_artifact_store_owner
                                .as_ref()
                                .map(|store| store as &dyn newt_core::agentic::ArtifactSource)
                                .or_else(|| {
                                    ephemeral_artifact_store.as_ref().map(|store| {
                                        store as &dyn newt_core::agentic::ArtifactSource
                                    })
                                });
                        let artifact_sink: Option<&dyn newt_core::agentic::PromptArtifactSink> =
                            durable_artifact_store_owner
                                .as_ref()
                                .map(|store| store as &dyn newt_core::agentic::PromptArtifactSink)
                                .or_else(|| {
                                    ephemeral_artifact_store.as_ref().map(|store| {
                                        store as &dyn newt_core::agentic::PromptArtifactSink
                                    })
                                });
                        if let (Some(turn), Some(sink)) =
                            (active_prompt_context.as_ref(), artifact_sink)
                        {
                            let context = newt_core::agentic::ArtifactReadContext::from_turn(
                                turn,
                                artifact_source,
                            );
                            if let Err(e) = newt_core::agentic::record_prompt_comprehension_manifest(
                                sink,
                                context,
                                &prompt_intake,
                            ) {
                                print_newt(
                                    &format!(
                                        "warning: could not record prompt-comprehension manifest: {e}"
                                    ),
                                    color,
                                    verbose,
                                );
                            }
                        }
                    }

                    if prompt_intake.disposition() == newt_core::agentic::PromptDisposition::Ask {
                        let Some(parent) = active_prompt_context.clone() else {
                            print_newt(
                                "prompt comprehension could not preserve the accepted receipt; no clarification was queued",
                                color,
                                verbose,
                            );
                            println!();
                            continue;
                        };
                        // #2517 "confirm-then-lock": the reply carried no
                        // explicit ordinal and read as neither a question nor
                        // a discussion request — the two shapes a classifier
                        // can actually help with (`Incomplete`/`OutOfRange`
                        // already named an explicit ordinal, so the operator
                        // stated something concrete; a guess would second-
                        // guess it instead of helping). One bounded, tool-
                        // less side call OFFERS a reading; nothing locks
                        // here — `PromptIntake::resolve_with_operator_answer`
                        // only locks a proposal on the operator's own next
                        // explicit confirmation, never on this call's output
                        // directly. This is the same fail-closed shape as the
                        // adjudicator above: the model proposes, the harness
                        // (via the operator) is the only thing that commits.
                        let classifiable_rejection = matches!(
                            prompt_intake.last_rejection(),
                            Some(
                                newt_core::agentic::ClarificationRejection::NoOrdinals
                                    | newt_core::agentic::ClarificationRejection::ReadsAsQuestion
                            )
                        );
                        if adjudication_enabled && classifiable_rejection {
                            if let Some(proposal) =
                                classify_clarification_reply(&prompt_intake, &task, |prompt| {
                                    let side_call = build_adjudicator(
                                        &cfg,
                                        &inf_url,
                                        &inf_model,
                                        inf_kind,
                                        &inf_key,
                                        Some(mem_budget),
                                        color,
                                    );
                                    with_side_call_activity(
                                        newt_core::tty::LineCaps::detect(),
                                        SIDE_CALL_READING,
                                        color,
                                        || {
                                            tokio::task::block_in_place(|| {
                                                rt.block_on(side_call(prompt))
                                            })
                                        },
                                    )
                                    .map(|(text, _usage)| text)
                                })
                            {
                                prompt_intake = prompt_intake
                                    .propose_answer(proposal.ordinal, proposal.summary);
                                if let Some(notice) = prompt_intake.proposed_answer_notice() {
                                    pending_clarification = Some(PendingClarification {
                                        parent: Box::new(parent),
                                        intake: prompt_intake,
                                    });
                                    print_newt(&notice, color, verbose);
                                    println!();
                                    continue;
                                }
                            }
                        }
                        // #1689 item 1: when a reply was REFUSED, say why
                        // before repeating the batch. The gate never calls the
                        // model, so an identical re-emit is the entire response
                        // the operator gets — which is exactly what made a
                        // blocked session read as a hung one. The explanation
                        // also names `/new` as the way out, because the usual
                        // reason a reply keeps failing is that the operator
                        // disagrees that a decision was needed at all.
                        let rejection = prompt_intake.last_rejection_explanation();
                        // An answer to one decision of several: say what it
                        // locked before the next is asked.
                        if let Some(previous) = pending_clarification.as_ref() {
                            for line in prompt_intake.newly_locked_lines(&previous.intake) {
                                print_newt(&line, color, verbose);
                            }
                        }
                        pending_clarification = Some(PendingClarification {
                            parent: Box::new(parent),
                            intake: prompt_intake,
                        });
                        if let Some(reason) = rejection {
                            print_newt(&reason, color, verbose);
                            println!();
                        }
                        // #2524 item 7: the batch itself is no longer printed
                        // here — the very next read (top of loop) goes
                        // through `present_clarification`, which shows it.
                        continue;
                    }

                    // Addendum item 6: the one moment that changes state —
                    // an answer locking a pending decision — printed nothing.
                    // Every refusal explains itself; the lock should too, so
                    // the operator can catch a wrong lock before the model
                    // spends a round on it.
                    if let Some(pending) = pending_clarification.as_ref() {
                        for line in prompt_intake.newly_locked_lines(&pending.intake) {
                            print_newt(&line, color, verbose);
                        }
                    }

                    // The successor receipt and its resolved manifest are now
                    // durable; it is safe to forget the session-only pending
                    // handoff. A still-unresolved answer takes the Ask branch
                    // above and replaces this state with a new parent.
                    if is_clarification_answer {
                        pending_clarification = None;
                    }

                    accepted = (
                        turn_posture,
                        prompt_intake,
                        turn_operating_mode,
                        is_clarification_answer,
                    );
                }
                let (turn_posture, prompt_intake, turn_operating_mode, is_clarification_answer) =
                    accepted;
                // Pin before deriving ANY cognition value for this accepted
                // turn. Context/retrieval setup may block while another tab
                // changes a dial; wire intent and nested readers must keep
                // the same capture. This guard drops on every later exit.
                let _turn_binding = crate::session_worker::bind_turn(tabs.active().session_id());
                let cognition = newt_core::cognition::effective_cognition();
                // Per-turn tool-event recorder (Step 17.6, #246): the
                // loop pushes one event per tool call; the save site
                // persists them into the turn's `events` column.
                let mut turn_tool_events: Vec<newt_core::ToolEvent> = Vec::new();
                // Per-turn phantom-reach recorder (#717): sibling to
                // `turn_tool_events`; the loop pushes one record per phantom
                // tool/capability reach; the save site persists them into the
                // turn's `phantom_reaches` column.
                let mut turn_phantom_reaches: Vec<newt_core::PhantomReach> = Vec::new();
                let mut turn_end_reason: Option<newt_core::TurnEndReason> = None;
                let mut turn_round_cap_hit = false;
                // #2313: one attempt ledger per turn; its totals price the turn.
                context_recorder.bind(&active_conversation_id);
                let turn_attempts = std::sync::Mutex::new(context_recorder.ledger());
                let t0 = std::time::Instant::now();
                let mut handoff = FailedRound::default();
                let primary = fallback_session
                    .as_ref()
                    .map_or(choice.name.as_str(), |s| s.primary.name.as_str());
                let primary = choice
                    .declared
                    .then(|| cfg.backends().find(|b| b.backend.name == primary))
                    .flatten();
                let mut fallback =
                    TurnFallback::new(primary, &choice.name, smart_config.is_some(), || {
                        conversation_route_pinned(
                            base_provider.as_deref(),
                            base_model.as_deref(),
                            conversation_store.as_ref(),
                            &active_conversation_id,
                        )
                    });
                let mut before_first_attempt = None;
                let mut turn_secrets =
                    newt_core::ocap::session_disclosure_filter(inf_key.as_deref());
                // Shared with the terminal thread under the cockpit, which
                // trips them from Ctrl-C; the session reads them exactly as
                // it always did.
                let turn_cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                let turn_exit = std::sync::atomic::AtomicBool::new(false);
                // Paired with `turn_ended` right after the blocking call
                // below. A `?` between them ends the session, which ends
                // the terminal's turn state with it, so no guard is needed.
                surface.turn_started(turn_cancel.clone());
                'dispatch: loop {
                    let turn_api = choice.api;
                    let turn_capabilities = choice.capability_decision();

                    // Pre-turn hardware snapshot: read the latest value the
                    // background sampler published (instant, never blocks). None
                    // unless verbose + a reachable DCGM (issue #414).
                    let hw_before = dgx_rx.as_ref().map(|rx| rx.borrow().clone());
                    if verbose {
                        if let Some(ref snap) = hw_before {
                            if snap.has_data() {
                                print_newt(&format!("hw: {}", snap.summary()), color, verbose);
                            }
                        }
                    }

                    // #3804. The presenter owns an activity row as soon as
                    // it accepts input. A second partial line here would
                    // become the prefix of the next warning in history.
                    if !terminal_owns_turn {
                        print_thinking(color);
                    }
                    newt_core::lifecycle::emit(newt_core::lifecycle::LifecycleEvent::Thinking);

                    // The active route may have changed since the previous turn
                    // (`/model`, `/backend`, a persona switch — all of which
                    // update `choice` + `inf_model` before `continue`ing). Re-derive
                    // the canonical capability identity here, at the head of the
                    // inference path, so every empirical lookup, observation, and
                    // rebudget below keys the CURRENT serving principal — never the
                    // previous model's evidence, and never poisoning a sibling
                    // instance that happens to share a model name.
                    let new_cap_id =
                        session_cap_id(choice.route_serving(), &choice.name, &inf_model);
                    token_gauge = gauge_for_cap_switch(token_gauge, &cap_id, &new_cap_id);
                    cap_id = new_cap_id;

                    // Per-model tuning: explicit config overrides global defaults.
                    let model_tune = cfg.find_model_tuning(&inf_model);
                    let configured_max_tool_rounds = model_tune
                        .and_then(|t| t.max_tool_rounds)
                        .unwrap_or_else(|| max_tool_rounds(&cfg));
                    // #1965: one derivation, carried whole. `eff_max_tool_rounds`
                    // is the number the loop enforces; `tool_round_limit` is the
                    // same value with its provenance, stamped into the turn's
                    // durable outcome so an escalation is recoverable later.
                    newt_core::tenacity::set_configured_tool_rounds(Some(
                        configured_max_tool_rounds,
                    ));
                    let tool_round_limit = effective_tool_round_limit(
                        configured_max_tool_rounds,
                        newt_core::tenacity::cli_tenacity(),
                        newt_core::tenacity::session_tool_rounds(),
                    );
                    let eff_max_tool_rounds = tool_round_limit.rounds;
                    let eff_workflow_grace_rounds = model_tune
                        .and_then(|t| t.workflow_grace_rounds)
                        .unwrap_or_else(|| workflow_grace_rounds(&cfg));
                    // #1162: the operator's live nudge dial (/nudge off|on).
                    let nudges_off =
                        std::env::var("NEWT_NUDGE").is_ok_and(|v| v.eq_ignore_ascii_case("off"));
                    let eff_narration_nudge_cap = model_tune
                        .and_then(|t| t.narration_nudge_cap)
                        .unwrap_or_else(|| narration_nudge_cap(&cfg));
                    let eff_mid_loop_trim = model_tune
                        .and_then(|t| t.mid_loop_trim_threshold)
                        .unwrap_or_else(|| mid_loop_trim_threshold(&cfg))
                        .min(eff_max_tool_rounds.saturating_sub(3));
                    // Token-based trim trigger (issue #223): per-model override, else
                    // the global `[tui].mid_loop_trim_tokens`. None OR zero disables
                    // (the zero-is-noop contract, F3).
                    let eff_mid_loop_trim_tokens = effective_mid_loop_trim_tokens(
                        model_tune.and_then(|t| t.mid_loop_trim_tokens),
                        cfg.tui.as_ref().and_then(|t| t.mid_loop_trim_tokens),
                    );
                    let eff_compaction_trigger_policy = compaction_trigger_policy(&cfg);
                    let eff_input_ceiling_pct = crate::context_window::input_ceiling_pct(&cfg);

                    // Lazy context-window discovery: /api/show is attempted at
                    // most ONCE per model per session — even when the fetch
                    // fails or the endpoint reports no context length, the
                    // `ctx_window_probed` negative cache prevents the
                    // every-turn refetch (Phase 20; `ensure_context_window`
                    // alone only early-outs on success). The derivation itself
                    // is `context_window::resolve`, shared with the startup
                    // memory budget and the `/settings` Model section (#2567).
                    // Metadata retries never wait on the UI thread. Consume a
                    // matching result before deriving this turn's budget.
                    if let Some(notice) =
                        window_discovery.update(&mut choice, &mut inf_context_window)
                    {
                        print_newt(&notice, color, verbose);
                    }
                    let (context_window, eff_estimate_ratio) = {
                        let entry = cap_cache.entry(cap_id.clone()).or_default();
                        // #1199: the server-declared window from session-start
                        // adopt (`inf_context_window`) is authoritative and
                        // cache-independent. Only fall back to the cache-side
                        // probe (`ensure_context_window`) when adopt got NONE —
                        // e.g. an authed gateway adopt couldn't reach — so a
                        // stale cached None can never starve a discovered
                        // window. The cache still holds the LEARNED facts
                        // (max_ok_input, estimate_ratio).
                        let updated = inf_kind != newt_core::BackendKind::Openai
                            && inf_context_window.is_none()
                            && ctx_window_probed.insert(cap_id.clone())
                            && probe::ensure_context_window(
                                entry,
                                &inf_url,
                                &inf_model,
                                !real_context_discovery(&cfg, &inf_model),
                                inf_kind,
                                inf_key.as_deref(),
                            );
                        let facts = crate::context_window::facts_for(
                            &cfg,
                            inf_kind,
                            &inf_model,
                            inf_context_window,
                            entry,
                            &community_tunings,
                            recovered_context_windows.get(&cap_id).copied(),
                            context_size_override,
                        );
                        let ratio = entry.estimate_ratio;
                        if updated {
                            probe::save_cache(&cap_cache);
                        }
                        (crate::context_window::resolve(facts), ratio)
                    };
                    let eff_context_window = context_window.full_window;
                    let eff_safe_context = context_window.safe_context;
                    let eff_max_ok_input = context_window.max_ok_input;
                    last_exposure_budget = eff_safe_context.map(|s| s as usize);

                    // Memory providers keep their history but follow the
                    // currently selected model's budget. Rebinding every turn
                    // covers `/model`, `/backend`, and persona-driven routes,
                    // including switches that retain conversation context.
                    let active_memory_budget = probe::resolve_memory_budget(
                        mem_cfg.context_tokens,
                        eff_context_window,
                        cap_cache.get(&cap_id),
                    );
                    memory.set_context_tokens(active_memory_budget);
                    // A SESSION-INHERITING summarizer must follow the switch too —
                    // otherwise the history provider says "backend B, smaller
                    // window" while the embedded summarizer still targets backend A
                    // (the split-brain #1647 left open). Rebuild it from the CURRENT
                    // route, but only when that route actually changed, and only
                    // when it is not pinned. `set_summarizer` builds at most once
                    // and only if a Summarizing provider is present.
                    if summarizer_follows_route {
                        let route = (inf_url.clone(), inf_model.clone(), inf_kind);
                        if route != last_summarizer_route {
                            memory.set_summarizer(|| {
                                build_session_summarizer(
                                    &sum_cfg,
                                    &cfg,
                                    &inf_url,
                                    &inf_model,
                                    inf_kind,
                                    &inf_key,
                                    Some(active_memory_budget),
                                    color,
                                    run_allowance.clone(),
                                )
                            });
                            last_summarizer_route = route;
                        }
                    }

                    let eff_num_ctx = context_window.num_ctx;

                    // Build message list from memory manager. A fresh runtime
                    // block is prepended to the (frozen) system prompt EACH turn
                    // so the model can actually see its own name, the harness,
                    // the backend, and the current time — env-vars the agent
                    // would otherwise hallucinate (issue: model confabulated an
                    // identity for commit attribution). build_messages only uses
                    // the system string to fill message[0], so per-turn variation
                    // is safe.
                    // Step 26.3/26.4: resolve the per-turn feature set once (used
                    // for the <state> injection here and the ChatCtx fields below).
                    let turn_disposition = prompt_intake.disposition();
                    #[cfg(all(unix, feature = "rich-tui"))]
                    conversation_mode_states
                        .plan
                        .begin_plan_display(turn_disposition);
                    // Plan-before-act: what the ledger held before this turn,
                    // so the turn-end hook can tell a plan set now from one
                    // carried over.
                    let plan_before = newt_core::StepLedger::snapshot(step_ledger);
                    let turn_manager = context_manager(&cfg, context_manager_override);
                    let turn_features =
                        context_features(&cfg, turn_manager, &context_features_override, inf_kind);
                    // Step 24.8 (#559): the selected preset's rewrite policy. This
                    // is what makes `/context manager append-only` mean something —
                    // without it the selector would confirm a setting the loop
                    // never reads.
                    let turn_rewrites_history = turn_manager.rewrites_history();
                    let tool_offload_on = turn_features.tool_offload;
                    let scratchpad_on = turn_features.scratchpad;
                    let semantic_on = turn_features.semantic;
                    if crate::settings_form::shepherding() != newt_core::config::ShepherdSetting::On
                    {
                        herdr_panes = None;
                    } else if herdr_panes.is_none() {
                        herdr_panes =
                            crate::herdr_panes::Panes::open(|k| std::env::var(k).ok(), true);
                    }
                    let mut session_controls = session_control_prompt(
                        active_operating_mode,
                        turn_operating_mode,
                        turn_posture.as_ref(),
                    );
                    if let Some(panes) = &herdr_panes {
                        session_controls.push_str(&panes.note());
                    }
                    if let Some(panes) = &devops {
                        panes.append_drive_guidance(&mut session_controls, pane_intent);
                    }
                    if let Some(held) = approve.attention() {
                        session_controls.push_str(&held);
                    }
                    // Resolve the turn's authority before automatic Git metadata,
                    // not only before tool dispatch. The same value is the gate
                    // base and the ChatCtx authority later in this turn.
                    let recalled_caveats = permission_state
                        .recalled_caveats(cap.caveats(), cap.delegation().map(|d| d.caveats()))?;
                    let turn_caveats = operating_mode_caveats(
                        cfg.tool_exposure().read_only,
                        active_operating_mode,
                        conversation_mode_states.plan.is_active(),
                        meet_persona_caveats(
                            effective_caveats(&recalled_caveats, turn_posture.as_ref()),
                            active_persona.as_ref(),
                        ),
                    );
                    let (turn_caveats, turn_project) =
                        session_caveats.for_turn(workspace, &cfg, turn_caveats);
                    // #2937: name each piece so the request report can attribute it (TUI preview: #2959).
                    refresh_prompt_override!();
                    let turn_components = cfg.prompt_components().unwrap_or_default();
                    let mut ws_state = workspace_state_block(workspace, &turn_caveats.fs_read);
                    if let Some(note) = environment_change_note(
                        std::mem::take(&mut operator_commands_untold),
                        std::mem::take(&mut resumed_untold),
                    ) {
                        ws_state.push_str("\n\n");
                        ws_state.push_str(&note);
                    }
                    let runtime_ctx = runtime_context_parts(
                        &inf_model,
                        &inf_url,
                        inf_kind,
                        &session_identity,
                        turn_disposition,
                    );
                    let communication_style = tabs
                        .active()
                        .sidecar
                        .personality
                        .resolve(active_persona.as_ref().and_then(|p| p.profile.personality))
                        .prompt_block();
                    // Resolve current tab overrides against the current persona
                    // on every accepted turn. Never bake style into the frozen
                    // system/history: switching or clearing a persona must not
                    // leave an old block behind. Unspecified style adds no bytes.
                    // A project preset applies to the generated guidance and the wire
                    // catalog together. Leave a verbatim operator prompt untouched.
                    let turn_exposure = newt_core::ExposureSettings::from(cfg.tool_exposure())
                        .with_project(turn_project)
                        .for_operating_mode(active_operating_mode);
                    let scoped_system = (turn_exposure.project.is_some()
                        && !matches!(last_override, Ok(Some(_))))
                    .then(|| {
                        crate::assemble_session_prompt(
                            workspace,
                            &memory,
                            active_persona.as_ref(),
                            &active_conversation_id,
                            &cfg,
                            Some(&report_sink),
                            Some(&turn_exposure),
                        )
                    });
                    let assembled = crate::turn_system::assemble_turn_system(
                        &crate::turn_system::TurnSystemParts {
                            ws_state: &ws_state,
                            session_cwd: &session_cwd,
                            runtime: &runtime_ctx,
                            components: &turn_components,
                            system: scoped_system.as_deref().unwrap_or(&system),
                            session_controls: &session_controls,
                            communication_style: &communication_style,
                            is_clarification_answer,
                            decision_notes: &prompt_intake.decision_notes(),
                        },
                    );
                    for n in &assembled.notes {
                        report_sink.annotate(&n.label, &n.source, &n.text);
                    }
                    let mut turn_system = assembled.text;
                    // Step 26.4 / 27.4: the working-memory head (usage hints, then
                    // the <state> block) rides the ephemeral message[0] and is NEVER
                    // persisted to the log. Shared with the headless driver (#2314).
                    if let Some(head) = newt_core::agentic::working_memory_head(
                        scratchpad_on
                            .then_some(&scratchpad_store as &dyn newt_core::ScratchpadStore),
                        turn_features.scheduled,
                    ) {
                        report_sink.annotate(
                            "working-memory head",
                            "newt_core::agentic::working_memory_head",
                            &head,
                        );
                        turn_system = format!("{head}\n\n{turn_system}");
                    }
                    // Step 26.5.4 (#582): semantic RAG — index the repo's code once
                    // (lazily, on the first active turn), then inject a
                    // <code_evidence> block at the turn head (also ephemeral, never
                    // persisted). An absent embedding model degrades to a no-op.
                    // Step 26.5: build the embedder once when semantic is on — it
                    // serves the turn-head indexing/injection (26.5.4) AND the
                    // code_search tool's ChatCtx searcher (26.5.5), so it must
                    // outlive the ChatCtx below.
                    let mut semantic_cfg = cfg
                        .context
                        .as_ref()
                        .map(|c| c.semantic.clone())
                        .unwrap_or_default();
                    // #1279: with no explicit embedding_model_path, adopt the
                    // pulled default model (`newt models pull-embed`) if present,
                    // so on-host semantic retrieval works with zero config. The
                    // fs presence check lives here; the precedence is pure.
                    semantic_cfg.embedding_model_path = effective_embedding_model_path(
                        semantic_cfg.embedding_model_path.take(),
                        newt_inference::palette::embed_model_dir_if_present(),
                    );
                    // #720: the embedder is a `Box<dyn Embedder>` so it can be
                    // EITHER the HTTP `EmbeddingsClient` OR the in-process candle
                    // embedder (when `embeddings_api = "embedded"`) — the latter
                    // computes embeddings locally so retrieval never touches the
                    // DGX chat model's VRAM. The selection is a pure helper.
                    let semantic_embedder: Option<std::sync::Arc<dyn newt_core::Embedder>> =
                        if semantic_on {
                            if semantic_embedder_unavailable_reason(&semantic_cfg).is_some() {
                                None
                            } else {
                                Some(std::sync::Arc::from(build_semantic_embedder(
                                    &semantic_cfg,
                                    &inf_url,
                                    inf_kind,
                                    inf_key.as_deref(),
                                )))
                            }
                        } else {
                            None
                        };
                    // Iteration #4: surface a finished background embed once.
                    if let Some(n) = poll_semantic_indexing(&rt, &mut semantic_warmup) {
                        if n == 0 {
                            print_harness_notice(&semantic_zero_index_hint(&semantic_cfg), color);
                        } else {
                            print_newt(
                                &format!("semantic: indexed {n} code chunks (background)"),
                                color,
                                verbose,
                            );
                        }
                    }
                    if let Some(embedder) = semantic_embedder.as_ref() {
                        if !semantic_indexed {
                            // Attempt indexing ONCE per session (reset on /new),
                            // whether or not it yields chunks — so a missing
                            // embedding model doesn't re-walk + re-embed every turn.
                            semantic_indexed = true;
                            // Use the harness-owned source registry rather than a
                            // second rs/py list: prompt steering, exact inventory,
                            // semantic retrieval, and structural navigation now
                            // agree on what "code" means. Gather caps still bound
                            // the embedding work. #1387 keeps the manifest so
                            // completeness / index_id are honest.
                            let source_extensions = resolved_source_extensions(workspace, &cfg);
                            let (files, manifest) = newt_core::gather_with_manifest(
                                workspace,
                                &source_extensions,
                                newt_core::GatherCaps::default(),
                            );
                            let (git_head, dirty) =
                                lightweight_git_meta(workspace, &turn_caveats.fs_read);
                            index_status.generation = index_status.generation.saturating_add(1);
                            index_status.manifest = Some(manifest);
                            index_status.git_head = git_head;
                            index_status.dirty = dirty;
                            if !files.is_empty() {
                                print_newt(
                                    &format!(
                                        "embedding {} files for semantic retrieval in the \
                                         background — retrieval rides the lexical floor \
                                         until it finishes",
                                        files.len()
                                    ),
                                    color,
                                    verbose,
                                );
                                semantic_warmup = Some(spawn_semantic_indexing(
                                    &rt,
                                    files,
                                    std::sync::Arc::clone(embedder),
                                    std::sync::Arc::clone(&semantic_index),
                                    semantic_cfg.on_embed_failure,
                                ));
                            }
                        }
                        if let Some(result) = tokio::task::block_in_place(|| {
                            rt.block_on(newt_core::retrieve_ranked(
                                &task,
                                embedder.as_ref(),
                                semantic_index.as_ref(),
                                semantic_cfg.top_k,
                                Some(&retrieval_steer),
                                Some(&index_status),
                            ))
                        }) {
                            if let Some(block) = newt_core::render_code_evidence(&result) {
                                nav_session.turn_counter =
                                    nav_session.turn_counter.saturating_add(1);
                                let pins: Vec<_> =
                                    retrieval_steer.pinned.iter().map(|h| h.loc_key()).collect();
                                let ctx_hash = newt_core::hash_context(block.as_bytes());
                                nav_session.ledger.record_semantic(
                                    nav_session.turn_counter,
                                    &task,
                                    &result,
                                    &pins,
                                    &retrieval_steer.excluded_paths,
                                    &ctx_hash,
                                );
                                nav_session.last_semantic = Some(result);
                                report_sink.annotate(
                                    "code evidence",
                                    "newt_core::render_code_evidence",
                                    &block,
                                );
                                turn_system = format!("{block}\n\n{turn_system}");
                            }
                        }
                    }
                    // Step 26.6a (#585): inject the <experience> block (relevant
                    // past lessons for this task) at the turn head — ephemeral
                    // message[0], never persisted (like <state> / <code_evidence>).
                    let experiential_on = turn_features.experiential;
                    if experiential_on {
                        if let Some(block) = newt_core::experience_block(
                            &experience_store,
                            &task,
                            newt_core::EXPERIENCE_TOP_K,
                        ) {
                            report_sink.annotate(
                                "experience",
                                "newt_core::experience_block",
                                &block,
                            );
                            turn_system = format!("{block}\n\n{turn_system}");
                        }
                    }
                    // Step 26.6b (#586): inject the compiled <plan> checklist at the
                    // turn head as labelled advisory data, not system policy.
                    let scheduled_on = turn_features.scheduled;
                    let mut plan = scheduled_on
                        .then(|| newt_core::plan_block(step_ledger))
                        .flatten();
                    if let (Some(plan), Some(host)) = (&mut plan, &shepherd_host) {
                        if newt_core::config::shepherd_setting(&cfg).hands_plans_to_members()
                            && crate::shepherd_run::seated_on(&cfg, &choice).is_ok()
                        {
                            if let Some(guidance) = plan_check_notices(
                                &newt_core::StepLedger::snapshot(step_ledger),
                                host.default_check().as_deref(),
                                None,
                                false,
                                false,
                            )
                            .1
                            {
                                plan.push('\n');
                                plan.push_str(&guidance);
                            }
                        }
                    }
                    // #2938: the operator's file is the whole system message;
                    // nothing the session assembled rides along.
                    let turn_system = crate::system_prompt_edit::turn_system_text(
                        last_override
                            .as_ref()
                            .ok()
                            .and_then(Option::as_ref)
                            .map(|o| o.text.as_str()),
                        || turn_system,
                    );
                    let messages = messages_with_plan(
                        memory.build_messages(&turn_system, &task),
                        plan.as_deref(),
                    );
                    // The save_note sink borrows the manager for this call
                    // only; `/remember` and `save_note` share its NoteStore
                    // (one write path, one scan, one cap). Step 19.3, #248.
                    let mut note_sink = ManagerNoteSink {
                        memory: &mut memory,
                    };
                    // Cross-session recall source (Step 17.5, #246): the
                    // model's `recall` tool searches this workspace's PAST
                    // conversations through the same store `/recall` reads —
                    // minus the conversation we're in (that's what context
                    // is for). `None` in an ephemeral session (17.7): no
                    // store handle means no reads either, so ambient
                    // conversations can never leak into an ephemeral run.
                    let recall_source = conversation_store.as_ref().map(|store| {
                        newt_core::StoreRecallSource::new(store, &active_conversation_id)
                    });
                    // One conversation-fenced prompt resolver serves both the
                    // always-on `prompt_read` tool and, when progressive
                    // disclosure is enabled, the compatibility
                    // `memory_fetch prompt:<uuid>` route.
                    let durable_prompt_source_owner = conversation_store.as_ref().map(|store| {
                        newt_core::agentic::StorePromptSource::new(store, &active_conversation_id)
                    });
                    let ephemeral_prompt_source_owner = conversation_store
                        .is_none()
                        .then(|| ephemeral_prompt_store.source(active_conversation_id.clone()));
                    let prompt_source: Option<&dyn newt_core::agentic::PromptSource> = match (
                        durable_prompt_source_owner.as_ref(),
                        ephemeral_prompt_source_owner.as_ref(),
                    ) {
                        (Some(source), _) => Some(source),
                        (None, Some(source)) => Some(source),
                        (None, None) => None,
                    };
                    // One conversation-fenced artifact adapter serves both the
                    // model-facing artifact_read tool and all lifecycle writers
                    // for this turn. Persistent mode writes through SQLite;
                    // ephemeral mode uses the session-local hash-chained ledger.
                    let durable_artifact_store_owner = conversation_store.as_ref().map(|store| {
                        newt_core::agentic::StoreArtifactStore::new(
                            store,
                            active_conversation_id.clone(),
                        )
                    });
                    let artifact_source: Option<&dyn newt_core::agentic::ArtifactSource> = match (
                        durable_artifact_store_owner.as_ref(),
                        ephemeral_artifact_store.as_ref(),
                    ) {
                        (Some(store), _) => Some(store),
                        (None, Some(store)) => Some(store),
                        (None, None) => None,
                    };
                    let artifact_sink: Option<&dyn newt_core::agentic::PromptArtifactSink> = match (
                        durable_artifact_store_owner.as_ref(),
                        ephemeral_artifact_store.as_ref(),
                    ) {
                        (Some(store), _) => Some(store),
                        (None, Some(store)) => Some(store),
                        (None, None) => None,
                    };
                    // Progressive-disclosure memory (Workstream A MVP, #319):
                    // The `note:` reader is needed under disclosure = "index";
                    // live spill/compaction retrieval is wired in every session,
                    // independently of note disclosure or durable storage.
                    // The source reads `note:` bodies from an
                    // independent read-only NoteStore over the same NOTES file
                    // the MemoryManager froze (the `note_sink` holds the only
                    // &mut to the manager), and `turn:` bodies from the session
                    // ConversationStore (workspace-fenced). Both surfaces
                    // already exist — no new persistence.
                    let memory_disclosure_index = cfg
                        .memory
                        .as_ref()
                        .map(|m| m.disclosure == newt_core::MemoryDisclosure::Index)
                        .unwrap_or(false);
                    let mem_fetch_notes = if memory_disclosure_index {
                        use newt_core::MemoryProvider as _;
                        let mut ns = newt_core::NoteStore::default_path();
                        let _ = rt.block_on(ns.initialize(&newt_core::SessionContext {
                            workspace: workspace.to_string(),
                            session_id: active_conversation_id.clone(),
                        }));
                        Some(ns)
                    } else {
                        None
                    };
                    let memory_source = memory_fetch_source(
                        mem_fetch_notes.as_ref(),
                        conversation_store.as_ref(),
                        &spill_store,
                        &compaction_store,
                        prompt_source,
                    );
                    // Compression summarizer (Step 18.4, #247): rebuilt per
                    // turn so a mid-session `/backend` or model switch takes
                    // effect immediately.
                    // The same effective context cap the main loop sends — the
                    // summary request must not be silently truncated at Ollama's
                    // default window (F5).
                    let loop_summarizer = smart_config.is_none().then(|| {
                        build_session_summarizer(
                            &sum_cfg,
                            &cfg,
                            &inf_url,
                            &inf_model,
                            inf_kind,
                            &inf_key,
                            eff_num_ctx,
                            color,
                            run_allowance.clone(),
                        )
                    });
                    // Persona tools guide catalog order. They neither remove
                    // schemas nor grant or deny execution authority.
                    let persona_tools = active_persona
                        .as_ref()
                        .and_then(|p| p.profile.tools.as_deref());
                    // #3645: hold changed pinned `read` tools for this turn.
                    let (runbook, hold_notes) = runbook_for_turn(
                        cfg.runbook(),
                        active_operating_mode,
                        || mcp.tool_digests(),
                        &mut runbook_hold_notes,
                    );
                    for note in &hold_notes {
                        newt_core::agentic::print_harness_notice(note, color);
                    }
                    // Cognition always rides the Responses wire and may also
                    // project to Chat Completions when the endpoint explicitly
                    // advertises that extension. Otherwise say so once — never
                    // silently accept and ignore a live dial.
                    if cognition.is_some() && !cognition_scope_noted {
                        let responses = choice.kind == newt_core::BackendKind::Openai
                            && turn_api == newt_core::OpenAiApi::Responses;
                        let capable_chat = choice.kind == newt_core::BackendKind::Openai
                            && turn_capabilities.chat_completions().cognition == Some(true);
                        if !responses && !capable_chat {
                            print_newt(
                                "note: the active backend does not advertise cognition wire controls; the semantic selection is retained.",
                                color,
                                verbose,
                            );
                            cognition_scope_noted = true;
                        }
                    }
                    // Explicit operating modes, model Plan, and any posture
                    // clamp remain ceilings when the gate replays old grants
                    // or admits new ones. An inferred style adds no ceiling.
                    let preset_clamp = operating_mode_permission_clamp(
                        cfg.tool_exposure().read_only,
                        active_operating_mode,
                        conversation_mode_states.plan.is_active(),
                        turn_posture
                            .as_ref()
                            .and_then(ActivePosture::permission_clamp)
                            .cloned(),
                    );
                    // #774 (P0): the exec FLOOR threaded to the bypass is the
                    // operator's `[tui.permissions]` exec clamp — a NON-OPTIONAL
                    // floor enforced even with no active `/posture`.
                    // `turn_caveats.exec` is the base clamp already met with the
                    // posture preset (meet-only), so `/posture` only tightens
                    // it when a permission floor is actually configured.
                    let exec_floor = exec_floor_from(&turn_caveats.exec, preset_clamp.is_some());
                    // Build the gate whenever the session has a usable TTY — NOT
                    // only when authorization prompting is on. `ask_question`
                    // (request_user_input) needs a present operator; permission
                    // prompting is a separate policy carried as
                    // `authorization_prompts_enabled`. A truly headless session
                    // (non-interactive) still gets `None` and the honest headless
                    // response.
                    permission_state.mcp_net_prompt_default = cfg
                        .tui
                        .as_ref()
                        .map(|tui| tui.permissions.mcp_net_prompt_default);
                    permission_state.prompt_default = cfg
                        .tui
                        .as_ref()
                        .and_then(|tui| tui.permissions.prompt_default);
                    let mut permission_gate = interactive.then(|| PromptPermissionGate {
                        pending_command_retries: Default::default(),
                        // C1: ask the UI thread, never this one.
                        ask_surface: Some(&ask_surface),
                        #[cfg(feature = "rich-tui")]
                        open_panel: terminal_owns_turn.then_some(&open_permission_panel),
                        state: &mut permission_state,
                        base: turn_caveats.clone(),
                        key_path: key_path.clone(),
                        conversation_id: active_conversation_id.clone(),
                        log_path: permission_log_path.clone(),
                        denials_path: permission_denials_path.clone(),
                        config_path: permission_config_path.clone(),
                        preset_clamp: preset_clamp.clone(),
                        delegation: cap.delegation(),
                        danger: production_danger_table(),
                        color,
                        verbose,
                        authorization_prompts_enabled: prompt_permissions_enabled,
                        web_decision_timeout: crate::permissions::WEB_DECISION_TIMEOUT,
                        cancel: Some(&*turn_cancel),
                        exit: Some(&turn_exit),
                        ask_human: prompt_permission_choice
                            as fn(
                                &newt_core::tty::PromptWindow,
                                &newt_core::interaction_surface::SurfaceInteraction,
                            ) -> PromptChoice,
                    });
                    // Per-round observation hook (Phase 20,
                    // docs/design/model-self-tuning.md §2.2): evidence is
                    // applied to the capability cache and saved AT THE MOMENT
                    // OF OBSERVATION, so an accepted prompt survives a turn
                    // that later bails, errors, or hits the round cap — the
                    // motivating failure discarded a backend-accepted
                    // 8,734-token prompt because the only write-back lived in
                    // the Ok-arm epilogue below. `turn_saw_accepted` is a Cell
                    // so the epilogue can read it without contending with the
                    // closure's captures. Keep hard-400 discovery separate
                    // from the ordinary session probe: only the former may
                    // tighten an explicit per-turn window in the gauge.
                    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
                    let turn_saw_accepted = std::cell::Cell::new(false);
                    let recovered_context_window = std::cell::Cell::new(None);
                    let mut on_obs = |obs: newt_core::RoundObservation| {
                        if matches!(obs, newt_core::RoundObservation::Accepted { .. }) {
                            turn_saw_accepted.set(true);
                        }
                        // Inner block: the `entry` borrow must end before
                        // `save_cache` takes its shared borrow of the map.
                        let (dirty, persisted_hard_window) = {
                            let entry = cap_cache.entry(cap_id.clone()).or_default();
                            let dirty = probe::apply_observation_with_input_ceiling_pct(
                                entry,
                                &obs,
                                &today,
                                eff_input_ceiling_pct,
                            );
                            (dirty, entry.hard_context_window)
                        };
                        if matches!(obs, newt_core::RoundObservation::ContextWindow400 { .. }) {
                            let hard_window = persisted_hard_window
                                .expect("a numbered context-window observation persists its cap");
                            recovered_context_windows.insert(cap_id.clone(), hard_window);
                            inf_context_window = Some(hard_window);
                            recovered_context_window.set(Some(hard_window));
                        };
                        if dirty {
                            probe::save_cache(&cap_cache);
                        }
                    };
                    // Profile technique: retry (R2 action arm) — when the profile
                    // enables `retry`, lend the loop a per-turn write ledger so the
                    // file-write tools record newt's OWN writes; the post-turn gate
                    // then reverts exactly those files (and only those — a file newt
                    // did not write is never touched).
                    let retry_ledger =
                        active_profile
                            .as_ref()
                            .filter(|p| p.enables("retry"))
                            .map(|_| {
                                std::cell::RefCell::new(newt_core::verify_gate::WriteLedger::new())
                            });
                    // Under the cockpit the terminal thread owns the keyboard
                    // for the whole session: no cbreak, no watcher here.
                    let interruptible = io::stdin().is_terminal()
                        && io::stdout().is_terminal()
                        && !terminal_owns_turn;
                    // (tool_offload_on / scratchpad_on resolved at the turn head.)
                    // Prompt artifacts observe repository identity for every
                    // inference turn, independent of roadmap binding. This is
                    // a read-only before/after fact, not an authorship claim.
                    let artifact_head_before_turn = before_first_attempt
                        .get_or_insert_with(|| {
                            git_head_snapshot(session_git_tool.as_ref(), &turn_caveats)
                        })
                        .clone();
                    // #1062 auto-capture: snapshot HEAD before the turn so the
                    // after-turn hook can tell whether the model committed. Only
                    // when a roadmap is active (a possibly-bound turn) — otherwise
                    // skip the git read entirely.
                    let head_before_turn = active_roadmap_id
                        .as_ref()
                        .and_then(|_| git_head_short(artifact_head_before_turn.as_ref()));
                    // #1235: publish the universal tool spill-view height for
                    // this turn (process-wide knob, output_budget precedent).
                    // #1640: on the LEAN surface the committed excerpt is the
                    // whole record (no viewport to recover hidden lines), so
                    // `committed_spill_lines` forces it unbounded there; only the
                    // RICH surface collapses + offers the interactive viewport.
                    let configured_spill_lines = effective_spill_lines(
                        spill_lines(&cfg),
                        newt_core::config::session_spill_lines(),
                    );
                    // Review fix (#1663): the forced value applies to the
                    // COMMITTED record only. The LIVE in-progress viewport keeps
                    // the configured height on every surface — reusing the
                    // forced 0 for the live gate below silently killed the lean
                    // live viewport (#1235), which this PR must not change.
                    let committed_view =
                        committed_spill_lines(surface_is_rich, configured_spill_lines);
                    newt_core::set_spill_lines(committed_view);
                    // Time markers are for a transcript a human SCROLLS. A
                    // piped or headless run is bytes something else will diff,
                    // and a wall clock there makes that comparison unstable —
                    // so the cadence is the operator's setting on the
                    // interactive surface and hard 0 everywhere else. Same
                    // shape, and the same argument, as `set_spill_summary`
                    // below.
                    newt_core::set_time_marker_secs(if surface_is_rich {
                        crate::time_marker_secs(&cfg)
                    } else {
                        0
                    });
                    // Under the cockpit the live viewport is not constructed:
                    // it paints with cursor motion the presenter drops by design
                    // The action history owns live feedback for claimed
                    // calls. Others keep the tool spinner (#1727).
                    #[cfg(feature = "live-spill")]
                    let live_spill = (configured_spill_lines > 0
                        && live_spill_capable(terminal_owns_turn))
                    .then_some(())
                    .and_then(|()| {
                        // #1410: `stdout` now returns the `Arc` itself —
                        // registration with the line arbiter needs
                        // `Arc<dyn Ephemeral>`, so the constructor owns the
                        // wrapping rather than leaving it to each caller.
                        crate::live_spill::LiveSpillRenderer::stdout(
                            configured_spill_lines,
                            color,
                            completed_spills.clone(),
                        )
                    });
                    // #1640 Layer 1 + review fix (#1663): publish the
                    // committed-result mode AFTER the live renderer exists,
                    // because the collapse's whole justification is "the
                    // viewport + /spill vocabulary can recover the detail" —
                    // so the default engages ONLY when this turn actually has
                    // the completed-spill viewport (rich + live-spill built +
                    // renderer constructed). Rich-but-piped, or live-spill
                    // compiled out → no viewport → spilled results keep the
                    // excerpt. The /spill summary override still forces it.
                    #[cfg(all(feature = "rich-tui", feature = "live-spill"))]
                    let summary_recoverable = surface_is_rich && live_spill.is_some();
                    #[cfg(not(all(feature = "rich-tui", feature = "live-spill")))]
                    let summary_recoverable = false;
                    newt_core::set_spill_summary(crate::effective_spill_summary(
                        summary_recoverable,
                        spill_summary_override,
                    ));
                    #[cfg(feature = "live-spill")]
                    let spill_input = live_spill
                        .as_deref()
                        .map(|spill| spill as &dyn crate::SpillInput);
                    #[cfg(not(feature = "live-spill"))]
                    let spill_input: Option<&dyn crate::SpillInput> = None;
                    // #1303: the mouse tier is `mouse_capable()` (both TTYs +
                    // TERM + platform/feature) AND the `[tui] mouse_viewport`
                    // opt-in — a strict superset of the keyboard tier, read here
                    // mirroring `spill_lines(&cfg)`. Always false on the lean /
                    // non-interactive / opted-out path (Clause A / E).
                    #[cfg(feature = "live-spill")]
                    let mouse_tier = mouse_capable(mouse_viewport(&cfg));
                    #[cfg(not(feature = "live-spill"))]
                    let mouse_tier = false;
                    // The core sees this collaborator only in human-selected
                    // Auto. It is bound to this conversation and any model
                    // selection takes effect on a later outer turn.
                    let turn_auto_mode_control =
                        conversation_mode_states.auto.bind(&active_conversation_id);
                    // #2424: bound to this conversation so its draft persists
                    // to THIS conversation's plan.md, not a shared/global one.
                    let turn_plan_draft_sink = conversation_mode_states.plan_draft.bind(
                        &active_conversation_id,
                        plan_objective(active_prompt_context.as_ref()),
                        &persist_plan_to_disk,
                    );
                    let local_panes = devops.as_mut().filter(|p| {
                        p.enabled()
                            && model_input_origin.is_operator()
                            && active_operating_mode == OperatingMode::DevOps
                    });
                    let pane_active = local_panes.is_some();
                    let pane_pi_enabled = local_panes.as_ref().is_some_and(|p| p.pi_enabled);
                    let local_panes = std::sync::Mutex::new(local_panes);
                    let drive_pane = |args: &serde_json::Value| {
                        let mut guard = local_panes
                            .lock()
                            .map_err(|_| "DevOps pane unavailable".to_owned())?;
                        let pane = guard.as_deref_mut().ok_or("No operator pane")?;
                        if cfg.tool_exposure().read_only
                            && args["action"] != "read"
                            && args["action"] != "pi_read"
                        {
                            return Err("Read-only tool profile".into());
                        }
                        pane.call(pane_intent, args, &ask_surface)
                            .map_err(|e| format!("{e:#}"))
                    };
                    let devops_pane =
                        pane_active.then_some(&drive_pane as &newt_core::agentic::DevOpsPane<'_>);
                    let herdr_state = std::sync::Mutex::new(
                        herdr_panes
                            .as_mut()
                            .filter(|_| model_input_origin.is_operator()),
                    );
                    let herdr_call = |args: &serde_json::Value| {
                        let mut guard = herdr_state
                            .lock()
                            .map_err(|_| "Herdr panes unavailable".to_owned())?;
                        let panes = guard.as_deref_mut().ok_or("No Herdr panes")?;
                        panes
                            .call(args, cfg.tool_exposure().read_only, &ask_surface)
                            .map_err(|e| format!("{e:#}"))
                    };
                    let herdr_panes_tool = herdr_state
                        .lock()
                        .is_ok_and(|g| g.is_some())
                        .then_some(&herdr_call as &newt_core::agentic::DevOpsPane<'_>);
                    let lead = crate::herding::lead(
                        flock.as_deref(),
                        herd_owner,
                        active_prompt_context.as_ref(),
                        herd_enabled,
                    );
                    let herd_call = |args: &serde_json::Value| {
                        lead.as_ref().ok_or("Herding unavailable")?.call(args, |r| {
                            crate::herding::review(r, &ask_surface, worker_feedback.as_ref())
                        })
                    };
                    let herding = lead
                        .is_some()
                        .then_some(&herd_call as &newt_core::agentic::flock::HerdTool<'_>);
                    let operating_mode_control = (active_operating_mode == OperatingMode::Auto)
                        .then_some(
                            &turn_auto_mode_control
                                as &dyn newt_core::agentic::OperatingModeControl,
                        );
                    // Session disclosure filter: register the live provider secret
                    // so a tool result or summary echoing it is value-redacted
                    // before it reaches the model. Outlives the ChatCtx below.
                    if let Some(key) = inf_key.as_ref() {
                        turn_secrets.register(key.clone());
                    }
                    let session_disclosure = turn_secrets.clone();
                    // Also install it on this thread so the memory / observation /
                    // compaction / spill paths (via `redact_secrets`) value-filter
                    // against the same secret. The turn runs on this thread
                    // (`block_in_place` + current-thread `block_on`), so the TLS is
                    // visible throughout.
                    let _disclosure_guard =
                        newt_core::ocap::scoped_session_disclosure(session_disclosure.clone());
                    let turn_smart_harness = match session_smart_harness(
                        &mut smart_sessions,
                        smart_config.as_ref(),
                        (&active_conversation_id, || messages.len() > 2),
                        (workspace, &turn_caveats),
                        (&inf_url, inf_kind, turn_api),
                    ) {
                        Ok(harness) => harness,
                        Err(error) => {
                            print_newt(&format!("smart harness: {error}"), color, verbose);
                            surface.turn_ended();
                            continue 'session;
                        }
                    };
                    #[cfg(feature = "live-spill")]
                    let live_output = live_spill
                        .as_ref()
                        .map(|spill| spill.clone() as std::sync::Arc<dyn newt_core::LiveOutput>);
                    #[cfg(not(feature = "live-spill"))]
                    let live_output = None;
                    let response = with_live_spill_watch(
                        interruptible,
                        &turn_cancel,
                        mouse_tier,
                        spill_input,
                        || {
                            // #1285: build the model-free where_is index once per session
                            // (the gather is a capped, cheap structural walk — no model,
                            // no network). The typed-verdict lookup then rides this turn.
                            finish_nav_warmup(
                                &rt,
                                &mut nav_warmup,
                                &mut where_is_index,
                                &mut nav_session,
                            );
                            // Iteration #3: while the warm-up is still building, do NOT
                            // rebuild inline either — this turn rides the regex floor.
                            if nav_warmup.is_none()
                                && (where_is_index.is_none() || nav_session.usage.is_none())
                            {
                                ensure_nav_indexes(
                                    workspace,
                                    &cfg,
                                    &mut where_is_index,
                                    &mut nav_session,
                                    &index_status,
                                    newt_core::config::context_index_enabled(&cfg),
                                    live_output.clone(),
                                );
                            }
                            tokio::task::block_in_place(|| {
                                let turn = chat_complete_routed(
                                    ChatCtx {
                                        shell_dialect,
                                        command_budget,
                                        // #2313 b3: the session-scoped allowance
                                        // constructed above, shared with the
                                        // summarizer.
                                        run_allowance: run_allowance.as_deref(),
                                        verify_outcomes:
                                            newt_core::agentic::verify_outcomes_requested(),
                                        round_cap_hit: Some(&mut turn_round_cap_hit),
                                        smart_harness: turn_smart_harness.as_deref(),
                                        rewrites_history: turn_rewrites_history,
                                        url: &inf_url,
                                        model: &inf_model,
                                        kind: inf_kind,
                                        api_key: inf_key.as_deref(),
                                        messages: &messages,
                                        task: &task,
                                        workspace,
                                        // Preserve root read routing; only a distinct operator cwd
                                        // changes the default for commands in this turn.
                                        default_command_cwd: (session_cwd
                                            != std::path::Path::new(workspace))
                                        .then_some(session_cwd.as_path()),
                                        worktree_session: Some(&worktree_session),
                                        color,
                                        // Step 25.4 (#568): `[tui].markdown` ∧
                                        // `/markdown` override ∧ color.
                                        markdown: markdown_enabled(&cfg, color),
                                        // Step 26.3 (#584): offload oversized tool
                                        // results to the session spill store.
                                        tool_offload: tool_offload_on,
                                        spill_store: Some(
                                            &spill_store as &dyn newt_core::SpillStore,
                                        ),
                                        disclosure: Some(&session_disclosure),
                                        compaction_store: Some(
                                            &compaction_store as &dyn newt_core::SpillStore,
                                        ),
                                        // Step 26.4 (#583): scratchpad state.
                                        scratchpad: scratchpad_on,
                                        scratchpad_store: Some(
                                            &scratchpad_store as &dyn newt_core::ScratchpadStore,
                                        ),
                                        // Step 26.5.5 (#582): the code_search tool's
                                        // searcher — Some only when semantic is on.
                                        code_search: semantic_embedder.as_deref().map(|e| {
                                            newt_core::CodeSearch {
                                                embedder: e,
                                                index: semantic_index.as_ref(),
                                                top_k: semantic_cfg.top_k,
                                                steer: Some(&retrieval_steer),
                                                status: Some(&index_status),
                                            }
                                        }),
                                        // #1285: the exact typed-verdict symbol
                                        // lookup — Some once the model-free index
                                        // is built (first turn), degrading honestly.
                                        where_is: where_is_index.as_ref(),
                                        nav: Some(newt_core::NavToolCtx {
                                            workspace,
                                            where_is: where_is_index.as_ref(),
                                            usage: nav_session.usage.as_ref(),
                                            graph: nav_session.graph.as_ref(),
                                            project: nav_session.project.as_ref(),
                                            files: Some(nav_session.files.as_slice()),
                                            status: Some(&index_status),
                                        }),
                                        // #TEC Pass 1: resolve the tool-exposure
                                        // controller policy from `[tool_exposure]`.
                                        // Default `full` = identity (unchanged
                                        // advertised catalog); `auto`/`minimal`
                                        // size the schema set to the live budget.
                                        exposure: newt_core::ExposureSettings {
                                            // #2938: a system prompt file is the
                                            // whole system message.
                                            pane_intent,
                                            pane_pi_enabled,
                                            verbatim_system: matches!(last_override, Ok(Some(_))),
                                            // `[prompt] components`: `card` off (config load
                                            // checked its tools are hidden).
                                            omit_card: !turn_components.is_on_id("card"),
                                            ..turn_exposure
                                                .clone()
                                                .with_runbook(active_operating_mode, &runbook)
                                                .with_operator_tools(
                                                    workspace,
                                                    &turn_caveats,
                                                    run_allowance.is_none(),
                                                )
                                        },
                                        // Step 26.6a (#585): the experiential store
                                        // for record/recall — Some only when on.
                                        experience_store: experiential_on.then_some(
                                            &experience_store as &dyn newt_core::ExperienceStore,
                                        ),
                                        // Step 26.6b (#586): the plan ledger for
                                        // update_plan — Some only when on.
                                        step_ledger: scheduled_on
                                            .then_some(step_ledger as &dyn newt_core::StepLedger),
                                        // #307: the clamped effective caveats (base ∩
                                        // preset). Identical to `cap.caveats()` when no
                                        // posture is active.
                                        caveats: &turn_caveats,
                                        persona_tools,
                                        cognition,
                                        chat_completions_capability: turn_capabilities
                                            .chat_completions(),
                                        responses_capability: turn_capabilities.responses(),
                                        openai_api: turn_api,
                                        output_allowance: model_tune
                                            .and_then(|t| t.output_allowance),
                                        overflow_retry: model_tune
                                            .and_then(|t| t.overflow_retry)
                                            .unwrap_or_default(),
                                        attempt_ledger: Some(&turn_attempts),
                                        reasoning_replay_scope: turn_capabilities
                                            .reasoning_replay_scope(),
                                        emits_leading_reasoning: turn_capabilities
                                            .emits_leading_reasoning(),
                                        max_tool_rounds: eff_max_tool_rounds,
                                        narration_nudge_cap: eff_narration_nudge_cap,
                                        // #1162: the /nudge dial — env set by the
                                        // /nudge command; off = no action-pressure.
                                        action_nudges: !nudges_off,
                                        prompt_disposition: turn_disposition,
                                        prompt_intake: Some(&prompt_intake),
                                        no_progress: choice.no_progress,
                                        workflow_grace_rounds: eff_workflow_grace_rounds,
                                        tool_output_lines: tool_output_lines(&cfg),
                                        debug: debug_mode(&cfg),
                                        trace: trace_mode(&cfg),
                                        num_ctx: eff_num_ctx,
                                        connect_timeout_secs: connect_timeout_secs(&cfg),
                                        inference_timeout_secs: inference_timeout_secs(&cfg),
                                        mid_loop_trim_threshold: eff_mid_loop_trim,
                                        compaction_trigger_policy: eff_compaction_trigger_policy,
                                        mid_loop_trim_tokens: eff_mid_loop_trim_tokens,
                                        max_ok_input: eff_max_ok_input,
                                        build_check_cmd: build_check_cmd(&cfg),
                                        safe_context: eff_safe_context,
                                        // #2907 P2 3: the resolved card's
                                        // `output_ceiling_tokens` rides the
                                        // SAME per-turn capability decision
                                        // as every other card layer; the
                                        // loop-side seam is complete and
                                        // tested in newt-core.
                                        output_ceiling: turn_capabilities.output_ceiling(),
                                        // The TUI recovers hard context-window 400s by
                                        // parsing the endpoint's real limit and persisting
                                        // it to model-capabilities.json (the probe cache
                                        // stays TUI-side). See issue #223.
                                        recover_cw_400: Some(recover_context_window_400),
                                        note_sink: Some(&mut note_sink),
                                        note_nudge: Some(&mut note_nudge),
                                        // Recall over past conversations (Step 17.5).
                                        recall_source: recall_source
                                            .as_ref()
                                            .map(|source| source as &dyn newt_core::RecallSource),
                                        // The session spill/compaction reader stays
                                        // available in both memory disclosure modes.
                                        memory_source: Some(&memory_source),
                                        // Summarize-don't-discard (Step 18.4, #247).
                                        summarizer: loop_summarizer.as_deref(),
                                        compress_state: Some(&mut compress_state),
                                        tool_events: Some(&mut turn_tool_events),
                                        phantom_reaches: Some(&mut turn_phantom_reaches),
                                        end_reason: Some(&mut turn_end_reason),
                                        // W0 (#1511): the solve contract is a
                                        // headless-lane artifact — the TUI
                                        // session records nothing here.
                                        solve_obs: None,
                                        // #263: present only when prompting is on —
                                        // the loop blocks on the prompt like a long
                                        // tool call; None keeps denials verbatim.
                                        permission_gate: permission_gate
                                            .as_mut()
                                            .map(|g| g as &mut dyn newt_policy::PermissionGate),
                                        // Phase 20: per-round capability evidence +
                                        // the learned estimate calibration.
                                        on_round_usage: Some(&mut on_obs),
                                        estimate_ratio: eff_estimate_ratio,
                                        estimation: cfg
                                            .context
                                            .as_ref()
                                            .map(|c| c.estimation)
                                            .unwrap_or_default(),
                                        summary_input_cap_floor_chars: cfg
                                            .context
                                            .as_ref()
                                            .map(|c| c.summary_input_cap_floor_chars)
                                            .unwrap_or(8_192),
                                        input_ceiling_pct: eff_input_ceiling_pct,
                                        low_budget_pct: cfg
                                            .context
                                            .as_ref()
                                            .map(|c| c.low_budget_pct)
                                            .unwrap_or(15)
                                            .clamp(1, 50),
                                        // #307: the active preset's exec floor — the
                                        // ceiling the --disable-ocap bypass cannot
                                        // cross. None when no posture is active.
                                        exec_floor: exec_floor.as_ref(),
                                        // retry technique: the per-turn write ledger (Some
                                        // only under a `retry` profile). The write tools
                                        // record into it; the post-turn gate reverts from it.
                                        write_ledger: retry_ledger.as_ref(),
                                        attribution: Some(&attribution_ledger),
                                        // Esc-to-interrupt flag, tripped by the watcher.
                                        cancel: Some(&*turn_cancel),
                                        live_output,
                                        // #1640: Rich TUI completed spill renderer for interactive
                                        // completed tool output viewport. Only on Rich TUI + live-spill.
                                        #[cfg(all(feature = "rich-tui", feature = "live-spill"))]
                                        completed_spill_renderer: if surface_is_rich {
                                            // The live renderer when there is one; the bare
                                            // ARCHIVE when there is not. Under the cockpit
                                            // `live_spill` is deliberately None — the presenter
                                            // drops the cursor motion a viewport paints with —
                                            // and that used to take retention down with it, so
                                            // no id was minted and history could not be
                                            // reopened at all. Retention does not need a
                                            // screen.
                                            Some(live_spill
                                                .as_ref()
                                                .map(|spill| {
                                                    spill.clone()
                                                        as std::sync::Arc<dyn newt_core::agentic::CompletedSpillRenderer>
                                                })
                                                .unwrap_or_else(|| {
                                                    completed_spills.clone()
                                                        as std::sync::Arc<dyn newt_core::agentic::CompletedSpillRenderer>
                                                }))
                                        } else {
                                            None
                                        },
                                        #[cfg(not(all(
                                            feature = "rich-tui",
                                            feature = "live-spill"
                                        )))]
                                        completed_spill_renderer: None,
                                        // PR4 (#461): the embedded git tool, now
                                        // always advertised (carries `init` for a
                                        // not-yet-a-repo workspace).
                                        git_tool: session_git_tool
                                            .as_ref()
                                            .map(|g| g as &dyn newt_core::agentic::GitTool),
                                        devops_pane,
                                        herdr_panes: herdr_panes_tool,
                                        herding,
                                        operating_mode_control,
                                        plan_mode_control: Some(
                                            &conversation_mode_states.plan
                                                as &dyn newt_core::agentic::PlanModeControl,
                                        ),
                                        plan_draft_sink: Some(
                                            &turn_plan_draft_sink
                                                as &dyn newt_core::agentic::PlanDraftSink,
                                        ),
                                        // #3772: empty unless the surface
                                        // reads keys mid-turn (the cockpit).
                                        steering: Some(&*steering),
                                        report_sink: Some(&*report_sink),
                                        reader_source: Some(&newt_core::commit_review::HostReaders),
                                    },
                                    active_prompt_context.as_ref(),
                                    prompt_source,
                                    artifact_source,
                                    artifact_sink,
                                    &mut mcp,
                                    fallback.chain.enabled().then_some(&mut handoff),
                                );
                                rt.block_on(cap.fs_bindings.scope(turn))
                            })
                        },
                    );
                    let response = match response {
                        Err(error)
                            if handoff.can_resume()
                                && !turn_cancel.load(std::sync::atomic::Ordering::Relaxed)
                                && !turn_exit.load(std::sync::atomic::Ordering::Relaxed) =>
                        {
                            match fallback.select(
                                error,
                                &choice,
                                &mut sovereign_route_pinned,
                                &newt_core::provider_preset::resolve_presets(),
                                |name| {
                                    fallback_choice(&cfg, name, |b| {
                                        try_adopt_backend_choice(b, None)
                                    })
                                },
                                |line| print_newt(&line, color, verbose),
                            ) {
                                Ok(next) => {
                                    FallbackSession::switch(
                                        &mut fallback_session,
                                        &active_conversation_id,
                                        &mut choice,
                                        next,
                                        fallback.chain.reset_at,
                                    );
                                    publish_backend_route(
                                        &choice,
                                        &mut inf_url,
                                        &mut inf_model,
                                        &mut inf_kind,
                                        &mut inf_key,
                                        &mut inf_context_window,
                                    );
                                    continue 'dispatch;
                                }
                                Err(error) => Err(error),
                            }
                        }
                        other => other,
                    };
                    surface.turn_ended();
                    let elapsed = t0.elapsed();
                    let turn_attempt_totals = turn_attempts
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .totals();
                    if !terminal_owns_turn {
                        erase_line();
                    }
                    // Snapshot again regardless of the response shape. A tool
                    // may have committed before cancellation or a later model
                    // error; preserve that transition as unattributed evidence.
                    let artifact_head_after_turn =
                        git_head_snapshot(session_git_tool.as_ref(), &turn_caveats);
                    // Core's per-call AttributionEpoch reconciles the same
                    // host-confirmed publication counter for embedded and
                    // native Git. It consumes earlier contributors even if a
                    // compound shell call later fails, while retaining the
                    // active model for possible post-commit shell effects.
                    // Later tool calls re-record fresh contributions normally.
                    //
                    // This telemetry drain runs only AFTER the awaited agent
                    // run above; never drain concurrently with its per-call
                    // before/after observations. Do not clear the ledger here:
                    // doing so would erase work after a mid-turn commit. Output
                    // text and external/manual HEAD moves are not this signal.
                    let new_commits = session_git_tool
                        .as_ref()
                        .map_or(0, |t| t.drain_commit_success());
                    if new_commits > 0 && verbose {
                        print_newt(
                            &format!("committed {new_commits} Newt commit(s) this turn"),
                            color,
                            verbose,
                        );
                    }
                    if let (Some(sink), Some(turn)) =
                        (artifact_sink, active_prompt_context.as_ref())
                    {
                        let context = newt_core::agentic::ArtifactReadContext::from_turn(
                            turn,
                            artifact_source,
                        );
                        if let Err(e) = newt_core::agentic::record_observed_head_transition(
                            sink,
                            context,
                            artifact_head_before_turn
                                .as_ref()
                                .and_then(|snapshot| snapshot.head.as_deref()),
                            artifact_head_after_turn
                                .as_ref()
                                .and_then(|snapshot| snapshot.head.as_deref()),
                            artifact_head_after_turn
                                .as_ref()
                                .and_then(|snapshot| snapshot.branch.as_deref()),
                        ) {
                            print_newt(
                                &format!("warning: could not record observed git transition: {e}"),
                                color,
                                verbose,
                            );
                        }
                    }
                    if turn_exit.load(std::sync::atomic::Ordering::Relaxed) {
                        clean_exit = true;
                        break 'session;
                    } else if turn_cancel.load(std::sync::atomic::Ordering::Relaxed) {
                        newt_core::lifecycle::emit(
                            newt_core::lifecycle::LifecycleEvent::TurnCancelled,
                        );
                        // #2010: one note, whatever the press count — the
                        // count was acknowledged at press time through the
                        // spinner label, which is where the operator was
                        // looking. A flag read only here, to relabel this
                        // line, was the "nobody acts on it" the issue named.
                        print_newt("⊘ interrupted — back to you", color, verbose);
                        println!();
                        // #1963: every interrupt checkpoint in the four wire
                        // loops returns `Ok` with whatever it actually
                        // accumulated before noticing `turn_cancel` — real
                        // streamed text the operator already saw on screen,
                        // real merged usage across every completed round —
                        // never an `Err` purely because of cancellation. This
                        // branch used to discard `response` unread; read it
                        // defensively rather than assume Ok (a genuine `Err`
                        // racing the same instant has nothing recoverable).
                        let (cancel_reply, cancel_usage, cancel_hallucinations) =
                            interrupted_turn_record(&response);
                        let pricing = cfg.pricing.clone().unwrap_or_default();
                        persist_incomplete_turn(
                            conversation_store.as_ref(),
                            &active_conversation_id,
                            active_persona.as_ref(),
                            &task,
                            cancel_reply,
                            &turn_tool_events,
                            &turn_phantom_reaches,
                            cancel_usage,
                            turn_attempt_totals,
                            cancel_hallucinations,
                            newt_core::TurnEndReason::Cancelled,
                            elapsed,
                            &inf_model,
                            inf_kind,
                            &inf_url,
                            &pricing,
                            &mut memory,
                            &scratchpad_store,
                            step_ledger,
                            artifact_sink,
                            active_prompt_context.as_ref(),
                            artifact_source,
                            Some(tool_round_limit),
                            &rt,
                            color,
                            verbose,
                        );
                    } else {
                        newt_core::lifecycle::emit(if response.is_ok() {
                            newt_core::lifecycle::LifecycleEvent::TurnCompleted
                        } else {
                            newt_core::lifecycle::LifecycleEvent::TurnFailed { reason: None }
                        });
                        match response {
                            Ok((reply, was_streamed, usage, hallucinations)) => {
                                // Core's report carries the cap status. The TUI
                                // resume hint is display-only: memory, artifacts
                                // and conversation persistence use `reply`.
                                let paused =
                                    paused_at_round_cap(turn_end_reason, turn_round_cap_hit);
                                let display_reply = decorate_round_cap_reply(
                                    &reply,
                                    turn_end_reason,
                                    turn_round_cap_hit,
                                );
                                // Same knob as tool output: `/spill summary`
                                // folds the report, `/spill excerpt` shows it.
                                #[cfg(feature = "live-spill")]
                                let display_reply =
                                    observed_report_folds(surface_is_rich, spill_summary_override)
                                        .then(|| {
                                            fold_observed_report(&display_reply, |report| {
                                                use newt_core::agentic::CompletedSpillRenderer;
                                                completed_spills
                                                    .retain(report)
                                                    .map(|id| completed_spills.recovery_hint(&id))
                                            })
                                        })
                                        .flatten()
                                        .unwrap_or(display_reply);
                                // The owning presenter can reflow a complete
                                // reply. An existing stream keeps its one writer.
                                #[cfg(all(unix, feature = "rich-tui", feature = "live-spill"))]
                                let queued = completed_spills.reply(
                                    &display_reply,
                                    terminal_owns_turn
                                        && !was_streamed
                                        && markdown_enabled(&cfg, color),
                                );
                                #[cfg(not(all(
                                    unix,
                                    feature = "rich-tui",
                                    feature = "live-spill"
                                )))]
                                let queued = false;
                                if was_streamed && paused {
                                    // The model text was emitted incrementally;
                                    // only the deterministic footer remains to be
                                    // rendered. Non-streamed replies render the
                                    // already-decorated value below.
                                    print_newt(round_cap_pause_footer(), color, verbose);
                                } else if !was_streamed && !queued {
                                    // Step 25.4 (#568): the non-stream fallback also
                                    // renders Markdown when it is active.
                                    if markdown_enabled(&cfg, color) {
                                        let cols = crossterm::terminal::size()
                                            .map(|(c, _)| c as usize)
                                            .unwrap_or(80)
                                            .max(20);
                                        print!("{}", newt_core::agentic::REPLY_MARKER);
                                        print!(
                                            "{}",
                                            newt_core::agentic::render_markdown(
                                                &display_reply,
                                                newt_core::agentic::RenderOpts {
                                                    color: true,
                                                    cols: newt_core::agentic::reply_cols(cols),
                                                },
                                            )
                                        );
                                        println!();
                                    } else {
                                        print_newt(&display_reply, color, verbose);
                                    }
                                }
                                // #2424: present the Plan-phase draft exactly
                                // once, whether the model called
                                // `exit_plan_mode` or the turn simply ended.
                                // One code path covers both.
                                // #2424: present the Plan-phase draft exactly
                                // once, whether the model called
                                // `exit_plan_mode` or the turn simply ended.
                                // Only a draft bound to THIS objective is shown.
                                let presented_draft = match plan_objective(
                                    active_prompt_context.as_ref(),
                                )
                                .and_then(|objective| {
                                    conversation_mode_states
                                        .plan_draft
                                        .take_for_presentation(objective)
                                }) {
                                    Some(plan) => {
                                        let cols = crossterm::terminal::size()
                                            .map(|(c, _)| c as usize)
                                            .unwrap_or(80)
                                            .max(20);
                                        print!("{}", newt_core::agentic::REPLY_MARKER);
                                        print!(
                                            "{}",
                                            newt_core::agentic::render_markdown(
                                                &plan.draft.markdown,
                                                newt_core::agentic::RenderOpts {
                                                    color,
                                                    cols: newt_core::agentic::reply_cols(cols),
                                                },
                                            )
                                        );
                                        println!();
                                        if verbose {
                                            print_newt(
                                                &format!(
                                                    "plan draft revision {} ({})",
                                                    plan.draft.revision, plan.id
                                                ),
                                                color,
                                                verbose,
                                            );
                                        }
                                        true
                                    }
                                    None => false,
                                };
                                // #2424: ask for approval exactly once, at
                                // turn end, whether the model called
                                // `exit_plan_mode` or the turn simply ended
                                // while still clamped — one code path covers
                                // both, matching the draft presentation above.
                                // Never runs for an ordinary Act turn that
                                // never touched Plan mode at all.
                                {
                                    use newt_core::agentic::PlanModeControl as _;
                                    let plan_state = &conversation_mode_states.plan;
                                    let exit_requested = plan_state.take_exit_requested();
                                    let set_plan_this_turn = newt_core::fresh_multi_step_plan(
                                        &plan_before,
                                        &newt_core::StepLedger::snapshot(step_ledger),
                                    );
                                    // #3370: while a stopped shepherd run waits on the
                                    // planner, any revision of the open steps is a plan
                                    // the operator has not approved yet.
                                    let mut ledger_now =
                                        newt_core::StepLedger::snapshot(step_ledger);
                                    let submitted_a_plan = turn_tool_events
                                        .iter()
                                        .any(|e| e.tool == "update_plan" && e.ok);
                                    let set_plan_this_turn = set_plan_this_turn
                                        || crate::shepherd_run::resubmitted_while_consulting(
                                            conversation_mode_states.stopped_run().is_some(),
                                            submitted_a_plan,
                                            &ledger_now,
                                        )
                                        // A plan the operator has not answered
                                        // keeps its question, changed or not.
                                        || crate::shepherd_run::pending_plan_awaits_answer(
                                            plan_state.is_plan_mode(),
                                            conversation_mode_states.stopped_run().is_some(),
                                            &ledger_now,
                                        );
                                    let approval_due = plan_approval_due(
                                        turn_disposition,
                                        plan_state.is_plan_mode(),
                                        exit_requested,
                                        presented_draft,
                                        set_plan_this_turn,
                                    );
                                    // A resumed proposal may predate verify normalization.
                                    // Persist the same commands the operator will see and dispatch.
                                    if approval_due && ledger_now.prepare_verify_commands() {
                                        newt_core::StepLedger::restore(step_ledger, &ledger_now);
                                    }
                                    let ledger_plan = newt_core::plan_block(step_ledger);
                                    // The operator answers about a plan they can
                                    // see: when a question follows and no draft
                                    // was presented, the ledger's own block is
                                    // shown once here.
                                    if approval_due && !presented_draft {
                                        // A planner may say it re-submitted when
                                        // it did not: say what is being asked about.
                                        if plan_before == ledger_now {
                                            print!("{}", newt_core::agentic::REPLY_MARKER);
                                            println!(
                                                "the plan was not re-submitted this turn; it is unchanged."
                                            );
                                        }
                                        if ledger_plan.is_some() {
                                            let cols = crossterm::terminal::size()
                                                .map(|(c, _)| c as usize)
                                                .unwrap_or(80)
                                                .max(20);
                                            let _ = newt_core::agentic::write_plan_checklist(
                                                &mut std::io::stdout(),
                                                &ledger_now,
                                                cols,
                                                workspace,
                                                color,
                                            );
                                        }
                                    }
                                    if approval_due {
                                        let entry = plan_entry_for_turn(
                                            turn_disposition,
                                            active_operating_mode,
                                        );
                                        ask_plan_approval!(
                                            permission_gate
                                                .as_mut()
                                                .map(|g| g as &mut dyn newt_policy::permissions::PermissionGate),
                                            entry,
                                            &ledger_now,
                                            ledger_plan.as_deref(),
                                            approval_due && !presented_draft && ledger_plan.is_some(),
                                            || {
                                                meet_persona_caveats(
                                                    effective_caveats(&recalled_caveats, turn_posture.as_ref()),
                                                    active_persona.as_ref(),
                                                )
                                            },
                                        );
                                    }
                                }
                                // Profile techniques, post-turn (R2). `retry` supersedes
                                // `verify_gate`: it runs the same gate but *acts* —
                                // reverting each fabricating file to its pre-turn state
                                // (↩), then re-prompting the model to ground the rewrite
                                // up to `max_retries` (↻) before an honest give-up (✗) —
                                // where bare `verify_gate` only warns (⚠).
                                if let Some(ledger) = retry_ledger.as_ref() {
                                    let mode = active_profile
                                        .as_ref()
                                        .map(|p| p.verify_gate_knobs().surface_match)
                                        .unwrap_or_default();
                                    let action = tokio::task::block_in_place(|| {
                                        rt.block_on(retry_revert(workspace, mode, ledger))
                                    });
                                    if let Some(action) = action {
                                        if let (Some(sink), Some(turn)) =
                                            (artifact_sink, active_prompt_context.as_ref())
                                        {
                                            let context =
                                                newt_core::agentic::ArtifactReadContext::from_turn(
                                                    turn,
                                                    artifact_source,
                                                );
                                            for path in &action.reverted {
                                                if let Err(e) =
                                                    newt_core::agentic::record_retry_revert_file(
                                                        sink,
                                                        context,
                                                        &path.to_string_lossy(),
                                                    )
                                                {
                                                    print_newt(
                                                        &format!(
                                                            "warning: could not record retry revert artifact: {e}"
                                                        ),
                                                        color,
                                                        verbose,
                                                    );
                                                }
                                            }
                                        }
                                        let extra = match retry_step(retry_budget) {
                                        RetryStep::Reprompt => {
                                            retry_budget -= 1;
                                            // Queue the grounded corrective turn as the
                                            // next loop iteration's derived input. It
                                            // inherits the operator root captured before
                                            // this turn; it never masquerades as a new
                                            // operator prompt.
                                            if let Some(parent) = active_prompt_context.clone() {
                                                pending_retry = Some(PendingRetry {
                                                    text: action.corrective,
                                                    parent: Box::new(parent),
                                                });
                                                format!(
                                                    "\n↻ retry: re-prompting the model to ground the rewrite ({retry_budget} re-prompt(s) remaining)"
                                                )
                                            } else {
                                                "\n✗ retry: corrective input was not queued because the turn has no prompt receipt"
                                                    .to_string()
                                            }
                                        }
                                        RetryStep::GiveUp => format!(
                                            "\n✗ retry: gave up after {retry_max} re-prompt(s) — file(s) left reverted"
                                        ),
                                    };
                                        let line = format!("↩ {}{extra}", action.banner);
                                        if color {
                                            let _ = execute!(
                                                io::stdout(),
                                                SetForegroundColor(CtColor::Yellow),
                                                Print(format!("{line}\n")),
                                                ResetColor,
                                            );
                                        } else {
                                            println!("{line}");
                                        }
                                    }
                                } else if let Some(p) =
                                    active_profile.as_ref().filter(|p| p.enables("verify_gate"))
                                {
                                    if let Some(warn) = verify_gate_summary(
                                        workspace,
                                        p.verify_gate_knobs().surface_match,
                                    ) {
                                        if color {
                                            let _ = execute!(
                                                io::stdout(),
                                                SetForegroundColor(CtColor::Yellow),
                                                Print(format!("⚠ {warn}\n")),
                                                ResetColor,
                                            );
                                        } else {
                                            println!("⚠ {warn}");
                                        }
                                    }
                                }
                                // Single TurnMetrics used for both memory sync and display.
                                let pricing = cfg.pricing.clone().unwrap_or_default();
                                let metrics = newt_core::TurnMetrics {
                                    elapsed_ms: elapsed.as_millis() as u64,
                                    usage,
                                    attempts: Some(turn_attempt_totals),
                                    cost_usd: pricing.estimate_attempts_cost(
                                        &inf_model,
                                        newt_core::owned_hosts::inference_is_local(
                                            inf_kind == newt_core::BackendKind::Embedded,
                                            Some(&inf_url),
                                        ),
                                        &turn_attempt_totals,
                                    ),
                                    model_id: inf_model.clone(),
                                    endpoint: inf_url.clone(),
                                    hallucinations,
                                    end_reason: turn_end_reason,
                                };
                                // Iteration #2: keep a RoundCap-interrupted
                                // objective linkable for the next bare nudge.
                                interrupted_objective =
                                    paused.then(|| active_prompt_context.clone()).flatten();
                                let memory_task =
                                    active_operator_task(active_prompt_context.as_ref(), &task);
                                tokio::task::block_in_place(|| {
                                    rt.block_on(memory.sync_all_with_active_task(
                                        &task,
                                        &reply,
                                        &metrics,
                                        memory_task,
                                    ));
                                });
                                // 19.4: this conversation now has extractable
                                // content — count it for the close-time gate.
                                turns_this_conversation += 1;
                                // #713: snapshot the live scratchpad <state> so
                                // resume can re-hydrate it (working memory, not
                                // chained). `entries()` is a trait method.
                                let scratchpad_snapshot = {
                                    use newt_core::ScratchpadStore;
                                    scratchpad_store.entries()
                                };
                                // #715: snapshot the live plan ledger so resume
                                // can re-hydrate the <plan> (working memory, not
                                // chained). `snapshot()` is a trait method.
                                let plan_snapshot = {
                                    use newt_core::StepLedger;
                                    step_ledger.snapshot()
                                };
                                // `take_compaction_record` is destructive: bind
                                // it once, retain one digest input, then pass the
                                // owned record to conversation storage. Append
                                // the checkpoint only after that save succeeds.
                                let compaction_record = memory.take_compaction_record();
                                let compaction_artifact_summary = compaction_record.clone();
                                // #1946: DETECTION — surface cross-run thrash to
                                // the OPERATOR and continue. Nothing here blocks,
                                // retries, or rewrites the turn.
                                if let Some(found) =
                                    repeated_failures.observe_turn(&turn_tool_events)
                                {
                                    print_newt(
                                        &newt_core::loop_watch::repeated_failure_notice(&found),
                                        color,
                                        verbose,
                                    );
                                }
                                let conversation_save = save_turn_if_persistent(
                                    conversation_store.as_ref(),
                                    &active_conversation_id,
                                    active_persona.as_ref(),
                                    &task,
                                    &reply,
                                    // 17.6: the turn's recorded tool events plus the
                                    // backend-reported token actuals (None when the
                                    // backend reported nothing — stored as NULL,
                                    // never an estimate).
                                    &turn_tool_events,
                                    // #717: the turn's recorded phantom reaches,
                                    // persisted into the turn's `phantom_reaches`.
                                    &turn_phantom_reaches,
                                    usage,
                                    // 18.5: a compaction summary minted by the
                                    // memory provider during sync_all_with_active_task persists as
                                    // its own turn record so restore can rehydrate
                                    // the prev-summary chain.
                                    compaction_record,
                                    // #713: the live scratchpad <state> snapshot,
                                    // persisted onto the conversation row so resume
                                    // re-hydrates it (working memory, not chained).
                                    &scratchpad_snapshot,
                                    // #715: the live plan-ledger snapshot, persisted
                                    // onto the conversation row so resume re-hydrates
                                    // it (working memory, not chained).
                                    &plan_snapshot,
                                );
                                match conversation_save {
                                    Ok(save_state) => {
                                        if let TurnSaveState::DurableWithAncillaryWarning(error) =
                                            save_state
                                        {
                                            print_newt(
                                                &format!("warning: conversation ancillary save failed: {error}"),
                                                color,
                                                verbose,
                                            );
                                        }
                                        // #1668: the preference pin is deliberately
                                        // NOT written here. A per-turn snapshot of
                                        // the session's posture cannot tell an
                                        // operator choice from ambient state, so the
                                        // pin is written only where an operator
                                        // ACTION is known to have succeeded — drained
                                        // once per loop iteration at the head of the
                                        // loop (`persist_preference_actions`).
                                        // Keep the full displayed report in the outcome
                                        // artifact even when the transcript projects prose.
                                        // Record the outcome only after transcript save.
                                        if let (Some(sink), Some(turn)) =
                                            (artifact_sink, active_prompt_context.as_ref())
                                        {
                                            let context =
                                                newt_core::agentic::ArtifactReadContext::from_turn(
                                                    turn,
                                                    artifact_source,
                                                );
                                            if let Err(e) = newt_core::agentic::record_turn_outcome(
                                                sink,
                                                context,
                                                &reply,
                                                metrics.usage,
                                                metrics.end_reason,
                                                metrics.elapsed_ms,
                                                Some(tool_round_limit),
                                            ) {
                                                print_newt(
                                                    &format!(
                                                        "warning: could not record turn outcome artifact: {e}"
                                                    ),
                                                    color,
                                                    verbose,
                                                );
                                            }
                                        }
                                        if let (Some(summary), Some(sink), Some(turn)) = (
                                            compaction_artifact_summary.as_deref(),
                                            artifact_sink,
                                            active_prompt_context.as_ref(),
                                        ) {
                                            let context =
                                                newt_core::agentic::ArtifactReadContext::from_turn(
                                                    turn,
                                                    artifact_source,
                                                );
                                            if let Err(e) = newt_core::agentic::record_memory_compaction_checkpoint(
                                                sink, context, summary,
                                            ) {
                                                print_newt(
                                                    &format!(
                                                        "warning: could not record compaction checkpoint artifact: {e}"
                                                    ),
                                                    color,
                                                    verbose,
                                                );
                                            }
                                        }
                                    }
                                    Err(e) => print_newt(
                                        &format!("warning: conversation save failed: {e}"),
                                        color,
                                        verbose,
                                    ),
                                }
                                // #1062 auto-capture: if this bound conversation's
                                // turn produced a commit, attribute it to the bound
                                // Plan's next Task so /roadmap eval|drive close it
                                // from git truth — no manual /roadmap task … commit.
                                if let Some(store) = conversation_store.as_ref() {
                                    if let Some(note) = autocapture_commit_after_turn(
                                        store,
                                        &active_roadmap_id,
                                        &active_conversation_id,
                                        artifact_head_after_turn.as_ref(),
                                        head_before_turn.as_deref(),
                                    ) {
                                        print_newt(&note, color, verbose);
                                    }
                                }
                                print_metrics(&metrics, color);
                                if let Some(harness) = &turn_smart_harness {
                                    match harness.head() {
                                        Ok(head) => {
                                            print_newt(&format!("frame: {head}"), color, verbose);
                                        }
                                        Err(error) => {
                                            print_newt(&format!("frame: {error}"), color, verbose);
                                        }
                                    }
                                }
                                // Append to usage log and enforce rotation policy.
                                if let Some(log) = newt_core::Config::user_config_path()
                                    .map(|p| p.with_file_name("usage.jsonl"))
                                {
                                    let policy = cfg.logs.as_ref().cloned().unwrap_or_default();
                                    metrics.append_to_log_with_policy(&log, &policy);
                                }
                                // Turn-level tuning accounting (Phase 20,
                                // docs/design/model-self-tuning.md §3): success
                                // is gated on the turn having produced at least
                                // one quality-gated Accepted observation. The old
                                // `reply.is_empty()` keying was wrong twice over:
                                // every loop failure path returns non-empty
                                // placeholder text, so failed turns ratcheted
                                // confidence via record_success, and the overflow
                                // branch was dead code — overflow is now recorded
                                // at detection by the observation hook, with the
                                // truthful per-round number.
                                if let Some(input_tokens) = usage.map(|u| u.input_tokens) {
                                    if turn_tuning_ratchet_is_trustworthy(
                                        turn_saw_accepted.get(),
                                        input_tokens,
                                        eff_num_ctx,
                                    ) {
                                        let entry = cap_cache.entry(cap_id.clone()).or_default();
                                        let dirty = entry.record_success(input_tokens, &today);
                                        if dirty {
                                            probe::save_cache(&cap_cache);
                                        }
                                    }
                                    // Step 24.6 (#559): refresh the context-budget
                                    // gauge for the next header. Read observation state
                                    // again here: a numbered hard 400 may have replaced
                                    // the full window and cached caps during this turn.
                                    // Then use core's send-budget resolver so the visible
                                    // number includes the same cognition output reserve as
                                    // preflight, compaction, and context_remaining.
                                    let observed = cap_cache.get(&cap_id);
                                    let (gauge_max_ok, gauge_safe) = match context_size_override {
                                        Some(n) => (Some(n), Some(n)),
                                        None => (
                                            observed
                                                .and_then(|entry| entry.max_ok_input)
                                                .or(eff_max_ok_input),
                                            observed
                                                .and_then(|entry| entry.safe_context)
                                                .or(eff_safe_context),
                                        ),
                                    };
                                    let gauge_budget = context_gauge_budget(
                                        inf_kind,
                                        turn_api,
                                        eff_num_ctx,
                                        recovered_context_window.get(),
                                        eff_input_ceiling_pct,
                                        cognition,
                                        model_tune.and_then(|t| t.output_allowance),
                                        turn_capabilities.chat_completions(),
                                        turn_capabilities.reasoning_replay_scope(),
                                        gauge_max_ok,
                                        gauge_safe,
                                    );
                                    if let Some(budget) = gauge_budget {
                                        // #2466: the gauge denominator is only
                                        // a real WINDOW when the server or a
                                        // hard-400 recovery declared one — a
                                        // budget resolved purely from the
                                        // learned ratchet (`gauge_max_ok`/
                                        // `gauge_safe`) is not a window and
                                        // must render as `used/?`.
                                        let window_known = eff_num_ctx.is_some()
                                            || recovered_context_window.get().is_some();
                                        token_gauge =
                                            Some((input_tokens, window_known.then_some(budget)));
                                    }
                                }
                            }
                            Err(e) => {
                                let error = format!("{e:#}");
                                print_newt(&format!("error: {e}"), color, verbose);
                                // #2334: a failed turn did not finish its
                                // objective; keep it resumable, and say how.
                                interrupted_objective = active_prompt_context.clone();
                                if interrupted_objective.is_some() {
                                    let billing = newt_core::provider_preset::billing_refusal(
                                        &newt_core::provider_preset::resolve_presets(),
                                        &inf_url,
                                        &error,
                                    );
                                    print_newt(
                                        &failed_turn_footer(&error, billing.as_ref()),
                                        color,
                                        verbose,
                                    );
                                }
                                // #1963: `turn_tool_events`/`turn_phantom_reaches`
                                // still hold whatever earlier rounds actually did
                                // before this failure — real ledgers, not
                                // re-derived. Usage is NOT recoverable here: unlike
                                // a cancel, a genuine `Err` carries no accumulated-
                                // usage channel back to this caller, so `None`
                                // (stored as NULL) is the honest value — never a
                                // fabricated zero (it would poison the tuner,
                                // #1967).
                                let pricing = cfg.pricing.clone().unwrap_or_default();
                                persist_incomplete_turn(
                                    conversation_store.as_ref(),
                                    &active_conversation_id,
                                    active_persona.as_ref(),
                                    &task,
                                    "",
                                    &turn_tool_events,
                                    &turn_phantom_reaches,
                                    None,
                                    turn_attempt_totals,
                                    0,
                                    newt_core::TurnEndReason::Failed,
                                    elapsed,
                                    &inf_model,
                                    inf_kind,
                                    &inf_url,
                                    &pricing,
                                    &mut memory,
                                    &scratchpad_store,
                                    step_ledger,
                                    artifact_sink,
                                    active_prompt_context.as_ref(),
                                    artifact_source,
                                    Some(tool_round_limit),
                                    &rt,
                                    color,
                                    verbose,
                                );
                            }
                        }
                    }
                    break;
                }
                println!();
            }
            // The doorbell rang while the prompt was empty: no turn was
            // read; go round so the loop head takes the queued task.
            ReadOutcome::Wake => continue,
            ReadOutcome::Interrupted | ReadOutcome::Eof => {
                clean_exit = true;
                break;
            }
            ReadOutcome::EndAndQuit => {
                // vi `:wq` — its turn already ran; end the conversation on the
                // way out so the next launch starts fresh.
                clean_exit = true;
                end_conversation_on_exit = true;
                break;
            }
            ReadOutcome::Fatal(msg) => {
                // Raw mode already disabled by the surface; clean_exit stays
                // false so the broken terminal skips the close-time round-trip.
                eprintln!("{msg}");
                break;
            }
        }
    }

    // #3569: on every exit path, wait for the durable members to finish. The
    // flock holds no process of its own — its `close` asks each member to
    // stop and waits for them (bounded by the host's grace), and the host's
    // `Spawned` drop is the group-kill backstop for any member still live.
    if let Some(flock) = &flock {
        tokio::task::block_in_place(|| rt.block_on(flock.close()));
    }

    // 19.4: close-time extraction on a clean exit only — the EMFILE/panic
    // crash breaks above leave `clean_exit` false (a degraded terminal does
    // not need one more network round-trip). Failure never blocks exit.
    if clean_exit && smart_config.is_none() {
        let close_complete = build_session_summarizer(
            &sum_cfg,
            &cfg,
            &inf_url,
            &inf_model,
            inf_kind,
            &inf_key,
            Some(mem_budget),
            color,
            run_allowance.clone(),
        );
        if let Some(notice) = tokio::task::block_in_place(|| {
            rt.block_on(run_close_extraction(
                extract_on_close,
                ephemeral_session,
                turns_this_conversation,
                &mut memory,
                &close_complete,
            ))
        }) {
            print_newt(&notice, color, verbose);
        }
    }

    // vi `:wq` close-out: mark the active conversation ended so `latest_open`
    // skips it next launch (it stays in `/recall`). Runs after extraction so
    // the summary still reads completed turns. Mark any durable conversation,
    // including a prompt-only failed/cancelled turn, as ended.
    if end_conversation_on_exit {
        if let Some(store) = conversation_store.as_ref() {
            if store.exists(&active_conversation_id).unwrap_or(false) {
                let _ = store.end_conversation(&active_conversation_id, "wq");
            }
        }
    }

    // #1030: release this process's live-owner claim on the way out so the next
    // launch, another newt, or a later /resume can take the conversation. A
    // crash that skips this leaves a stale claim the next claim reclaims.
    //
    // #1669 PR-A: with tabs, this process holds N claims, not one — every open
    // tab's conversation. Releasing only the active one would leave every other
    // tab's conversation claimed until a stale-reclaim, so `/resume` on it from
    // a fresh newt would refuse and start a replacement instead. Release
    // exactly what the tabs hold.
    if let Some(store) = conversation_store.as_ref() {
        let mut tab_ctx = tab_ctx!(store);
        crate::tab_switch::exit_release_all(&mut tab_ctx, &mut tabs);
    }

    surface.save_history();
    Ok(if clean_exit {
        resume_on_exit(conversation_store.as_ref(), active_conversation_id)
    } else {
        None
    })
}

#[cfg(test)]
#[path = "chat_tests/prompt_ingress.rs"]
mod prompt_ingress_tests;

#[cfg(test)]
#[path = "chat_tests/flock_ingress.rs"]
mod flock_ingress_tests;

#[cfg(all(test, feature = "flock"))]
#[path = "chat_tests/flock_ui.rs"]
mod flock_ui_tests;

/// What an interrupted turn persists. A streamed reply was already on screen,
/// so it is saved as shown; an unstreamed one was never rendered, so the turn
/// is saved empty — Esc ends it empty (#2372). Usage stands either way (#1963).
fn interrupted_turn_record(
    response: &anyhow::Result<(String, bool, Option<newt_core::TokenUsage>, u32)>,
) -> (&str, Option<newt_core::TokenUsage>, u32) {
    match response {
        Ok((reply, true, usage, hallucinations)) => (reply.as_str(), *usage, *hallucinations),
        Ok((_, false, usage, hallucinations)) => ("", *usage, *hallucinations),
        Err(_) => ("", None, 0),
    }
}

/// #1963 regression: a turn that is cancelled or errors must still leave a
/// `turns` row, a `turn_outcome` artifact, and (when recoverable) real
/// usage — before this, only a genuine `Ok` completion ever reached
/// [`save_turn_if_persistent`], so a 79-minute, ~280-round interrupted run
/// left no trace for resume context or forensics to find.
#[cfg(test)]
#[path = "chat_tests/incomplete_turn_persistence.rs"]
mod incomplete_turn_persistence_tests;

#[cfg(test)]
#[path = "chat_tests/memory_retrieval.rs"]
mod memory_retrieval_tests;

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 23:42 EST | Date: 2026-12-27
