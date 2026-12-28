//! Release members and tabs, then save history on an orderly shutdown.
use super::*;

impl Session<'_> {
    pub(super) fn finish(&mut self, stop: Exit) -> anyhow::Result<()> {
        // #3569: on every exit path, wait for the durable members to finish. The
        // flock holds no process of its own — its `close` asks each member to
        // stop and waits for them (bounded by the host's grace), and the host's
        // `Spawned` drop is the group-kill backstop for any member still live.
        if let Some(flock) = &self.members.flock {
            tokio::task::block_in_place(|| self.env.rt.block_on(flock.close()));
        }

        // 19.4: close-time extraction on a clean exit only — the EMFILE/panic
        // terminal failures skip extraction (a degraded terminal does
        // not need one more network round-trip). Failure never blocks exit.
        if stop != Exit::TerminalFailure && self.tools.smart_config.is_none() {
            let close_complete = build_session_summarizer(
                &self.memory.sum_cfg,
                &self.env.cfg,
                &self.backend.inf_url,
                &self.backend.inf_model,
                self.backend.inf_kind,
                &self.backend.inf_key,
                Some(self.memory.mem_budget),
                self.ui.color,
                self.backend.run_allowance.clone(),
            );
            if let Some(notice) = tokio::task::block_in_place(|| {
                self.env.rt.block_on(run_close_extraction(
                    self.memory.extract_on_close,
                    self.history.ephemeral_session,
                    self.history.turns_this_conversation,
                    &mut self.memory.manager,
                    &close_complete,
                ))
            }) {
                print_newt(&notice, self.ui.color, self.ui.verbose);
            }
        }

        // vi `:wq` close-out: mark the active conversation ended so `latest_open`
        // skips it next launch (it stays in `/recall`). Runs after extraction so
        // the summary still reads completed turns. Mark any durable conversation,
        // including a prompt-only failed/cancelled turn, as ended.
        if stop == Exit::EndConversation {
            if let Some(store) = self.history.conversation_store.as_ref() {
                if store
                    .exists(&self.history.active_conversation_id)
                    .unwrap_or(false)
                {
                    let _ = store.end_conversation(&self.history.active_conversation_id, "wq");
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
        if let Some(store) = self.history.conversation_store.as_ref() {
            let mut tab_ctx = tab_ctx!(self, store);
            crate::tab_switch::exit_release_all(&mut tab_ctx, &mut self.history.tabs);
        }

        self.ui.surface.save_history();
        Ok(())
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:06 EST | Date: 2026-12-27
