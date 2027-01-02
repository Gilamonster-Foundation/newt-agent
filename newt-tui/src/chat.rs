use super::*;
#[cfg(feature = "rich-tui")]
use crate::session_worker::PanelMode;
use newt_core::agentic::{chat_complete_routed, FailedRound};

mod navigation_execution;
mod session;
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
    /// #3370: every member step landed and the main session has a follow-up.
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
/// The plan to keep once its question ended, when that differs from the one
/// asked about: without the list after a yes, and after anything else with the
/// list and no request to drop it, so it is next asked about as it stands.
fn plan_after_question(
    asked: &newt_core::PlanSnapshot,
    effects: &PlanApprovalEffects,
) -> Option<newt_core::PlanSnapshot> {
    if effects.file_limit_lifted {
        without_file_limit(asked).map(|(plan, _)| plan)
    } else {
        (asked.lift_target_paths && !effects.abandoned).then(|| newt_core::PlanSnapshot {
            lift_target_paths: false,
            ..asked.clone()
        })
    }
}

/// What approving a plan in this session gives up. The question says it first.
struct ApprovalCaution {
    text: String,
    lifts_file_limit: bool,
    /// What the turn that implements the plan is told.
    handoff: String,
}

/// A plan with its file list removed, and the block that seeds the turn that
/// implements it. `None` when it has no list.
fn without_file_limit(
    plan: &newt_core::PlanSnapshot,
) -> Option<(newt_core::PlanSnapshot, Option<String>)> {
    plan.target_paths.as_ref()?;
    let plan = newt_core::PlanSnapshot {
        target_paths: None,
        lift_target_paths: false,
        ..plan.clone()
    };
    let ledger = newt_core::agentic::SessionStepLedger::default();
    newt_core::StepLedger::restore(&ledger, &plan);
    let block = newt_core::plan_block(&ledger);
    Some((plan, block))
}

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
    /// The operator approved work in this session without the plan's file
    /// list. The loop drops it from the saved plan.
    file_limit_lifted: bool,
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
    /// #3674: the question ended and nothing follows from it: declined,
    /// cancelled, unanswered, or closed before it could be asked. A plan sent
    /// back to the planner, or about to be asked again, is still moving.
    fn undecided(&self) -> bool {
        !self.approved && !self.abandoned && self.queued.is_none() && self.shepherding.is_none()
    }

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

/// What the session announces when the human has the floor: plain waiting, or
/// blocked on a plan nobody decided (#3674).
fn floor_event(plan: &PlanModeState) -> newt_core::lifecycle::LifecycleEvent {
    if plan.is_undecided() {
        newt_core::lifecycle::LifecycleEvent::AwaitingDecision
    } else {
        newt_core::lifecycle::LifecycleEvent::Waiting
    }
}

