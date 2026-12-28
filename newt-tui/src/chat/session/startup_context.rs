//! Apply persona overrides before choosing the memory budget and summarizer.

use super::*;

impl Launch<'_> {
    pub(in crate::chat) fn persona(
        &self,
        backend: &mut Backend<'_>,
        preferences: &Preferences,
        persona: Option<&str>,
        altitude: Option<newt_core::Altitude>,
    ) -> anyhow::Result<(PersonaStore, Option<Persona>)> {
        let Self {
            cfg,
            color,
            verbose,
            ..
        } = *self;
        // #1021: seed the shipped gila-personal-assistant skill (best-effort — a
        // seeding failure shouldn't block the session; the persona's declared
        // `skills:` binding would just warn as unresolved instead).
        if let Err(e) = ensure_default_skills(cfg) {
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
        warn_on_missing_bound_skills(active_persona.as_ref(), cfg, color, verbose);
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
                &preferences.base_provider,
                &preferences.base_model,
                cfg,
                &mut backend.choice,
                &mut backend.inf_url,
                &mut backend.inf_model,
                &mut backend.inf_kind,
                &mut backend.inf_key,
                &mut backend.inf_context_window,
                color,
                verbose,
            );
            if url_changed && verbose {
                backend.dgx_rx = dgx_probe::DgxTelemetry::try_connect(&backend.inf_url)
                    .map(|d| d.into_sampler(2));
            }
            // A startup persona may have switched the backend/model; re-derive the
            // capability identity so the budget block below keys the resolved route.
            backend.cap_id = session_cap_id(
                backend.choice.route_serving(),
                &backend.choice.name,
                &backend.inf_model,
            );
        }
        // The persona reroute may have changed the route family — re-derive
        // the automatic profile pick from the POST-persona typed family (this
        // closes the long-documented follow-up above).
        repick_active_profile(
            cfg,
            &backend.choice,
            &mut backend.active_profile,
            color,
            verbose,
        );

        // #2313 b3: a whole-run call-count budget, resolved once here (unlike
        // `output_allowance`, which is re-read from `model_tune` every turn) --
        // this must persist and keep draining across every turn of the session,
        // surviving a later `/model` switch, so it is constructed exactly once
        // from the model active at session start. Shared via `Arc` (not the
        // plain borrow `ChatCtx` takes elsewhere) because the summarizer's boxed
        // `'static` closure needs its own owned handle to the same counter, and
        // every `build_session_summarizer` call site below needs the same Arc
        // the turn loop's own `ChatCtx` uses.
        backend.run_allowance = cfg
            .find_model_tuning(&backend.inf_model)
            .and_then(|t| t.run_allowance)
            .map(|calls| {
                std::sync::Arc::new(newt_core::agentic::run_allowance::RunAllowance::new(calls))
            });

        Ok((persona_store, active_persona))
    }

    pub(in crate::chat) fn memory(
        &self,
        backend: &mut Backend<'_>,
        sum_cfg: newt_core::SummarizerConfig,
        smart_enabled: bool,
    ) -> SessionMemory {
        let Self {
            cfg,
            color,
            workspace,
            ..
        } = *self;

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
            let entry = backend.cap_cache.entry(backend.cap_id.clone()).or_default();
            // OpenAI metadata retries run in window_discovery, never synchronously
            // on the input thread. Other backends retain their once-per-session probe.
            let updated = backend.inf_kind != newt_core::BackendKind::Openai
                && backend.ctx_window_probed.insert(backend.cap_id.clone())
                && probe::ensure_context_window(
                    entry,
                    &backend.inf_url,
                    &backend.inf_model,
                    !real_context_discovery(cfg, &backend.inf_model),
                    backend.inf_kind,
                    backend.inf_key.as_deref(),
                );
            let budget = startup_memory_budget(
                cfg,
                backend.inf_kind,
                &backend.inf_model,
                backend.inf_context_window,
                entry,
                &backend.community_tunings,
            );
            if updated {
                probe::save_cache(&backend.cap_cache);
            }
            budget
        };
        let memory = {
            let mut mgr = newt_core::MemoryManager::new();
            // Providers whose blocks land in the frozen system prompt are registered by the
            // one function `newt headless` also calls (#2933).
            add_prompt_providers(
                &mut mgr,
                cfg,
                workspace,
                backend
                    .active_profile
                    .as_ref()
                    .is_some_and(|p| p.enables("knowledge_base")),
                mem_budget,
            );
            // Smart mode selects from retained originals at the frame boundary.
            if smart_enabled {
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
                        cfg,
                        &backend.inf_url,
                        &backend.inf_model,
                        backend.inf_kind,
                        &backend.inf_key,
                        Some(mem_budget),
                        color,
                        backend.run_allowance.clone(),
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
        let last_summarizer_route = (
            backend.inf_url.clone(),
            backend.inf_model.clone(),
            backend.inf_kind,
        );
        // Turn-counted memory nudge (Step 19.3, #248): owned per session, lent to
        // the loop each turn. `[memory] note_nudge_interval` (default 10, 0 = off).
        let note_nudge = newt_core::NoteNudge::new(mem_cfg.note_nudge_interval);
        // Compression anti-thrash state (Step 18.4, #247): owned per session,
        // lent to the loop each turn (same pattern as `note_nudge`). Two
        // consecutive <10% reclaims disable auto-compression until restart.
        let compress_state = newt_core::CompressState::new();
        let extract_on_close = mem_cfg.extract_notes_on_close;
        SessionMemory {
            manager: memory,
            mem_cfg,
            mem_budget,
            summarizer_follows_route,
            last_summarizer_route,
            sum_cfg,
            note_nudge,
            compress_state,
            extract_on_close,
        }
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:06 EST | Date: 2026-12-27
