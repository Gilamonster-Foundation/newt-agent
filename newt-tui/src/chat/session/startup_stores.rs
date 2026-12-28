//! Create session-local stores and schedule index warmup.

use super::*;

impl Launch<'_> {
    pub(in crate::chat) fn stores<'s>(
        &self,
        ephemeral_session: bool,
        active_conversation_id: &str,
        step_ledger: &'s newt_core::SessionStepLedger,
        spill_summary_override: Option<bool>,
        #[cfg(feature = "live-spill")] completed_spills: Arc<
            crate::completed_spill::CompletedSpillArchive,
        >,
    ) -> anyhow::Result<(Stores<'s>, Indexes)> {
        let Self {
            cfg, workspace, rt, ..
        } = *self;
        // #1528 B3: mint ONE per-session nonce (16 CSPRNG bytes) at session start and
        // bind BOTH content-addressed stores to it. The spill handle is the BLAKE3 CID of
        // a session-scoped record, so the nonce seals the equality-leak (identical
        // plaintext addresses differently across sessions). Provenance (ToolOutput vs
        // CompactionSpan) separates the two stores' address spaces, so one nonce is safe
        // for both. `getrandom` is the OS CSPRNG already used for MCP tokens.
        let session_spill_nonce: [u8; 16] = {
            let mut nonce = [0u8; 16];
            getrandom::getrandom(&mut nonce).map_err(|e| {
                anyhow::anyhow!("failed to read OS randomness for spill nonce: {e}")
            })?;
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
        let context_recorder = crate::context_browser::Recorder::default();
        // Ephemeral sessions still need durable-within-the-process prompt
        // provenance. This is the receipt minting authority and exact-text source
        // for the session; it never opens SQLite. Reads are bound to the current
        // conversation id, so `/new` cannot recover an earlier task's prompts.
        let ephemeral_prompt_store = newt_core::agentic::SessionPromptStore::default();
        // Ephemeral prompt artifacts have the same append/read semantics as their
        // persistent SQLite peers, but remain process-local. The store is rebound
        // whenever the active conversation rotates so artifacts cannot cross a
        // `/new` or persona-created task boundary.
        let ephemeral_artifact_store =
            session_artifact_store(ephemeral_session, active_conversation_id)?;
        // Step 26.4 (#583): session-scoped scratchpad <state> store. Session-lived;
        // cleared on /new so a fresh task never inherits stale state.
        let scratchpad_store = newt_core::SessionScratchpadStore::default();
        // Step 26.5.4 (#582): session-scoped semantic index (embedding RAG). Built
        // lazily on the first semantic-active turn; cleared (re-indexed) on /new.
        // `semantic_indexed` records that indexing was ATTEMPTED (not that it found
        // chunks) so a total embed failure (e.g. the model isn't pulled) doesn't
        // re-walk + re-embed the repo every turn — reset on /new to re-index.
        let semantic_index = std::sync::Arc::new(newt_core::SessionSemanticIndex::default());
        let semantic_indexed = false;
        // Iteration #4 (bug/steering-regressions): corpus embedding runs in the
        // background; the turn NEVER waits on it (see spawn_semantic_indexing).
        let semantic_warmup: Option<SemanticIndexWarmup> = None;
        // #1387 Phase 1: session pin/exclude + lightweight index status + last
        // `/search` result (for preview/model/pin). Cleared on `/new`.
        let retrieval_steer = newt_core::RetrievalSteer::default();
        let index_status = newt_core::IndexStatus::default();
        let last_search: Option<newt_core::RetrievalResult> = None;
        let nav_session = newt_core::NavigatorSession::default();
        // #1285: the model-free `where_is` symbol index, built once per session on
        // the first turn (reset on /new). Independent of the embedder — structural
        // extraction needs no model, so the exact typed-verdict lookup rides every
        // session as the navigation floor.
        let where_is_index: Option<newt_core::WhereIsIndex> = None;
        // Warm the model-free repository navigator in parallel with the remaining
        // session startup. The first consumer joins this handle; a failed task
        // leaves the existing synchronous ensure path as the honest fallback.
        let nav_warmup = spawn_nav_warmup(
            rt,
            workspace,
            cfg,
            &index_status,
            newt_core::config::context_index_enabled(cfg),
        );
        // Step 26.6a (#585): session-scoped experiential ledger. Unlike the others it
        // SURVIVES /new (cross-task reuse within the session) — see the /new handler.
        let experience_store = newt_core::SessionExperienceStore::default();
        Ok((
            Stores {
                context_recorder,
                spill_store,
                compaction_store,
                ephemeral_prompt_store,
                ephemeral_artifact_store,
                scratchpad_store,
                spill_summary_override,
                #[cfg(feature = "live-spill")]
                completed_spills,
                experience_store,
                step_ledger,
            },
            Indexes {
                semantic_index,
                semantic_indexed,
                semantic_warmup,
                retrieval_steer,
                index_status,
                last_search,
                nav_session,
                where_is_index,
                nav_warmup,
            },
        ))
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:06 EST | Date: 2026-12-27
