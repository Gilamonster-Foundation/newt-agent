//! Resolve the next queued request or ask the surface for one line.
use super::*;

/// Why a prompt that arrived over the dock may not run now, checked when it is
/// about to run: a stop, a disable or a revocation after it was queued counts.
fn dock_refusal(
    sender: &newt_core::DockSender,
    sharing: bool,
    root: Option<&std::path::Path>,
) -> Option<&'static str> {
    use newt_core::dock_registry::{exposure_disabled, may_inject};
    if sender.share && !sharing {
        return Some("this session is no longer shared");
    }
    let permitted = root.is_some_and(|root| match sender.agent_fp.as_deref() {
        Some(agent_fp) => may_inject(root, agent_fp),
        None => !exposure_disabled(root),
    });
    (!permitted).then_some("its sender may no longer send prompts here")
}

impl Session<'_> {
    /// The next attach-surface prompt that may still run, refusing on the way
    /// every one whose dock sender lost its authority since queuing it.
    fn take_remote_prompt(&self) -> Option<newt_core::InjectedPrompt> {
        let store = self.history.conversation_store.as_ref()?;
        #[cfg(feature = "mesh")]
        let sharing = self.shares_active_session();
        #[cfg(not(feature = "mesh"))]
        let sharing = false;
        loop {
            let prompt = store
                .take_injected_prompt(&self.history.active_conversation_id)
                .ok()
                .flatten()?;
            let refusal = prompt.dock.as_ref().and_then(|sender| {
                dock_refusal(
                    sender,
                    sharing,
                    newt_core::Config::user_config_dir().as_deref(),
                )
            });
            let Some(why) = refusal else {
                return Some(prompt);
            };
            // Already off the queue, so a failure here only loses the label.
            store.reject_injected_prompt(&prompt).ok();
            print_newt(
                &format!("[remote] prompt refused: {why}"),
                self.ui.color,
                self.ui.verbose,
            );
        }
    }

    pub(super) fn read_prompt(&mut self) -> anyhow::Result<(ReadOutcome, ModelInputOrigin)> {
        let request = if let Some(retry) = self.plans.pending_retry.take() {
            // retry technique (2b): run the queued corrective re-prompt as this
            // turn's input instead of reading from the user. The budget was already
            // decremented when it was queued.
            (
                ReadOutcome::Line(retry.text),
                ModelInputOrigin::HarnessRetry {
                    parent: retry.parent,
                },
            )
        } else if let Some(queued) = self.plans.pending_plan_turn.take() {
            // #2424: run the turn the approval hook queued — the operator's
            // own "discuss" answer, or the harness-authored implementation
            // turn after approval — instead of reading from the operator. A
            // fresh turn: reset the re-prompt budget, matching the
            // web-inject and normal-turn branches below.
            self.plans.retry_budget = self.plans.retry_max;
            queued.into_input()
        } else if let Some(injected) = self
            .history
            .pending_clarification
            .is_none()
            .then(|| {
                // A3/W6: a prompt injected from an ATTACH surface (newt-web) runs
                // as this turn's input. take_remote_prompt is a bounded,
                // NON-BLOCKING store poll — it returns None instantly on an empty
                // inbox, so this never stalls the REPL. A BUSY/store error is
                // swallowed (`.ok()`) so a transient db lock can NEVER kill the
                // session; we simply fall through to the blocking read. Skipped
                // while a clarification is pending so an injection can't orphan
                // the bounded handoff (the row stays queued until it is answered).
                self.take_remote_prompt()
            })
            .flatten()
        {
            // A fresh turn: reset the re-prompt budget (as the read path does).
            self.plans.retry_budget = self.plans.retry_max;
            // Phase 1b (req 3): a web/dock inject is NOT operator keystrokes.
            // Surface its provenance so the operator can see a remote prompt
            // arrived rather than mistake it for something they typed — it still
            // runs as D2 (this session stays the sole writer). Printed through
            // the same line path as every other newt notice, between turns.
            let preview: String = injected.body.chars().take(60).collect();
            let preview = crate::transcript_pager::escaped_line(&preview);
            let ellipsis = if injected.body.chars().count() > 60 {
                "…"
            } else {
                ""
            };
            print_newt(
                &format!("[remote] incoming prompt → \"{preview}{ellipsis}\""),
                self.ui.color,
                self.ui.verbose,
            );
            (
                ReadOutcome::Line(injected.body),
                ModelInputOrigin::WebInjected {
                    inbox_id: injected.id,
                },
            )
        } else if let Some(flock) = self
            .history
            .pending_clarification
            .is_none()
            .then(|| {
                // 12b: a verified flock task runs as this turn's input, one at
                // a time, only here at the loop head: busy work is never
                // interrupted and the rest stay queued. Rows that fail their
                // own evidence are refused (and said so) on the way.
                let degraded = crate::tab_switch::degraded_turn_refusal(
                    self.history.tabs.active().pin_degraded.as_ref(),
                )
                .is_some();
                // #3503: no server lists the configured model.
                // #3674: under an undecided plan the task could only read.
                let hold = degraded
                    || self.backend.choice.unserved.is_some()
                    || self
                        .preferences
                        .conversation_mode_states
                        .plan
                        .is_undecided();
                self.history.conversation_store.as_ref().map(|s| {
                    self.members
                        .flock_gate
                        .poll(s, &self.history.active_conversation_id, hold)
                })
            })
            .flatten()
            .and_then(|next| {
                for why in &next.rejected {
                    print_newt(
                        &format!("[flock] task refused: {why}"),
                        self.ui.color,
                        self.ui.verbose,
                    );
                }
                next.task
            })
        {
            self.plans.retry_budget = self.plans.retry_max;
            print_newt(
                &crate::flock_intake::provenance_line(&flock),
                self.ui.color,
                self.ui.verbose,
            );
            (
                ReadOutcome::Line(flock.task.body.clone()),
                ModelInputOrigin::FlockTask {
                    task: Box::new(flock),
                },
            )
        } else {
            // A fresh user turn: reset the re-prompt budget for it.
            self.plans.retry_budget = self.plans.retry_max;
            // Build the prompt FRESH for this turn so the rich default's
            // timestamp is current; the surface floats it at the bottom while
            // idle and it stays in scrollback (the per-turn log marker) on
            // submit — no region, no cursor games. The EMFILE probe and the
            // panic guard now live inside the surface (returned as `Fatal`).
            // Show the session cwd (its name) in the prompt — `cd` moves it.
            let cwd_display = self.env.session_cwd.to_string_lossy();
            // Refresh the rich status header's model @ endpoint each turn (#527)
            // so a mid-session `/model` switch is reflected (no-op for lean).
            // #1671: the session NAME rides the same refresh, so the footer
            // always says which conversation this is — the current title
            // (re-read each turn: /rename and /resume both change it), the
            // short id while untitled, or "ephemeral" with no persistence.
            let session_label = if self.history.ephemeral_session {
                "ephemeral".to_string()
            } else {
                self.history
                    .conversation_store
                    .as_ref()
                    .and_then(|store| {
                        store
                            .title(&self.history.active_conversation_id)
                            .ok()
                            .flatten()
                    })
                    .filter(|title| !title.trim().is_empty())
                    .unwrap_or_else(|| {
                        format!(
                            "session #{}",
                            short_conversation_id(&self.history.active_conversation_id)
                        )
                    })
            };
            let view = crate::session_view::SessionView::new(
                &self.backend.inf_model,
                &self.backend.inf_url,
                self.context.token_gauge,
                session_label,
            );
            let prompt = prompt_str(&cwd_display, self.ui.is_vi, &view.model, self.ui.footer_on);
            self.ui.surface.set_runtime_context(view);
            // #2932: the tool profile rides the same refresh, from the same
            // resolved config the turn will read its catalog from.
            self.ui.surface.set_tool_policy(
                self.permissions
                    .session_caveats
                    .label(self.env.cfg.tool_exposure().status_label()),
            );
            self.ui.surface.set_background_jobs(
                self.indexes
                    .nav_warmup
                    .as_ref()
                    .map(|warmup| warmup.job.clone())
                    .into_iter()
                    .chain(
                        self.tools
                            .devops
                            .as_ref()
                            .and_then(|panes| panes.watch_job()),
                    )
                    .chain(self.permissions.approve.watch_job())
                    .collect(),
            );
            // #1669 PR-B: project the live tabs for the bar, once per loop head
            // beside the runtime context. Labels are computed FRESH from the
            // store here rather than stored on the tab, so a `/rename` shows up
            // on the next prompt and a title can never go stale in the bar.
            #[cfg(feature = "rich-tui")]
            self.ui
                .surface
                .set_tabs(match self.history.conversation_store.as_ref() {
                    Some(store) => self
                        .history
                        .tabs
                        .tabs()
                        .iter()
                        .enumerate()
                        .map(|(i, t)| crate::tab_bar::TabCell {
                            number: i + 1,
                            label: tab_label(store, t.conversation_id()),
                            active: i == self.history.tabs.active_index(),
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
            let origin = self.history.pending_clarification.as_ref().map_or(
                ModelInputOrigin::Operator,
                |pending| ModelInputOrigin::OperatorContinuation {
                    parent: pending.parent.clone(),
                },
            );
            newt_core::lifecycle::emit(floor_event(
                &self.preferences.conversation_mode_states.plan,
            ));
            // #2524 item 7: while a clarification is pending, the very next
            // read IS the operator's answer to it — route through the
            // composed surface method so RichTUI can draw it inside modal
            // chrome instead of scrollback. Every other surface's default
            // reproduces today's print-then-read exactly (see
            // `InputSurface::present_clarification`'s doc).
            let asked = self
                .history
                .pending_clarification
                .as_ref()
                .and_then(|pending| pending.intake.next_clarification());
            let outcome = match asked {
                Some(asked) => self.ui.surface.present_clarification(
                    &asked.text,
                    &asked.options,
                    &prompt,
                    self.ui.color,
                    self.ui.verbose,
                )?,
                None => self.ui.surface.read_line(&prompt)?,
            };
            (outcome, origin)
        };

        Ok(request)
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:06 EST | Date: 2026-12-27

#[cfg(test)]
mod tests {
    use super::dock_refusal;
    use newt_core::dock_registry::{
        agent_fingerprint_of_pubkey, approve_dock_with_identity, revoke_dock_with_identity,
        set_exposure_disabled, DockScope,
    };
    use newt_core::DockSender;

    /// Review of #3928: a queued dock prompt ran after the share stopped, after
    /// `/dock disable` and after its sender was revoked.
    #[test]
    fn a_queued_dock_prompt_needs_its_authority_when_it_runs() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let (config, identity) = (root.join("config.toml"), root.join("identity.pem"));
        newt_identity::load_or_generate(&identity).unwrap();
        let key = [7u8; 32];
        let agent_fp = agent_fingerprint_of_pubkey(&key);
        let hex = newt_core::ocap_policy::hex_encode(&key);
        let approve = |scope| {
            approve_dock_with_identity(&config, &identity, &agent_fp, "peer", &hex, scope, "tx")
                .unwrap();
        };
        let sender = |share| DockSender {
            share,
            agent_fp: Some(agent_fp.clone()),
        };
        let refused = |share, sharing| dock_refusal(&sender(share), sharing, Some(root)).is_some();

        assert!(refused(true, true), "never approved");
        approve(DockScope::MirrorInject);
        assert!(!refused(true, true));
        assert!(refused(true, false), "the share stopped");
        assert!(
            !refused(false, false),
            "the machine responder needs no share"
        );
        assert!(dock_refusal(&sender(false), false, None).is_some());

        approve(DockScope::Mirror);
        assert!(refused(true, true), "narrowed to read only");
        approve(DockScope::MirrorInject);
        set_exposure_disabled(root, true).unwrap();
        assert!(refused(true, true) && refused(false, false), "disabled");
        set_exposure_disabled(root, false).unwrap();
        revoke_dock_with_identity(&config, &identity, &agent_fp).unwrap();
        assert!(refused(true, true) && refused(false, false), "revoked");
    }
}
