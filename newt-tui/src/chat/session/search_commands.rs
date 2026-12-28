//! Search and tool-round limits.
use super::*;

impl Session<'_> {
    pub(super) fn search(&mut self, command: Command<'_>) -> CommandResult {
        let task = command.task;
        // #1387 Phase 1: Code Navigator `/search` cockpit — same
        // structured retrieve path as auto-inject + code_search.
        if command.body == "search" || command.body.starts_with("search ") {
            match parse_search_command(task) {
                Ok(SearchCommand::Help) => {
                    for line in search_help_text().lines() {
                        print_newt(line, self.ui.color, self.ui.verbose);
                    }
                }
                Ok(SearchCommand::Status) => {
                    print_newt(
                        &newt_core::format_index_status(
                            &self.indexes.index_status,
                            &self.indexes.retrieval_steer,
                        ),
                        self.ui.color,
                        self.ui.verbose,
                    );
                }
                Ok(SearchCommand::Clear) => {
                    self.indexes.retrieval_steer.clear();
                    print_newt(
                        "cleared session pins/exclusions (applies on next inject)",
                        self.ui.color,
                        self.ui.verbose,
                    );
                }
                Ok(SearchCommand::Preview(n)) => match self.indexes.last_search.as_ref() {
                    Some(r) => print_newt(
                        &newt_core::format_search_preview(r, n),
                        self.ui.color,
                        self.ui.verbose,
                    ),
                    None => print_newt(
                        "no search yet — run /search <query> first",
                        self.ui.color,
                        self.ui.verbose,
                    ),
                },
                Ok(SearchCommand::Model) => match self.indexes.last_search.as_ref() {
                    Some(r) => match newt_core::render_code_evidence(r) {
                        Some(block) => {
                            print_newt(
                                "model view (exact evidence packet):",
                                self.ui.color,
                                self.ui.verbose,
                            );
                            println!("{block}");
                        }
                        None => print_newt(
                            "last search selected no hits for the model packet",
                            self.ui.color,
                            self.ui.verbose,
                        ),
                    },
                    None => print_newt(
                        "no search yet — run /search <query> first",
                        self.ui.color,
                        self.ui.verbose,
                    ),
                },
                Ok(SearchCommand::Rejects) => match self.indexes.last_search.as_ref() {
                    Some(r) => {
                        print_newt(
                            &newt_core::format_search_rejects(r),
                            self.ui.color,
                            self.ui.verbose,
                        );
                    }
                    None => print_newt(
                        "no search yet — run /search <query> first",
                        self.ui.color,
                        self.ui.verbose,
                    ),
                },
                Ok(SearchCommand::Pin(n)) => match self.indexes.last_search.as_ref() {
                    Some(r) => match r.hits.get(n.saturating_sub(1)) {
                        Some(hit) => {
                            self.indexes.retrieval_steer.pin(hit.clone());
                            print_newt(
                                &format!("pinned {} for next inject/tool retrieve", hit.loc_key()),
                                self.ui.color,
                                self.ui.verbose,
                            );
                        }
                        None => print_newt(
                            &format!("no hit #{n} in last search"),
                            self.ui.color,
                            self.ui.verbose,
                        ),
                    },
                    None => print_newt(
                        "no search yet — run /search <query> first",
                        self.ui.color,
                        self.ui.verbose,
                    ),
                },
                Ok(SearchCommand::Exclude(n)) => match self.indexes.last_search.as_ref() {
                    Some(r) => match r.hits.get(n.saturating_sub(1)) {
                        Some(hit) => {
                            let path = hit.chunk.file.clone();
                            self.indexes.retrieval_steer.exclude_path(path.clone());
                            print_newt(
                                &format!("excluded path `{path}` from automatic retrieval"),
                                self.ui.color,
                                self.ui.verbose,
                            );
                        }
                        None => print_newt(
                            &format!("no hit #{n} in last search"),
                            self.ui.color,
                            self.ui.verbose,
                        ),
                    },
                    None => print_newt(
                        "no search yet — run /search <query> first",
                        self.ui.color,
                        self.ui.verbose,
                    ),
                },
                Ok(SearchCommand::Query(query)) => {
                    let manager =
                        context_manager(&self.env.cfg, self.context.context_manager_override);
                    let features = context_features(
                        &self.env.cfg,
                        manager,
                        &self.context.context_features_override,
                        self.backend.inf_kind,
                    );
                    if !features.semantic {
                        print_newt(
                            "semantic feature is off — enable with /context feature semantic on",
                            self.ui.color,
                            self.ui.verbose,
                        );
                    } else {
                        let semantic_cfg =
                            crate::turn_system::session_semantic_config(&self.env.cfg);
                        if let Some(reason) = semantic_embedder_unavailable_reason(&semantic_cfg) {
                            print_newt(&reason, self.ui.color, self.ui.verbose);
                        } else {
                            let embedder: std::sync::Arc<dyn newt_core::Embedder> =
                                std::sync::Arc::from(build_semantic_embedder(
                                    &semantic_cfg,
                                    &self.backend.inf_url,
                                    self.backend.inf_kind,
                                    self.backend.inf_key.as_deref(),
                                ));
                            if let Some(n) = poll_semantic_indexing(
                                &self.env.rt,
                                &mut self.indexes.semantic_warmup,
                            ) {
                                print_newt(
                                    &format!("semantic: indexed {n} code chunks (background)"),
                                    self.ui.color,
                                    self.ui.verbose,
                                );
                            } else if self.indexes.semantic_warmup.is_some() {
                                print_newt(
                                    "semantic index is still embedding in the \
                             background — results ride the lexical floor",
                                    self.ui.color,
                                    self.ui.verbose,
                                );
                            }
                            if !self.indexes.semantic_indexed {
                                self.indexes.semantic_indexed = true;
                                let source_extensions =
                                    resolved_source_extensions(self.env.workspace, &self.env.cfg);
                                let (files, manifest) = newt_core::gather_with_manifest(
                                    self.env.workspace,
                                    &source_extensions,
                                    newt_core::GatherCaps::default(),
                                );
                                // Explicit operator `/search status`, not automatic turn metadata.
                                let (git_head, dirty) = lightweight_git_meta(
                                    self.env.workspace,
                                    &newt_core::Scope::All,
                                );
                                self.indexes.index_status.generation =
                                    self.indexes.index_status.generation.saturating_add(1);
                                self.indexes.index_status.manifest = Some(manifest);
                                self.indexes.index_status.git_head = git_head;
                                self.indexes.index_status.dirty = dirty;
                                if !files.is_empty() {
                                    print_newt(
                                        &format!(
                                            "embedding {} files for semantic \
                                     retrieval in the background…",
                                            files.len()
                                        ),
                                        self.ui.color,
                                        self.ui.verbose,
                                    );
                                    self.indexes.semantic_warmup = Some(spawn_semantic_indexing(
                                        &self.env.rt,
                                        files,
                                        std::sync::Arc::clone(&embedder),
                                        std::sync::Arc::clone(&self.indexes.semantic_index),
                                        semantic_cfg.on_embed_failure,
                                    ));
                                }
                            }
                            match tokio::task::block_in_place(|| {
                                self.env.rt.block_on(newt_core::retrieve_ranked(
                                    &query,
                                    embedder.as_ref(),
                                    self.indexes.semantic_index.as_ref(),
                                    semantic_cfg.top_k,
                                    Some(&self.indexes.retrieval_steer),
                                    Some(&self.indexes.index_status),
                                ))
                            }) {
                                Some(result) => {
                                    print_newt(
                                        &newt_core::format_search_hits(&result),
                                        self.ui.color,
                                        self.ui.verbose,
                                    );
                                    self.indexes.nav_session.turn_counter =
                                        self.indexes.nav_session.turn_counter.saturating_add(1);
                                    let pins: Vec<_> = self
                                        .indexes
                                        .retrieval_steer
                                        .pinned
                                        .iter()
                                        .map(|h| h.loc_key())
                                        .collect();
                                    let ctx_hash = newt_core::render_code_evidence(&result)
                                        .map(|b| newt_core::hash_context(b.as_bytes()))
                                        .unwrap_or_else(|| {
                                            newt_core::hash_context(
                                                result
                                                    .hits
                                                    .iter()
                                                    .map(|h| h.loc_key())
                                                    .collect::<Vec<_>>()
                                                    .join("\n")
                                                    .as_bytes(),
                                            )
                                        });
                                    self.indexes.nav_session.ledger.record_semantic(
                                        self.indexes.nav_session.turn_counter,
                                        &query,
                                        &result,
                                        &pins,
                                        &self.indexes.retrieval_steer.excluded_paths,
                                        &ctx_hash,
                                    );
                                    self.indexes.nav_session.last_semantic = Some(result.clone());
                                    self.indexes.last_search = Some(result);
                                }
                                None => print_newt(
                                    "no code matched — index empty or embed failed",
                                    self.ui.color,
                                    self.ui.verbose,
                                ),
                            }
                        }
                    }
                }
                Err(e) => print_newt(&format!("error: {e}"), self.ui.color, self.ui.verbose),
            }
            self.ui.surface.save_history();
            println!();
            return Ok(Some(Step::Prompt));
        }
        if let Some((verb, _)) = tool_round_limit_command(task) {
            let configured = self
                .env
                .cfg
                .find_model_tuning(&self.backend.inf_model)
                .and_then(|t| t.max_tool_rounds)
                .unwrap_or_else(|| max_tool_rounds(&self.env.cfg));
            // The baseline an override is measured against, installed
            // where it is derived (#1998) — the same move
            // `set_active_model_family` makes, and what lets a receipt
            // say "over a configured 40" rather than just "320".
            newt_core::tenacity::set_configured_tool_rounds(Some(configured));
            let explicit_tenacity = newt_core::tenacity::cli_tenacity();
            match parse_tool_round_limit_command(task) {
                Ok(command) => {
                    let next = apply_tool_round_limit_command(
                        configured,
                        explicit_tenacity,
                        newt_core::tenacity::session_tool_rounds(),
                        command,
                    );
                    // #1998: the verb performed the derivation;
                    // the WRITE goes through the one recorded
                    // mutation path, with the alias actually typed
                    // bound into the receipt's address. `Show`
                    // reads and must not record.
                    if command != ToolRoundLimitCommand::Show {
                        let value = next.map_or_else(|| "auto".to_string(), |n| n.to_string());
                        if let Err(refusal) = crate::settings_form::apply_and_record(
                            crate::settings_form::Field::Rounds,
                            &value,
                            &format!("/{verb}"),
                        ) {
                            print_newt(&refusal, self.ui.color, self.ui.verbose);
                        }
                    }
                    let status = tool_round_limit_status(
                        configured,
                        explicit_tenacity,
                        newt_core::tenacity::session_tool_rounds(),
                    );
                    let status = match command {
                        ToolRoundLimitCommand::Reset => {
                            format!("round override cleared — {status}")
                        }
                        ToolRoundLimitCommand::Configured => {
                            format!("configured/model limit selected — {status}")
                        }
                        _ => status,
                    };
                    print_newt(&status, self.ui.color, self.ui.verbose);
                }
                Err(e) => print_newt(
                    &format!("error: {e} — use /rounds [show|<n>|double|reset|config|unlimited]"),
                    self.ui.color,
                    self.ui.verbose,
                ),
            }
            self.ui.surface.save_history();
            println!();
            return Ok(Some(Step::Prompt));
        }

        Ok(None)
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:06 EST | Date: 2026-12-27
