//! Per-attempt presentation and recording. Owners remain live until the turn
//! is committed or the next backend is selected.
use super::*;

impl Backend<'_> {
    /// A turn keeps the original fallback chain even if an attempt changes
    /// the active backend. Resolve the conversation pin only when needed.
    pub(super) fn turn_fallback<'cfg>(
        &self,
        cfg: &'cfg newt_core::ResolvedConfig,
        smart: bool,
        preferences: &Preferences,
        history: &History,
    ) -> TurnFallback<'cfg> {
        let primary = self
            .fallback_session
            .as_ref()
            .map_or(self.choice.name.as_str(), |s| s.primary.name.as_str());
        let primary = self
            .choice
            .declared
            .then(|| cfg.backends().find(|b| b.backend.name == primary))
            .flatten();
        TurnFallback::new(primary, &self.choice.name, smart, || {
            conversation_route_pinned(
                preferences.base_provider.as_deref(),
                preferences.base_model.as_deref(),
                history.conversation_store.as_ref(),
                &history.active_conversation_id,
            )
        })
    }
}

#[derive(Default)]
pub(super) struct Recording {
    pub(super) tool_events: Vec<newt_core::ToolEvent>,
    pub(super) phantom_reaches: Vec<newt_core::PhantomReach>,
    pub(super) end_reason: Option<newt_core::TurnEndReason>,
    pub(super) round_cap_hit: bool,
}

pub(super) struct Observations {
    pub(super) today: String,
    pub(super) saw_accepted: std::cell::Cell<bool>,
    pub(super) recovered_context_window: std::cell::Cell<Option<u32>>,
}

impl Observations {
    // Per-round observation hook (Phase 20,
    // docs/design/model-self-tuning.md §2.2): evidence is
    // applied to the capability cache and saved AT THE MOMENT
    // OF OBSERVATION, so an accepted prompt survives a turn
    // that later bails, errors, or hits the round cap — the
    // motivating failure discarded a backend-accepted
    // 8,734-token prompt because the only write-back lived in
    // the Ok-arm epilogue below. `saw_accepted` is a Cell
    // so the epilogue can read it without contending with the
    // closure's captures. Keep hard-400 discovery separate
    // from the ordinary session probe: only the former may
    // tighten an explicit per-turn window in the gauge.
    pub(super) fn observer<'a>(
        &'a self,
        cap_cache: &'a mut probe::CapabilityCache,
        cap_id: &'a probe::CapKey,
        recovered: &'a mut HashMap<probe::CapKey, u32>,
        window: &'a mut Option<u32>,
        input_ceiling_pct: u32,
    ) -> impl FnMut(newt_core::RoundObservation) + 'a {
        move |obs| {
            if matches!(obs, newt_core::RoundObservation::Accepted { .. }) {
                self.saw_accepted.set(true);
            }
            // Inner block: the `entry` borrow must end before
            // `save_cache` takes its shared borrow of the map.
            let (dirty, persisted_hard_window) = {
                let entry = cap_cache.entry(cap_id.clone()).or_default();
                let dirty = probe::apply_observation_with_input_ceiling_pct(
                    entry,
                    &obs,
                    &self.today,
                    input_ceiling_pct,
                );
                (dirty, entry.hard_context_window)
            };
            if matches!(obs, newt_core::RoundObservation::ContextWindow400 { .. }) {
                let hard_window = persisted_hard_window
                    .expect("a numbered context-window observation persists its cap");
                recovered.insert(cap_id.clone(), hard_window);
                *window = Some(hard_window);
                self.recovered_context_window.set(Some(hard_window));
            };
            if dirty {
                probe::save_cache(cap_cache);
            }
        }
    }

    pub(super) fn new() -> Self {
        Self {
            today: chrono::Local::now().format("%Y-%m-%d").to_string(),
            saw_accepted: std::cell::Cell::new(false),
            recovered_context_window: std::cell::Cell::new(None),
        }
    }
}

/// Choose the read and write adapters once. Both artifact directions use
/// the same conversation fence through dispatch, retry and the final save.
pub(super) struct Sources<'a> {
    pub(super) recall: Option<newt_core::StoreRecallSource<'a>>,
    pub(super) notes: Option<newt_core::NoteStore>,
    transcript: Transcript<'a>,
}

enum Transcript<'a> {
    Durable {
        prompt: newt_core::agentic::StorePromptSource<'a>,
        artifacts: newt_core::agentic::StoreArtifactStore<'a>,
    },
    Ephemeral {
        prompt: newt_core::agentic::SessionPromptSource<'a>,
        artifacts: Option<&'a newt_core::agentic::SessionArtifactStore>,
    },
}

