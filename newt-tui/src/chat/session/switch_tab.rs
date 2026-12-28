//! A tab switch borrows many distinct fields at once. Keep the tab set
//! and store available while the switch context borrows its own fields.
macro_rules! tab_ctx {
    ($session:ident, $store:expr) => {
        crate::tab_switch::TabSwitchCtx {
            store: $store,
            persona_store: &$session.context.persona_store,
            workspace: $session.env.workspace,
            memory: &mut $session.memory.manager,
            system: &mut $session.context.system,
            active_persona: &mut $session.context.active_persona,
            active_conversation_id: &mut $session.history.active_conversation_id,
            compress_state: &mut $session.memory.compress_state,
            scratchpad: &$session.stores.scratchpad_store,
            step_ledger: $session.stores.step_ledger,
            active_prompt_context: &mut $session.history.active_prompt_context,
            mode_states: &$session.preferences.conversation_mode_states,
            baseline: &$session.preferences.preference_baseline,
            pending: &mut $session.preferences.pending_preference_actions,
            base_provider: &mut $session.preferences.base_provider,
            base_model: &mut $session.preferences.base_model,
            cfg: &$session.env.cfg,
            choice: &mut $session.backend.choice,
            inf_url: &mut $session.backend.inf_url,
            inf_model: &mut $session.backend.inf_model,
            inf_kind: &mut $session.backend.inf_kind,
            inf_key: &mut $session.backend.inf_key,
            inf_context_window: &mut $session.backend.inf_context_window,
            turns_this_conversation: &mut $session.history.turns_this_conversation,
            last_resume_listing: &mut $session.history.last_resume_listing,
            active_roadmap_id: &mut $session.history.active_roadmap_id,
            interrupted_objective: &mut $session.history.interrupted_objective,
            input_stash: &mut $session.history.tab_input_stash,
            color: $session.ui.color,
            verbose: $session.ui.verbose,
            report_sink: Some(&*$session.context.report_sink),
        }
    };
}

macro_rules! apply_tab {
    ($session:ident, $action:expr, $store:expr) => {{
        let mut tab_ctx = tab_ctx!($session, $store);
        let outcome =
            crate::tab_switch::handle_tab_action($action, &mut tab_ctx, &mut $session.history.tabs);
        // Same re-probe discipline as every other backend switch: a tab
        // whose pin repoints the endpoint must repoint DGX telemetry too,
        // or verbose `hw:` lines report the box the other tab was on.
        if outcome.url_changed && $session.ui.verbose {
            $session.backend.dgx_rx =
                dgx_probe::DgxTelemetry::try_connect(&$session.backend.inf_url)
                    .map(|d| d.into_sampler(2));
        }
        outcome
    }};
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:06 EST | Date: 2026-12-27