/// Ask the planner to correct the checkout or checks once. Repeated failure
/// leaves the original plan pending for the operator.
fn unresolved_member_plan(
    states: &ConversationModeStates,
    parent: Option<&newt_core::TurnPromptContext>,
    why: &str,
) -> PlanApprovalEffects {
    use newt_core::agentic::PlanModeControl as _;
    if let Err(error) = states.plan.set_plan_mode(true) {
        return PlanApprovalEffects {
            notice: format!("No members started. {why} Plan mode failed. {error}"),
            ..Default::default()
        };
    }
    let stopped = states.stopped_run().unwrap_or_default();
    let first = !stopped.corrected;
    states.set_stopped_run(Some(crate::shepherd_run::Stopped {
        corrected: true,
        ..stopped
    }));
    let mut effects = PlanApprovalEffects {
        notice: format!("No members started. {why}"),
        ..Default::default()
    };
    if !first {
        effects
            .notice
            .push_str(" Use /plan to see the plan, or /plan clear to drop it.");
    }
    if first {
        effects.queued = parent.map(|parent| PendingPlanTurn {
            parent: Box::new(parent.clone()),
            text: format!("Correct the plan with update_plan before resubmitting it. {why}"),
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
    /// The planner itself asked to drop the list.
    lift_proposed: bool,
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
    let states = request.states;
    let (effects, start) =
        decide_plan_approval(gate, request, route, prepare_checkout, acting_caveats);
    // #3674: every way the question can end passes here.
    states.plan.set_undecided(effects.undecided());
    (effects, start)
}

/// [`finish_plan_approval`] before its outcome is recorded.
fn decide_plan_approval(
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
        lift_proposed,
        mut auto_approve,
        mut shepherd,
    } = request;
    // The planner had its one turn to correct a refused plan, so a person
    // decides instead of reading the same refusal again (#4067).
    let mut prepared = None;
    let mut blocked = None;
    if matches!(route, PlanApprovalRoute::Flock(_)) {
        match prepare_checkout() {
            Ok(checkout) => prepared = Some(checkout),
            Err(why)
                if gate.is_some()
                    && states
                        .stopped_run()
                        .is_some_and(|stopped| stopped.corrected) =>
            {
                blocked = Some(why);
            }
            Err(why) => return (unresolved_member_plan(states, parent, &why), None),
        }
    }
    let here = blocked.is_some() || matches!(route, PlanApprovalRoute::ThisSession);
    // Only advice that can work here: on, when it is off and would take this
    // plan; the seats, when shepherding would take it and could not start.
    let keep_limit = if lift_proposed || blocked.is_some() {
        ""
    } else if shepherd.hint {
        " To keep the limit, use /flock shepherd on."
    } else if shepherd.at == newt_core::config::AtApproval::Shepherd {
        " To keep the limit, set up the flock with /settings shepherd-coder and \
         /settings shepherd-reviewer."
    } else {
        ""
    };
    // The commit that holds landed steps is not in this checkout, and
    // approving here lets go of the run that knows it.
    let landed = here
        .then(|| states.stopped_run().and_then(|stopped| stopped.tip))
        .flatten()
        .map(|tip| format!("Steps the flock finished are in commit {tip}, not in this checkout."));
    let mut caution = landed.as_ref().map(|landed| ApprovalCaution {
        text: format!("{landed} Approving here doesn't bring them in."),
        lifts_file_limit: false,
        handoff: landed.clone(),
    });
    if let Some(why) = &blocked {
        shepherd.at = newt_core::config::AtApproval::Implement;
        auto_approve = false;
        let landed_text = caution
            .as_ref()
            .map_or_else(String::new, |landed| format!(" {}", landed.text));
        // The next plan gets a correction turn of its own.
        if let Some(stopped) = states.stopped_run() {
            states.set_stopped_run(Some(crate::shepherd_run::Stopped {
                corrected: false,
                ..stopped
            }));
        }
        caution = Some(ApprovalCaution {
            text: format!(
                "The flock still can't start: {why}{}{landed_text}",
                if file_limited {
                    ""
                } else {
                    " Approving works in this session instead."
                }
            ),
            lifts_file_limit: false,
            handoff: format!(
                "The flock could not start, and the operator approved the work in this session.{}",
                landed
                    .as_ref()
                    .map_or_else(String::new, |landed| format!(" {landed}"))
            ),
        });
    }
    let flock = match route {
        PlanApprovalRoute::Flock(seated) if blocked.is_none() => {
            prepared.map(|checkout| (seated, checkout))
        }
        // Only members can be held to a file list (#3834). A person may still
        // choose to work without it (#4060); nothing else may.
        _ if here && file_limited && gate.is_some() => {
            shepherd.at = newt_core::config::AtApproval::Implement;
            auto_approve = false;
            let asked = if lift_proposed {
                "The planner asks to remove this plan's limit on which files may change."
            } else {
                "This plan limits which files may change. This session can't enforce that; \
                 only a flock can."
            };
            let landed_text = caution
                .as_ref()
                .map_or_else(String::new, |landed| format!(" {}", landed.text));
            let lifted = "The operator lifted this plan's limit on which files may change.";
            caution = Some(ApprovalCaution {
                text: format!(
                    "{asked} Approving works here without the limit.{keep_limit}{landed_text}"
                ),
                lifts_file_limit: true,
                handoff: landed
                    .as_ref()
                    .map_or_else(|| lifted.to_owned(), |landed| format!("{lifted} {landed}")),
            });
            None
        }
        _ if here && file_limited => {
            use newt_core::agentic::PlanModeControl as _;
            let notice = match states.plan.set_plan_mode(true) {
                Ok(()) => format!(
                    "This plan limits which files may change, and only a flock can enforce \
                     that.{keep_limit} To work without this plan, use /mode dev. No work started."
                ),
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
        PlanApprovalRoute::ThisSession | PlanApprovalRoute::Flock(_) => {
            shepherd.at = newt_core::config::AtApproval::Implement;
            None
        }
        #[cfg(feature = "rich-tui")]
        PlanApprovalRoute::KeepPlanning => return (PlanApprovalEffects::default(), None),
    };
    let brief = flock
        .as_ref()
        .and_then(|(_, checkout)| checkout.scoped_review());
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
        brief.as_ref(),
        caution.as_ref(),
    );
    effects.file_limit_lifted =
        effects.approved && caution.is_some_and(|caution| caution.lifts_file_limit);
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

/// #4062: the last plan question, kept while its plan may still wait, so that
/// turning shepherding on or off asks it again under the new setting. Holds no
/// authority: prompts later, what members may do is worked out afresh.
#[derive(Clone)]
struct WaitingPlan {
    entry: newt_core::agentic::PlanEntry,
    /// What shepherding was when the question was asked.
    asked_under: newt_core::config::ShepherdSetting,
    conversation: String,
}

impl WaitingPlan {
    /// Whether the change to `now` alters what approving `plan` does.
    fn asks_again(
        &self,
        now: newt_core::config::ShepherdSetting,
        conversation: &str,
        plan: &newt_core::PlanSnapshot,
        states: &ConversationModeStates,
        host: bool,
    ) -> bool {
        use newt_core::agentic::PlanModeControl as _;
        let landed = states
            .stopped_run()
            .is_some_and(|stopped| stopped.tip.is_some());
        let at = |setting| ShepherdAt::for_plan(setting, plan, landed, host).at;
        now != self.asked_under
            && conversation == self.conversation
            // `/mode plan` and an inferred plan turn set no clamp of their
            // own; the undecided question is what shows that plan waits.
            && (states.plan.is_plan_mode() || states.plan.is_undecided())
            && plan
                .steps
                .iter()
                .any(|step| step.status != newt_core::StepStatus::Done)
            && (plan.target_paths.is_some() || at(now) != at(self.asked_under))
    }
}

/// #3370: what the `shepherd` setting adds to one approval question.
#[derive(Debug, Clone, Copy)]
struct ShepherdAt {
    at: newt_core::config::AtApproval,
    /// Shepherding is off, and on it would hand this plan to members: the
    /// question carries [`newt_core::config::shepherding_hint`].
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
    let default_check = default_check.filter(|s| {
        !s.trim().is_empty() && coder.is_none_or(|role| role.runs_gate(PostGate::Acceptance))
    });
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
                (
                    step.verify.as_deref().filter(|s| !s.trim().is_empty()),
                    reports.contains(&member),
                ),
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
    brief: Option<&(newt_core::PlanSnapshot, Vec<usize>)>,
    caution: Option<&ApprovalCaution>,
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
    let lifted;
    let question = if let Some(caution) = caution {
        lifted = format!("{}\n{}", caution.text, question.replace("[Y/n/", "[y/N/"));
        lifted.as_str()
    } else {
        question
    };
    let hinted;
    let question = if shepherd.hint && caution.is_none() {
        hinted = format!("{}\n{question}", newt_core::config::shepherding_hint());
        hinted.as_str()
    } else {
        question
    };
    // The question can cover the transcript. Keep every granted file and
    // every exact command inside the modal as well as in the history.
    let review;
    let question = if let Some((brief, main)) = brief {
        let checks = brief
            .steps
            .iter()
            .enumerate()
            .filter(|(_, step)| step.status != newt_core::StepStatus::Done)
            .map(|(i, step)| {
                // A person approves this, so a step outside the list is named
                // here, never only in the transcript (#3834).
                if main.contains(&i) {
                    return format!(
                        "Step {} · this session does it, not held to those files: {}",
                        i + 1,
                        step.description
                    );
                }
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
    // A blank submission takes the first choice. Where approving gives
    // something up, that is `no`.
    let mut choices = newt_core::agentic::PLAN_APPROVAL_CHOICES.to_vec();
    if caution.is_some() {
        choices.sort_by_key(|choice| choice.id != "no");
    }
    let mut shepherding = None;
    let verdict = if auto_approve {
        PlanVerdict::Approved
    } else {
        match gate {
            // A decision is a selection, not a text box: the same form a
            // permission prompt uses, with `discuss` opening the one
            // free-text follow-up whose words go back to the model.
            Some(gate) => {
                match gate.ask_choice(question, &choices) {
                    HumanQuestionOutcome::Answer(answer)
                        if caution.is_some() && answer.trim().is_empty() =>
                    {
                        PlanVerdict::StayClamped { feedback: None }
                    }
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
                            // A draft or an earlier call may still name the
                            // list, and the plan shows landed steps as done.
                            &match caution {
                                Some(caution) => {
                                    format!("{}\n\n{exit_guidance}", caution.handoff)
                                }
                                None => exit_guidance.to_string(),
                            },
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

/// #3370: every member step landed. Lift the clamp, then queue an acting
/// turn only when the approved run has a follow-up.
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
        let resume = match session.join() {
            Ok(result) => result?,
            Err(panic) => std::panic::resume_unwind(panic),
        };
        // The cockpit has restored the terminal. Leave the command in shell
        // scrollback, outside the transcript and the alternate screen.
        if let Some((id, branch)) = resume {
            let scope = branch
                .map(|name| format!(" on branch {name:?}"))
                .unwrap_or_default();
            println!(
                "To resume from the workspace directory{scope}, run\n  newt --resume {id} code ."
            );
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
) -> anyhow::Result<Option<(String, Option<String>)>> {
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
    let cfg = match crate::migration_notices::read(|report| {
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
    let conversation_store: Option<newt_core::ConversationStore> = if ephemeral_session {
        None
    } else {
        Some(conversation_store_for(workspace, &cfg)?)
    };
    let resume_branch = conversation_store
        .as_ref()
        .and_then(|store| store.workspace_branch())
        .map(str::to_owned);
    // A session always has a conversation id, assigned up front so the
    // per-session plan path (`.scratch/sessions/<id>/plan.md`, issue #220) is
    // stable from the first turn. The durable conversation record adopts this
    // id when the first turn is saved.
    let active_conversation_id: String = newt_core::new_conversation_id();
    let interactive = io::stdin().is_terminal() && io::stdout().is_terminal();

    let launch = session::Launch {
        cfg: &cfg,
        rt: &rt,
        workspace,
        color,
        verbose,
        interactive,
        surface_is_rich,
        terminal_owns_turn,
    };
    let mut sovereign_pin = false;
    let mut sovereign_route_pinned = || {
        sovereign_pin |= newt_core::inference_pin::InferencePolicy::discover_here().is_pinned();
        sovereign_pin
    };

    let (mut backend, mut preferences, sum_cfg) =
        launch.backend(prewarm, &mut sovereign_route_pinned)?;
    let mut access = launch.access(
        generation,
        ephemeral_session,
        &active_conversation_id,
        adoption_request,
    )?;
    // Session working style. This never grants authority; plan/diagnose only
    // narrow the existing prompt-disposition and caveat boundaries.
    let devops: Option<crate::devops::DevOps> = None;
    // #3570: grants for other Herdr panes. In memory only; shepherding off drops them.
    let herdr_panes: Option<crate::herdr_panes::Panes> = None;
    let in_herdr = crate::herdr::in_session();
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
    let spill_summary_override: Option<bool> = None;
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
    let context_manager_override: Option<newt_core::ContextManager> = None;
    // Per-session automatic-compaction trigger override from `/context
    // compaction <policy>`. `None` defers to `[context].compaction_trigger_policy`.
    // Step 26.1 (#588): per-session context-FEATURE overrides from
    // `/context feature <name> on|off`. Each `None` defers to `[context.features]`
    // then the `manager` preset default.
    let context_features_override = newt_core::ContextFeatures::default();
    // Step 24.6 (#559): the latest context-budget gauge `(used, budget)`, set
    // after each turn from the turn's input tokens + the resolved send budget,
    // and shown in the rich header for the NEXT prompt. `None` until known.
    let token_gauge: Option<(u32, Option<u32>)> = None;
    // `/context size <N>` session override (#588): clamps the per-turn send
    // budget (eff_safe_context / eff_max_ok_input) to a user-chosen ceiling so
    // a too-tight auto-sized window can be widened for experimentation without
    // editing config. `None` = use the probed / configured budget.
    let context_size_override: Option<u32> = None;
    // `[tui] allow_bang_escape` (default true): the human's `!` host shell-out.
    // The model can never reach it regardless; this only governs the keyboard.
    let bang_escape_enabled = resolve_tui(&cfg)
        .map(|t| t.allow_bang_escape)
        .unwrap_or(true);

    let authority = launch.announce(
        &backend,
        &mut access.permissions,
        conversation_store.as_ref(),
        ephemeral_session,
        &active_conversation_id,
    );
    let Some((mcp, lifecycle_session)) = launch.connect(
        &mut access,
        surface.as_mut(),
        &active_conversation_id,
        &ask_surface,
        #[cfg(feature = "rich-tui")]
        &open_permission_panel,
    )?
    else {
        #[cfg(all(unix, feature = "rich-tui"))]
        startup(crate::cockpit::session::Signal::Finish(
            crate::cockpit::session::Phase::Cancelled,
        ));
        return Ok(None);
    };
    let session::Access {
        mut permissions,
        workspace_settings,
        worktree_session,
        worker_feedback,
        smart_config,
        smart_startup_caveats,
        adoption_request,
    } = access;
    // Startup grants stay on the terminal: a new conversation has no persisted
    // row to receive web offers yet. A4/W6 applies to subsequent turn decisions
    // once the conversation can be attached to through the durable store.
    if std::env::var("NEWT_WEB_DECISIONS").is_ok() {
        permissions.permission_state.web_store = conversation_store.clone();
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
    let is_vi = resolve_edit_mode() == newt_core::EditMode::Vi;

    // Human `/cd` session working directory — SEPARATE from the
    // OCAP-load-bearing `workspace`. `/cd` moves it (confined below `workspace`),
    // the prompt shows it; it never mutates `workspace` or the process cwd.
    // The last turn's usable context budget, for the preview's tool exposure.
    let last_exposure_budget: Option<usize> = None;
    let session_cwd = workspace_settings
        .profile
        .as_ref()
        .map(|profile| profile.default_cwd.clone())
        .unwrap_or_else(|| std::path::PathBuf::from(workspace));

    let (persona_store, active_persona) =
        launch.persona(&mut backend, &preferences, persona, altitude)?;

    // #2937: session-owned prompt-report capture sink.
    let report_sink = std::sync::Arc::new(newt_core::agentic::request_report::ReportSink::new());
    let mut smart_sessions = smart_sessions::Sessions::new(smart_startup_caveats);

    let mut memory = launch.memory(&mut backend, sum_cfg, smart_config.is_some());
    // Step 26.6b (#586): session-scoped plan ledger for the scheduled view.
    // Task-specific → CLEARED on /new (like the scratchpad).
    let roster = newt_core::agentic::roster::Roster::monotonic();
    let step_owner = std::sync::Arc::new(newt_core::SessionStepLedger::default());
    let step_ledger = step_owner.as_ref();

    let (stores, indexes) = launch.stores(
        ephemeral_session,
        &active_conversation_id,
        step_ledger,
        spill_summary_override,
        #[cfg(feature = "live-spill")]
        completed_spills,
    )?;
    #[cfg(all(unix, feature = "rich-tui"))]
    startup(crate::cockpit::session::Signal::Plan(
        crate::cockpit::session::plan::reader(step_owner.clone())
            .watch(&preferences.conversation_mode_states.plan)
            .with_checks(roster.check_reader()),
    ));
    // #1662: `lifecycle_session` (minted above) replaced
    // `SystemTime::now().as_secs()`, so two Newts launched in the same second —
    // a script, a tab restore, a Herdr layout opening several panes — no longer
    // share one lifecycle identity and answer to each other's events.
    let ctx = newt_core::SessionContext {
        workspace: workspace.to_string(),
        session_id: lifecycle_session.to_string(),
    };
    tokio::task::block_in_place(|| rt.block_on(memory.manager.initialize_all(&ctx)));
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
    let system = rebuild_system_prompt_for(
        workspace,
        &memory.manager,
        active_persona.as_ref(),
        &active_conversation_id,
        &cfg,
        Some(&*report_sink),
    );
    // #2938: the operator's system prompt file as the session last built its
    // prompt from it. A set, reset or edited file rebuilds the prompt on the
    // spot (and refreshes the footer), not at the next `/new`.
    let last_override = crate::try_system_prompt_override();
    // #2933: likewise for `[prompt] components`, which shape the soul.
    let last_components = cfg.prompt_components().unwrap_or_default();
    // `[skills] off` shapes the skill index the same way.
    let skills_off = |cfg: &newt_core::Config| cfg.skills.as_ref().map(|s| s.off.clone());
    let last_skills_off = skills_off(&cfg);

    let mut context = session::Context {
        context_manager_override,
        context_features_override,
        token_gauge,
        context_size_override,
        last_exposure_budget,
        system,
        persona_store,
        active_persona,
        last_override,
        last_components,
        skills_off,
        last_skills_off,
        report_sink,
    };
    // 12b: operator input outranks a queued flock task (see `FlockTurnGate`).
    let flock_gate = crate::flock_intake::FlockTurnGate::default();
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

    let (history, startup_notice) = launch.restore(
        session::Restore {
            context: &mut context,
            preferences: &mut preferences,
            backend: &mut backend,
            memory: &mut memory,
            stores: &stores,
            worktree_session: &worktree_session,
            smart_sessions: &mut smart_sessions,
            lifecycle_session: &lifecycle_session,
        },
        session_start,
        conversation_store,
        active_conversation_id,
        adoption_request,
    )?;

    let plans = session::Plans::new(&backend);
    let members = launch.members(
        surface.as_mut(),
        roster,
        shepherd_host,
        worker_feedback,
        flock_gate,
    );
    let tools = launch.tools(mcp, smart_config, smart_sessions, devops, herdr_panes);
    surface.set_waker(tools.mcp.login_waker());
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

    session::Session {
        ui: session::Surface {
            surface,
            color,
            verbose,
            interactive,
            surface_is_rich,
            terminal_owns_turn,
            in_herdr,
            footer_on,
            is_vi,
            ask_surface: &ask_surface,
            #[cfg(feature = "rich-tui")]
            open_permission_panel: &open_permission_panel,
            #[cfg(all(unix, feature = "rich-tui"))]
            configure_frame: &mut configure_frame,
            #[cfg(all(unix, feature = "rich-tui"))]
            signal: &startup,
            show_resume: &show_resume,
            show_conversation: &show_conversation,
        },
        env: session::Environment {
            rt: rt.clone(),
            workspace,
            cfg,
            session_cwd,
            command_budget,
            shell_dialect,
            worktree_session,
            workspace_settings,
            bang_escape_enabled,
            authority,
        },
        permissions,
        backend,
        preferences,
        tools,
        history,
        context,
        memory,
        stores,
        indexes,
        plans,
        members,
    }
    .run()
    .map(|resume| resume.map(|id| (id, resume_branch)))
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

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 14:08 EST | Date: 2026-12-28