impl<'a> Sources<'a> {
    pub(super) fn for_turn(
        store: Option<&'a newt_core::ConversationStore>,
        conversation: &'a str,
        stores: &'a Stores<'_>,
        env: &Environment<'_>,
    ) -> Self {
        // No cross-session recall for ephemeral chats. Prompt replay stays
        // available from the session receipts in either mode.
        let recall = store.map(|store| newt_core::StoreRecallSource::new(store, conversation));
        let transcript = match store {
            Some(store) => Transcript::Durable {
                prompt: newt_core::agentic::StorePromptSource::new(store, conversation),
                artifacts: newt_core::agentic::StoreArtifactStore::new(store, conversation),
            },
            None => Transcript::Ephemeral {
                prompt: stores.ephemeral_prompt_store.source(conversation),
                artifacts: stores.ephemeral_artifact_store.as_ref(),
            },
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
        let memory_disclosure_index = env
            .cfg
            .memory
            .as_ref()
            .map(|m| m.disclosure == newt_core::MemoryDisclosure::Index)
            .unwrap_or(false);
        let mem_fetch_notes = if memory_disclosure_index {
            use newt_core::MemoryProvider as _;
            let mut ns = newt_core::NoteStore::default_path();
            let _ = env.rt.block_on(ns.initialize(&newt_core::SessionContext {
                workspace: env.workspace.to_string(),
                session_id: conversation.to_owned(),
            }));
            Some(ns)
        } else {
            None
        };

        Self {
            recall,
            notes: mem_fetch_notes,
            transcript,
        }
    }

    pub(super) fn prompt(&self) -> &dyn newt_core::agentic::PromptSource {
        match &self.transcript {
            Transcript::Durable { prompt, .. } => prompt,
            Transcript::Ephemeral { prompt, .. } => prompt,
        }
    }

    pub(super) fn artifacts(&self) -> Artifacts<'_> {
        match &self.transcript {
            Transcript::Durable { artifacts, .. } => Artifacts::from_store(artifacts),
            Transcript::Ephemeral { artifacts, .. } => {
                artifacts.map(Artifacts::from_store).unwrap_or_default()
            }
        }
    }
}

