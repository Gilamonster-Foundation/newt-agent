//! Compression, retained output and repository navigation.
use super::*;

impl Session<'_> {
    pub(super) fn navigation(&mut self, command: Command<'_>) -> CommandResult {
        let task = command.task;
        if command.body == "compress"
            || command.body.starts_with("compress ")
            || command.body == "compact"
            || command.body.starts_with("compact ")
        {
            if self.tools.smart_config.is_some() {
                print_newt(
            "Smart harness selects context before each request; originals remain in the durable frame.",
            self.ui.color,
            self.ui.verbose,
        );
                return Ok(Some(Step::Prompt));
            }
            // Manual compression (Step 18.6, #247): the SAME
            // prune → boundary → redacted summary → marker
            // pipeline the loop's triggers call, run because the
            // user asked — through the session compress_state and
            // the same summarizer wiring the loop uses.
            let focus = parse_compress_command(task).unwrap_or(None);
            let wire = session_wire_view(&self.memory.manager, &self.context.system);
            // Same capability-derived cap the Summarizing provider
            // injects — the summary request must not be silently
            // truncated (F5).
            let summarizer = build_session_summarizer(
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
            let active_task = Some(active_operator_task(
                self.history.active_prompt_context.as_ref(),
                "",
            ))
            .filter(|task| !task.is_empty())
            .or_else(|| {
                wire.iter()
                    .rev()
                    .find(|message| {
                        message.get("role").and_then(serde_json::Value::as_str) == Some("user")
                    })
                    .and_then(|message| message.get("content").and_then(serde_json::Value::as_str))
            })
            .unwrap_or("");
            let outcome = tokio::task::block_in_place(|| {
                self.env
                    .rt
                    .block_on(newt_core::compress_user_initiated_for_task(
                        &wire,
                        active_task,
                        focus.as_deref(),
                        Some(&*summarizer),
                        &mut self.memory.compress_state,
                        newt_core::ManualCompressPolicy::from_context(
                            self.env.cfg.context.as_ref(),
                            context_manager(&self.env.cfg, self.context.context_manager_override),
                        ),
                    ))
            });
            if outcome.fired {
                // #2085 PR-E2. Inside `fired`, because a run that
                // changed nothing is not a compression — the same
                // rule the notice below obeys ("the caller must not
                // claim savings"). `how` is the pipeline's own
                // wording, so the journal and the notice cannot
                // drift; the route is the verb actually typed, so
                // `/compress` and `/compact` stay two events.
                crate::event_receipt::compressed(
                    &self.history.active_conversation_id,
                    command.body.split_whitespace().next().unwrap_or("compress"),
                    outcome.how,
                    outcome.tokens_before,
                    outcome.tokens_after,
                );
                // Apply the compressed working set back through
                // the existing in-memory replace seam so the next
                // turn actually sends it — a notice claiming
                // savings that the session never sees would be a
                // false claim. The durable store keeps the raw
                // turn record untouched.
                self.memory
                    .manager
                    .restore_turns(&wire_messages_to_turns(&outcome.messages));

                // Manual compaction bypasses the provider loop, so
                // root its checkpoint explicitly in the currently
                // active operator receipt. The slash command itself
                // is not model input and therefore does not mint a
                // new prompt receipt.
                let durable_artifact_store_owner =
                    self.history.conversation_store.as_ref().map(|store| {
                        newt_core::agentic::StoreArtifactStore::new(
                            store,
                            self.history.active_conversation_id.clone(),
                        )
                    });
                let artifact_source: Option<&dyn newt_core::agentic::ArtifactSource> =
                    durable_artifact_store_owner
                        .as_ref()
                        .map(|store| store as &dyn newt_core::agentic::ArtifactSource)
                        .or_else(|| {
                            self.stores
                                .ephemeral_artifact_store
                                .as_ref()
                                .map(|store| store as &dyn newt_core::agentic::ArtifactSource)
                        });
                let artifact_sink: Option<&dyn newt_core::agentic::PromptArtifactSink> =
                    durable_artifact_store_owner
                        .as_ref()
                        .map(|store| store as &dyn newt_core::agentic::PromptArtifactSink)
                        .or_else(|| {
                            self.stores
                                .ephemeral_artifact_store
                                .as_ref()
                                .map(|store| store as &dyn newt_core::agentic::PromptArtifactSink)
                        });
                match (self.history.active_prompt_context.as_ref(), artifact_sink) {
            (Some(turn), Some(sink)) => {
                let context =
                    newt_core::agentic::ArtifactReadContext::from_turn(
                        turn,
                        artifact_source,
                    );
                if let Err(e) =
                    newt_core::agentic::record_manual_compaction_checkpoint(
                        sink, context, &outcome,
                    )
                {
                    print_newt(
                        &format!(
                            "warning: could not record manual compaction checkpoint: {e}"
                        ),
                        self.ui.color,
                        self.ui.verbose,
                    );
                }
            }
            (None, Some(_)) => print_newt(
                "warning: context was compacted without an active prompt receipt; no checkpoint artifact was recorded",
                self.ui.color,
                self.ui.verbose,
            ),
            _ => {}
        }
            }
            if let Some(ref notice) = outcome.notice {
                print_newt(notice, self.ui.color, self.ui.verbose);
            }
            print_newt(
                &compress_feedback_message(&outcome),
                self.ui.color,
                self.ui.verbose,
            );
            println!();
            return Ok(Some(Step::Prompt));
        }
        // `/markdown` and `/detail` retired to `/settings` fields (#3571).
        if command.body == "spill" || command.body.starts_with("spill ") {
            let configured = spill_lines(&self.env.cfg);
            match parse_spill_command(task) {
                Ok(command @ (SpillCommand::Last | SpillCommand::Open(_))) => {
                    #[cfg(all(feature = "rich-tui", feature = "live-spill"))]
                    let opened = if !self.ui.surface_is_rich {
                        Err(anyhow::anyhow!(
                            "completed spill viewing requires the Rich TUI"
                        ))
                    } else {
                        let spill = match command {
                            SpillCommand::Open(tail) => self
                                .stores
                                .completed_spills
                                .find(&tail)
                                .map_err(anyhow::Error::from),
                            _ => self.stores.completed_spills.latest().ok_or_else(|| {
                                anyhow::anyhow!("no spill is retained yet in this session")
                            }),
                        };
                        spill.and_then(|spill| {
                            crate::transcript_pager::run_output_pager(
                                &spill,
                                self.ui.surface.as_mut(),
                                self.ui.terminal_owns_turn,
                            )
                            .map_err(anyhow::Error::from)
                        })
                    };
                    #[cfg(not(all(feature = "rich-tui", feature = "live-spill")))]
                    let opened: anyhow::Result<()> = {
                        let _ = command;
                        Err(anyhow::anyhow!(
                            "completed spill viewing requires a Rich TUI build"
                        ))
                    };
                    if let Err(e) = opened {
                        print_newt(
                            &format!("spill viewer: {e}"),
                            self.ui.color,
                            self.ui.verbose,
                        );
                    }
                    self.ui.surface.save_history();
                    println!();
                    return Ok(Some(Step::Prompt));
                }
                // #1640 Layer 1: one pure transition for every
                // form (crate::apply_spill_command, pinned by
                // test) — Reset returns BOTH knobs to the surface
                // defaults.
                Ok(cmd) => {
                    // The pure transition is unchanged; it
                    // operates on a copy that is written straight
                    // back, so `/spill` and `/settings detail`
                    // cannot hold different values.
                    let mut lines = newt_core::config::session_spill_lines();
                    crate::apply_spill_command(
                        cmd,
                        &mut lines,
                        &mut self.stores.spill_summary_override,
                    );
                    newt_core::config::set_session_spill_lines(lines);
                }
                Err(e) => {
                    print_newt(
                        &format!(
                    "error: {e} — use /spill [status|<rows>|reset|summary|excerpt|last|open <id>]"
                ),
                        self.ui.color,
                        self.ui.verbose,
                    );
                    self.ui.surface.save_history();
                    println!();
                    return Ok(Some(Step::Prompt));
                }
            }
            // One status line for every successful form — the same
            // report, so the four arms cannot drift apart.
            print_newt(
                &spill_status(
                    configured,
                    newt_core::config::session_spill_lines(),
                    crate::effective_spill_summary(
                        crate::summary_recovery_available(
                            self.ui.surface_is_rich,
                            self.ui.terminal_owns_turn,
                        ),
                        self.stores.spill_summary_override,
                    ),
                    self.ui.surface_is_rich,
                    live_spill_eligibility(self.ui.terminal_owns_turn),
                ),
                self.ui.color,
                self.ui.verbose,
            );
            self.ui.surface.save_history();
            println!();
            return Ok(Some(Step::Prompt));
        }
        // #1670 (meta-scroller Layer 2): the transcript view. On the
        // RICH surface a full-screen pager — pinned green spine,
        // foldable grey tool blocks, the whole stored conversation.
        // On LEAN, the plain printed spine (`conversation_show_message`)
        // — the plain-scroller charter: no scroll regions, ever.
        if command.body == "transcript" {
            match self.history.conversation_store.as_ref() {
                Some(store) => match store.exists(&self.history.active_conversation_id) {
                    Ok(true) => match store.load(&self.history.active_conversation_id) {
                        Ok(record) if record.turns.is_empty() => print_newt(
                            "no saved turns yet — the transcript begins after \
                     the first completed turn.",
                            self.ui.color,
                            self.ui.verbose,
                        ),
                        Ok(record) => {
                            render_transcript(
                                &record,
                                self.ui.surface_is_rich,
                                self.ui.color,
                                self.ui.verbose,
                                self.ui.surface.as_mut(),
                                self.ui.terminal_owns_turn,
                            );
                        }
                        Err(e) => print_newt(
                            &format!("could not load this conversation: {e}"),
                            self.ui.color,
                            self.ui.verbose,
                        ),
                    },
                    Ok(false) => print_newt(
                        "no saved turns yet — the transcript begins after the \
                 first completed turn.",
                        self.ui.color,
                        self.ui.verbose,
                    ),
                    Err(e) => print_newt(
                        &format!("could not read the conversation store: {e}"),
                        self.ui.color,
                        self.ui.verbose,
                    ),
                },
                None => print_newt(EPHEMERAL_SESSION_NOTICE, self.ui.color, self.ui.verbose),
            }
            self.ui.surface.save_history();
            println!();
            return Ok(Some(Step::Prompt));
        }

        // #1387 Phases 2–4: structural nav + retrieval debug + impact.
        if let Some(parsed) = crate::navigator_cmds::parse_nav_command(task) {
            match parsed {
                Ok(cmd) => {
                    finish_nav_warmup(
                        &self.env.rt,
                        &mut self.indexes.nav_warmup,
                        &mut self.indexes.where_is_index,
                        &mut self.indexes.nav_session,
                    );
                    // Iteration #3: a still-building warm-up must not
                    // stall the command either — regex floor now,
                    // full index on a later invocation.
                    if self.indexes.nav_warmup.is_some() {
                        print_newt(
                            "repository index is still building — structural \
                     answers use the regex floor until it finishes",
                            self.ui.color,
                            self.ui.verbose,
                        );
                    }
                    if self.indexes.nav_warmup.is_none() {
                        ensure_nav_indexes(
                            self.env.workspace,
                            &self.env.cfg,
                            &mut self.indexes.where_is_index,
                            &mut self.indexes.nav_session,
                            &self.indexes.index_status,
                            newt_core::config::context_index_enabled(&self.env.cfg),
                            None,
                        );
                    }
                    let msg = handle_nav_command(
                        cmd,
                        self.env.workspace,
                        &mut self.indexes.nav_session,
                        self.indexes.where_is_index.as_ref(),
                        &self.indexes.index_status,
                    );
                    print_newt(&msg, self.ui.color, self.ui.verbose);
                }
                Err(e) => print_newt(&e, self.ui.color, self.ui.verbose),
            }
            self.ui.surface.save_history();
            println!();
            return Ok(Some(Step::Prompt));
        }

        Ok(None)
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:06 EST | Date: 2026-12-27
