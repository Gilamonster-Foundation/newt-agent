//! Resolve the active model's limits again on each fallback attempt.
use super::*;

pub(super) struct AttemptLimits<'cfg> {
    pub(super) model_tune: Option<&'cfg newt_core::config::ModelTuning>,
    pub(super) tool_round_limit: newt_core::tenacity::ToolRoundLimit,
    pub(super) workflow_grace_rounds: usize,
    pub(super) nudges_off: bool,
    pub(super) narration_nudge_cap: usize,
    pub(super) mid_loop_trim: usize,
    pub(super) mid_loop_trim_tokens: Option<usize>,
    pub(super) compaction_trigger_policy: newt_core::CompactionTriggerPolicy,
    pub(super) input_ceiling_pct: u32,
    pub(super) estimate_ratio: Option<f32>,
    pub(super) window: crate::context_window::ContextWindow,
}

impl Backend<'_> {
    pub(super) fn resolve_limits<'cfg>(
        &mut self,
        env: &'cfg Environment<'_>,
        ui: &Surface<'_>,
        context: &mut Context,
        memory: &mut SessionMemory,
    ) -> AttemptLimits<'cfg> {
        // The active route may have changed since the previous turn
        // (`/model`, `/backend`, a persona switch — all of which
        // update `choice` + `inf_model` before `continue`ing). Re-derive
        // the canonical capability identity here, at the head of the
        // inference path, so every empirical lookup, observation, and
        // rebudget below keys the CURRENT serving principal — never the
        // previous model's evidence, and never poisoning a sibling
        // instance that happens to share a model name.
        let new_cap_id = session_cap_id(
            self.choice.route_serving(),
            &self.choice.name,
            &self.inf_model,
        );
        context.token_gauge = gauge_for_cap_switch(context.token_gauge, &self.cap_id, &new_cap_id);
        self.cap_id = new_cap_id;

        // Per-model tuning: explicit config overrides global defaults.
        let model_tune = env.cfg.find_model_tuning(&self.inf_model);
        let configured_max_tool_rounds = model_tune
            .and_then(|t| t.max_tool_rounds)
            .unwrap_or_else(|| max_tool_rounds(&env.cfg));
        // #1965: one derivation, carried whole. `eff_max_tool_rounds`
        // is the number the loop enforces; `tool_round_limit` is the
        // same value with its provenance, stamped into the turn's
        // durable outcome so an escalation is recoverable later.
        newt_core::tenacity::set_configured_tool_rounds(Some(configured_max_tool_rounds));
        let tool_round_limit = effective_tool_round_limit(
            configured_max_tool_rounds,
            newt_core::tenacity::cli_tenacity(),
            newt_core::tenacity::session_tool_rounds(),
        );
        let eff_max_tool_rounds = tool_round_limit.rounds;
        let eff_workflow_grace_rounds = model_tune
            .and_then(|t| t.workflow_grace_rounds)
            .unwrap_or_else(|| workflow_grace_rounds(&env.cfg));
        // #1162: the operator's live nudge dial (/nudge off|on).
        let nudges_off = std::env::var("NEWT_NUDGE").is_ok_and(|v| v.eq_ignore_ascii_case("off"));
        let eff_narration_nudge_cap = model_tune
            .and_then(|t| t.narration_nudge_cap)
            .unwrap_or_else(|| narration_nudge_cap(&env.cfg));
        let eff_mid_loop_trim = model_tune
            .and_then(|t| t.mid_loop_trim_threshold)
            .unwrap_or_else(|| mid_loop_trim_threshold(&env.cfg))
            .min(eff_max_tool_rounds.saturating_sub(3));
        // Token-based trim trigger (issue #223): per-model override, else
        // the global `[tui].mid_loop_trim_tokens`. None OR zero disables
        // (the zero-is-noop contract, F3).
        let eff_mid_loop_trim_tokens = effective_mid_loop_trim_tokens(
            model_tune.and_then(|t| t.mid_loop_trim_tokens),
            env.cfg.tui.as_ref().and_then(|t| t.mid_loop_trim_tokens),
        );
        let eff_compaction_trigger_policy = compaction_trigger_policy(&env.cfg);
        let eff_input_ceiling_pct = crate::context_window::input_ceiling_pct(&env.cfg);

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
        if let Some(notice) = self
            .window_discovery
            .update(&mut self.choice, &mut self.inf_context_window)
        {
            print_newt(&notice, ui.color, ui.verbose);
        }
        let (context_window, eff_estimate_ratio) = {
            let entry = self.cap_cache.entry(self.cap_id.clone()).or_default();
            // #1199: the server-declared window from session-start
            // adopt (`inf_context_window`) is authoritative and
            // cache-independent. Only fall back to the cache-side
            // probe (`ensure_context_window`) when adopt got NONE —
            // e.g. an authed gateway adopt couldn't reach — so a
            // stale cached None can never starve a discovered
            // window. The cache still holds the LEARNED facts
            // (max_ok_input, estimate_ratio).
            let updated = self.inf_kind != newt_core::BackendKind::Openai
                && self.inf_context_window.is_none()
                && self.ctx_window_probed.insert(self.cap_id.clone())
                && probe::ensure_context_window(
                    entry,
                    &self.inf_url,
                    &self.inf_model,
                    !real_context_discovery(&env.cfg, &self.inf_model),
                    self.inf_kind,
                    self.inf_key.as_deref(),
                );
            let facts = crate::context_window::facts_for(
                &env.cfg,
                self.inf_kind,
                &self.inf_model,
                self.inf_context_window,
                entry,
                &self.community_tunings,
                self.recovered_context_windows.get(&self.cap_id).copied(),
                context.context_size_override,
            );
            let ratio = entry.estimate_ratio;
            if updated {
                probe::save_cache(&self.cap_cache);
            }
            (crate::context_window::resolve(facts), ratio)
        };
        let eff_context_window = context_window.full_window;
        let eff_safe_context = context_window.safe_context;

        context.last_exposure_budget = eff_safe_context.map(|s| s as usize);

        // Memory providers keep their history but follow the
        // currently selected model's budget. Rebinding every turn
        // covers `/model`, `/backend`, and persona-driven routes,
        // including switches that retain conversation context.
        let active_memory_budget = probe::resolve_memory_budget(
            memory.mem_cfg.context_tokens,
            eff_context_window,
            self.cap_cache.get(&self.cap_id),
        );
        memory.manager.set_context_tokens(active_memory_budget);
        // A SESSION-INHERITING summarizer must follow the switch too —
        // otherwise the history provider says "backend B, smaller
        // window" while the embedded summarizer still targets backend A
        // (the split-brain #1647 left open). Rebuild it from the CURRENT
        // route, but only when that route actually changed, and only
        // when it is not pinned. `set_summarizer` builds at most once
        // and only if a Summarizing provider is present.
        if memory.summarizer_follows_route {
            let route = (self.inf_url.clone(), self.inf_model.clone(), self.inf_kind);
            if route != memory.last_summarizer_route {
                memory.manager.set_summarizer(|| {
                    build_session_summarizer(
                        &memory.sum_cfg,
                        &env.cfg,
                        &self.inf_url,
                        &self.inf_model,
                        self.inf_kind,
                        &self.inf_key,
                        Some(active_memory_budget),
                        ui.color,
                        self.run_allowance.clone(),
                    )
                });
                memory.last_summarizer_route = route;
            }
        }

        AttemptLimits {
            model_tune,
            tool_round_limit,
            workflow_grace_rounds: eff_workflow_grace_rounds,
            nudges_off,
            narration_nudge_cap: eff_narration_nudge_cap,
            mid_loop_trim: eff_mid_loop_trim,
            mid_loop_trim_tokens: eff_mid_loop_trim_tokens,
            compaction_trigger_policy: eff_compaction_trigger_policy,
            input_ceiling_pct: eff_input_ceiling_pct,
            estimate_ratio: eff_estimate_ratio,
            window: context_window,
        }
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:06 EST | Date: 2026-12-27