impl<'a> Artifacts<'a> {
    fn from_store<T>(store: &'a T) -> Self
    where
        T: newt_core::agentic::ArtifactSource + newt_core::agentic::PromptArtifactSink,
    {
        Self {
            source: Some(store),
            sink: Some(store),
        }
    }
}

pub(super) struct Spill {
    #[cfg(feature = "live-spill")]
    pub(super) live: Option<Arc<crate::live_spill::LiveSpillRenderer>>,
    pub(super) mouse_tier: bool,
}

impl Surface<'_> {
    pub(super) fn turn_spill(&self, env: &Environment<'_>, stores: &Stores<'_>) -> Spill {
        // #1235: publish the universal tool spill-view height for
        // this turn (process-wide knob, output_budget precedent).
        // #1640: on the LEAN surface the committed excerpt is the
        // whole record (no viewport to recover hidden lines), so
        // `committed_spill_lines` forces it unbounded there; only the
        // RICH surface collapses + offers the interactive viewport.
        let configured_spill_lines = effective_spill_lines(
            spill_lines(&env.cfg),
            newt_core::config::session_spill_lines(),
        );
        // Review fix (#1663): the forced value applies to the
        // COMMITTED record only. The LIVE in-progress viewport keeps
        // the configured height on every surface — reusing the
        // forced 0 for the live gate below silently killed the lean
        // live viewport (#1235), which this PR must not change.
        let committed_view = committed_spill_lines(self.surface_is_rich, configured_spill_lines);
        newt_core::set_spill_lines(committed_view);
        // Time markers are for a transcript a human SCROLLS. A
        // piped or headless run is bytes something else will diff,
        // and a wall clock there makes that comparison unstable —
        // so the cadence is the operator's setting on the
        // interactive surface and hard 0 everywhere else. Same
        // shape, and the same argument, as `set_spill_summary`
        // below.
        newt_core::set_time_marker_secs(if self.surface_is_rich {
            crate::time_marker_secs(&env.cfg)
        } else {
            0
        });
        // Under the cockpit the live viewport is not constructed:
        // it paints with cursor motion the presenter drops by design
        // The action history owns live feedback for claimed
        // calls. Others keep the tool spinner (#1727).
        #[cfg(feature = "live-spill")]
        let live_spill = (configured_spill_lines > 0
            && live_spill_capable(self.terminal_owns_turn))
        .then_some(())
        .and_then(|()| {
            // #1410: `stdout` now returns the `Arc` itself —
            // registration with the line arbiter needs
            // `Arc<dyn Ephemeral>`, so the constructor owns the
            // wrapping rather than leaving it to each caller.
            crate::live_spill::LiveSpillRenderer::stdout(
                configured_spill_lines,
                self.color,
                stores.completed_spills.clone(),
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
        let summary_recoverable = self.surface_is_rich && live_spill.is_some();
        #[cfg(not(all(feature = "rich-tui", feature = "live-spill")))]
        let summary_recoverable = false;
        newt_core::set_spill_summary(crate::effective_spill_summary(
            summary_recoverable,
            stores.spill_summary_override,
        ));
        // #1303: the mouse tier is `mouse_capable()` (both TTYs +
        // TERM + platform/feature) AND the `[tui] mouse_viewport`
        // opt-in — a strict superset of the keyboard tier, read here
        // mirroring `spill_lines(&cfg)`. Always false on the lean /
        // non-interactive / opted-out path (Clause A / E).
        #[cfg(feature = "live-spill")]
        let mouse_tier = mouse_capable(mouse_viewport(&env.cfg));
        #[cfg(not(feature = "live-spill"))]
        let mouse_tier = false;

        Spill {
            #[cfg(feature = "live-spill")]
            live: live_spill,
            mouse_tier,
        }
    }
}

/// Runtime bindings for one request. Keep the owner of the disclosure
/// guard outside the dispatch method so post-turn work has the same filter.
pub(super) struct Routed {
    pub(super) response: ModelResponse,
    pub(super) smart_harness: Option<Arc<newt_core::agentic::smart_harness::SmartHarness>>,
    pub(super) _disclosure_guard: newt_core::ocap::ScopedSessionDisclosure,
    pub(super) _session_disclosure: newt_core::ocap::DisclosureFilter,
}

pub(super) type TurnGate<'a> = PromptPermissionGate<
    'a,
    fn(
        &newt_core::tty::PromptWindow,
        &newt_core::interaction_surface::SurfaceInteraction,
    ) -> PromptChoice,
>;

pub(super) struct Request<'a, 'gate> {
    pub(super) turn: &'a Turn,
    pub(super) prompt: &'a PreparedPrompt,
    pub(super) limits: &'a AttemptLimits<'a>,
    pub(super) turn_api: newt_core::OpenAiApi,
    pub(super) turn_capabilities: &'a newt_core::model_card::CapabilityDecision,
    pub(super) cognition: Option<newt_core::role_profile::Cognition>,
    pub(super) observations: &'a Observations,
    pub(super) recording: &'a mut Recording,
    pub(super) turn_attempts: &'a std::sync::Mutex<newt_core::attempts::AttemptLedger>,
    pub(super) handoff: Option<&'a mut FailedRound>,
    pub(super) turn_cancel: &'a Arc<std::sync::atomic::AtomicBool>,
    pub(super) turn_secrets: &'a mut newt_core::ocap::DisclosureFilter,
    pub(super) interruptible: bool,
    pub(super) spill: &'a Spill,
    pub(super) permission_gate: Option<&'a mut TurnGate<'gate>>,
    pub(super) exec_floor: Option<&'a newt_policy::caveats::Scope<String>>,
    pub(super) retry_ledger: Option<&'a std::cell::RefCell<newt_core::verify_gate::WriteLedger>>,
    pub(super) recall_source: Option<&'a dyn newt_core::RecallSource>,
    pub(super) memory_source: &'a dyn newt_core::MemorySource,
    pub(super) prompt_source: Option<&'a dyn newt_core::agentic::PromptSource>,
    pub(super) artifacts: Artifacts<'a>,
    pub(super) summarizer: Option<&'a newt_core::SummarizeFn>,
    pub(super) persona_tools: Option<&'a [String]>,
    pub(super) runbook: &'a newt_core::config::RunbookConfig,
}

#[derive(Clone, Copy, Default)]
pub(super) struct Artifacts<'a> {
    pub(super) source: Option<&'a dyn newt_core::agentic::ArtifactSource>,
    pub(super) sink: Option<&'a dyn newt_core::agentic::PromptArtifactSink>,
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:06 EST | Date: 2026-12-27
