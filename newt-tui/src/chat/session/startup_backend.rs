//! Select the initial route and record the preference baseline before applying a persona.

use super::*;

impl Launch<'_> {
    pub(in crate::chat) fn backend<'b>(
        &self,
        prewarm: Option<crate::Prewarm>,
        sovereign_route_pinned: &'b mut dyn FnMut() -> bool,
    ) -> anyhow::Result<(Backend<'b>, Preferences, newt_core::SummarizerConfig)> {
        let Self {
            cfg,
            color,
            verbose,
            ..
        } = *self;

        // Capability cache: loaded once per session, written back after each turn
        // that updates tuning state (context window discovery, success/overflow).
        let cap_cache = probe::load_cache();
        // Shareable, model-keyed declarations are resolved against the ACTIVE
        // model each turn. This matters for multiplexing gateways where `/model`
        // changes the window without changing the endpoint.
        let community_tunings = newt_core::tuning::load_community_tunings();
        // Negative cache for /api/show (Phase 20,
        // docs/design/model-self-tuning.md §3): models whose context-window
        // fetch has been ATTEMPTED this session — successful or not. Without it,
        // an endpoint that reports no context length was re-queried every single
        // turn (`ensure_context_window` only early-outs on success).
        let ctx_window_probed: std::collections::HashSet<probe::CapKey> =
            std::collections::HashSet::new();

        // The OPERATOR's backend baseline: what a `/persona clear` (or a switch to a
        // persona that declares no backend) reverts to — the operator's own latest
        // explicit choice, NOT the last persona's route. Seeded from startup
        // (`--backend` / loadout / sticky), then updated below whenever an operator
        // backend command (`/backends` / `/model` / `/backend`) runs — a persona's own
        // routing never touches it (review P1#2). `None` ⇒ the configured default.
        let base_provider = std::env::var("NEWT_PROVIDER").ok();
        let base_model = std::env::var("NEWT_DGX_MODEL").ok();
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
        let pending_preference_actions = newt_core::PreferenceActions::default();
        // P2#4 visibility: warn ONCE if cognition is set on a backend that ignores it
        // (Responses-only) so the dial isn't silently dropped.
        let cognition_scope_noted = false;
        // #3645: DevOps hold notes already printed this session, so a tool a
        // turn holds is told about once, not on every turn. Cleared where the
        // session's other say-once flags reset.
        let runbook_hold_notes = std::collections::BTreeSet::new();

        // Resolve the inference backend and permission caveats once at session
        // start.  Both are re-read after each slash command (config.toml on disk).
        // The typed selection contract can REFUSE (an explicit
        // $NEWT_PROVIDER/default_backend naming something unknown, unroutable,
        // or a provider) — at startup that is a hard error, never a silent run
        // of some other backend.
        let fallback_session: Option<FallbackSession> = None;
        let parked_fallbacks = std::collections::HashMap::new();
        sovereign_route_pinned();
        let mut choice = accept_backend_choice(cfg).map_err(|e| anyhow::anyhow!(e))?;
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
        let (inf_url, inf_model) = (
            choice.url.clone(),
            choice.active_model.clone().unwrap_or_default(),
        );
        // The canonical capability identity for the ACTIVE serving principal — the
        // single key for every empirical-capability lookup/observation below
        // (multiplexer → model, instance → backend; see `probe::cap_key`). Recomputed
        // in lockstep with the route after every switch funnel (`refresh_backend` /
        // `apply_persona_backend`), so two vLLM instances serving the same model name
        // never share (or poison) each other's tuning evidence.
        let cap_id = session_cap_id(choice.route_serving(), &choice.name, &inf_model);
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
        let recovered_context_windows = std::collections::HashMap::<probe::CapKey, u32>::new();

        // Resolve + validate the active profile against config, now that the model is
        // known. Precedence: --profile (explicit) > --bundle > a bundle inferred from
        // the model (`applies_to`) > none. An unknown bundle/profile — or a profile
        // naming an unknown technique / unmet presupposition — is a hard error; a
        // selector that silently did nothing would be a false claim. Held for the loop
        // to apply.
        let active_profile = {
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
        let dgx_rx = if verbose {
            dgx_probe::DgxTelemetry::try_connect(&inf_url).map(|d| d.into_sampler(2))
        } else {
            None
        };
        let inf_kind = choice.kind;
        let inf_key = choice.api_key.clone();
        // Step 24.10 (#559): dedicated summarizer config (`~/.newt/summarizer.toml`).
        // Absent/malformed → defaults that reuse the session backend, so behavior is
        // unchanged unless the user opts the summarizer onto its own backend.
        let sum_cfg = newt_core::SummarizerConfig::resolve().unwrap_or_else(|e| {
        tracing::warn!(error = %e, "failed to load ~/.newt/summarizer.toml — using defaults (reuse session backend)");
        newt_core::SummarizerConfig::default()
    });
        apply_openai_api_env(choice.api);
        let active_operating_mode = OperatingMode::Chat;
        // Model-selected working style while the human leaves `/mode auto`
        // active. Bound to the requesting conversation and never authority.
        let conversation_mode_states = ConversationModeStates::default();

        Ok((
            Backend {
                choice,
                cap_id,
                cap_cache,
                community_tunings,
                ctx_window_probed,
                recovered_context_windows,
                window_discovery,
                active_profile,
                dgx_rx,
                inf_url,
                inf_model,
                inf_context_window,
                inf_kind,
                inf_key,
                fallback_session,
                parked_fallbacks,
                sovereign_route_pinned,
                run_allowance: None,
            },
            Preferences {
                base_provider,
                base_model,
                preference_baseline,
                pending_preference_actions,
                cognition_scope_noted,
                runbook_hold_notes,
                active_operating_mode,
                mode_before_plan: OperatingMode::Chat,
                conversation_mode_states,
            },
            sum_cfg,
        ))
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:06 EST | Date: 2026-12-27
