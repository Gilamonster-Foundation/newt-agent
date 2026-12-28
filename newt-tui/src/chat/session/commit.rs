//! Save the snapshots that describe a completed turn. Record outcome
//! artifacts only after the conversation save succeeds.
use super::*;

pub(super) struct CompletedTurn<'a> {
    pub(super) task: &'a str,
    pub(super) reply: &'a str,
    pub(super) turn_tool_events: &'a [newt_core::ToolEvent],
    pub(super) turn_phantom_reaches: &'a [newt_core::PhantomReach],
    pub(super) active_persona: Option<&'a Persona>,
    pub(super) metrics: &'a newt_core::TurnMetrics,
    pub(super) tool_round_limit: newt_core::tenacity::ToolRoundLimit,
    pub(super) artifact_source: Option<&'a dyn newt_core::agentic::ArtifactSource>,
    pub(super) artifact_sink: Option<&'a dyn newt_core::agentic::PromptArtifactSink>,
}

impl History {
    pub(super) fn commit(
        &self,
        ui: &Surface<'_>,
        stores: &Stores<'_>,
        memory: &mut newt_core::MemoryManager,
        watch: &mut newt_core::loop_watch::RepeatedFailureWatch,
        completed: CompletedTurn<'_>,
    ) {
        let CompletedTurn {
            task,
            reply,
            turn_tool_events,
            turn_phantom_reaches,
            active_persona,
            metrics,
            tool_round_limit,
            artifact_source,
            artifact_sink,
        } = completed;
        let scratchpad_snapshot = {
            use newt_core::ScratchpadStore;
            stores.scratchpad_store.entries()
        };
        // #715: snapshot the live plan ledger so resume
        // can re-hydrate the <plan> (working memory, not
        // chained). `snapshot()` is a trait method.
        let plan_snapshot = {
            use newt_core::StepLedger;
            stores.step_ledger.snapshot()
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
        if let Some(found) = watch.observe_turn(turn_tool_events) {
            print_newt(
                &newt_core::loop_watch::repeated_failure_notice(&found),
                ui.color,
                ui.verbose,
            );
        }
        let conversation_save = save_turn_if_persistent(
            self.conversation_store.as_ref(),
            &self.active_conversation_id,
            active_persona,
            task,
            reply,
            // 17.6: the turn's recorded tool events plus the
            // backend-reported token actuals (None when the
            // backend reported nothing — stored as NULL,
            // never an estimate).
            turn_tool_events,
            // #717: the turn's recorded phantom reaches,
            // persisted into the turn's `phantom_reaches`.
            turn_phantom_reaches,
            metrics.usage,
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
                if let TurnSaveState::DurableWithAncillaryWarning(error) = save_state {
                    print_newt(
                        &format!("warning: conversation ancillary save failed: {error}"),
                        ui.color,
                        ui.verbose,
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
                    (artifact_sink, self.active_prompt_context.as_ref())
                {
                    let context =
                        newt_core::agentic::ArtifactReadContext::from_turn(turn, artifact_source);
                    if let Err(e) = newt_core::agentic::record_turn_outcome(
                        sink,
                        context,
                        reply,
                        metrics.usage,
                        metrics.end_reason,
                        metrics.elapsed_ms,
                        Some(tool_round_limit),
                    ) {
                        print_newt(
                            &format!("warning: could not record turn outcome artifact: {e}"),
                            ui.color,
                            ui.verbose,
                        );
                    }
                }
                if let (Some(summary), Some(sink), Some(turn)) = (
                    compaction_artifact_summary.as_deref(),
                    artifact_sink,
                    self.active_prompt_context.as_ref(),
                ) {
                    let context =
                        newt_core::agentic::ArtifactReadContext::from_turn(turn, artifact_source);
                    if let Err(e) = newt_core::agentic::record_memory_compaction_checkpoint(
                        sink, context, summary,
                    ) {
                        print_newt(
                            &format!(
                                "warning: could not record compaction checkpoint artifact: {e}"
                            ),
                            ui.color,
                            ui.verbose,
                        );
                    }
                }
            }
            Err(e) => print_newt(
                &format!("warning: conversation save failed: {e}"),
                ui.color,
                ui.verbose,
            ),
        }
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:06 EST | Date: 2026-12-27
