//! Load reviewed workspace policy and disclose the grants in force at launch.

use super::*;

impl Launch<'_> {
    pub(in crate::chat) fn access(
        &self,
        generation: newt_policy::generation::SessionGeneration,
        ephemeral_session: bool,
        active_conversation_id: &str,
        adoption_request: Option<String>,
    ) -> anyhow::Result<Access> {
        let Self {
            cfg,
            workspace,
            interactive,
            color,
            verbose,
            ..
        } = *self;
        let key_path = newt_identity::default_key_path().ok();
        let worker_feedback = crate::herding::local_feedback(workspace, ephemeral_session);
        let user_permission_config_path = newt_core::Config::user_config_path();
        let permission_config_path = crate::permissions::durable_permission_config_target(
            newt_core::Config::pinned_config_path(),
            std::path::Path::new("./newt.toml").is_file(),
            user_permission_config_path.clone(),
        );
        let (key_path, durable_grants) = match crate::permissions::load_session_grants(
            permission_config_path.as_deref(),
            key_path.as_deref(),
            std::path::Path::new(workspace),
        ) {
            Ok(grants) => (key_path, grants),
            Err(error) => {
                print_newt(&format!("Permanent permissions unavailable: {error}. No approvals loaded and no identity generated."), color, verbose);
                (None, newt_core::durable_grants::GrantSet::new())
            }
        };
        let worktree_session = newt_core::worktree_adoption::WorktreeSession::default();
        let mut workspace_settings =
            crate::workspace_launch::WorkspaceSession::load(std::path::Path::new(workspace))?;
        let workspace_permissions = resolve_tui(cfg)
            .map(|tui| tui.permissions)
            .unwrap_or_default();
        let permission_log_path =
            newt_core::Config::user_config_path().map(|p| p.with_file_name("permission-log.jsonl"));
        // #904: the durable denylist lives next to the log; load it into the session
        // state so `[P]ermanently deny` decisions from prior runs still hold.
        let permission_denials_path = newt_core::Config::user_config_path()
            .map(|p| p.with_file_name("permission-denials.jsonl"));
        // #904: the user config file that `[A]llow permanently` appends a net host to.
        let mut permission_state =
            PermissionPromptState::with_persistent_denials(permission_denials_path.as_deref());
        permission_state.generation = generation;
        permission_state.session_interpreters = workspace_permissions.session_interpreters.clone();
        permission_state.saved_grants = durable_grants.clone();
        permission_state.durable_grants = durable_grants;
        permission_state.prompt_default = cfg
            .tui
            .as_ref()
            .and_then(|tui| tui.permissions.prompt_default);
        // B0b-1 (#1842): the fence the gate checks an answer against. Derived
        // the same way the store derives its own, and supplied to the
        // authorizer INDEPENDENTLY of the offer being checked.
        permission_state.workspace_key = newt_core::workspace_key_v2(workspace).unwrap_or_default();
        // Track O (#1131): load the durable OCAP policy from `~/.newt/ocap/*.toml`
        // (beside the config file). The gate consults it before prompting — a
        // durable deny refuses, a durable approve pre-answers (danger-gated). A
        // missing store is an empty policy (no behavior change); a malformed file is
        // skipped loudly so a bad rule never bricks startup.
        //
        // #1207: durable approves must be SIGNED by the operator's root key — the
        // same key the session's operating authority is minted from. Load before
        // pin capture so signed saved writes participate in executable exclusions.
        // Unsigned/tampered approve entries are dropped loudly at load, fail-closed
        // to the prompt; deny/ask load unsigned (narrowing is fail-safe).
        if let Some(config_path) = user_permission_config_path.as_deref() {
            // Read-only (mirrors headless's `resolve_ocap_store`, #2532): a
            // missing/invalid root key folds to "no approves" — `load_store`'s
            // existing rule — rather than minting an identity.pem as a side
            // effect of merely checking for signed durable grants.
            let root_vk = key_path
                .as_deref()
                .and_then(|p| newt_identity::load_user_key(p).ok())
                .map(|user| user.public().as_bytes());
            let (policy, warnings) = newt_core::ocap_store::load_store(config_path, root_vk);
            for w in warnings {
                print_newt(&format!("warning: OCAP policy: {w}"), color, verbose);
            }
            permission_state.ocap_policy = policy;
            permission_state.ocap_policy_config = Some(config_path.to_path_buf());
            // #2524 item 1: fold the just-verified approve-store entries into the
            // recalled durable grants so a signed `[[fs]]`/`[[exec]]`/`[[net]]`
            // grant reaches `recalled_caveats` (and hence `startup_caveats` below,
            // which a spawned MCP child inherits) — not just the prompt-time
            // pre-answer `evaluate_request` already gave it. `load_store` already
            // dropped any unsigned/bad-signature entry loudly above, so this can
            // never fold in anything unverified.
            let folded = permission_state.fold_ocap_approvals();
            if folded > 0 {
                if let Some(path) = permission_log_path.as_deref() {
                    if let Err(e) = newt_core::permission_journal::append_record(
                        path,
                        ocap_store_folded_record(active_conversation_id, folded),
                    ) {
                        print_newt(
                            &format!("warning: permission log write failed: {e}"),
                            color,
                            verbose,
                        );
                    }
                }
            }
        }
        let reviewed_policy =
            workspace_settings.policy(std::path::Path::new(workspace), &workspace_permissions)?;
        let frozen = reviewed_policy.is_some();
        let policy = reviewed_policy.unwrap_or_else(|| policy_for(resolve_tui(cfg), workspace));
        let cap = SessionCapability::establish_launch(
            policy,
            key_path.as_deref(),
            frozen,
            &permission_state,
        )?;
        // Only the macOS launch consumes an executable pin notice.
        #[cfg(target_os = "macos")]
        let mut cap = cap;
        #[cfg(target_os = "macos")]
        if let Some(notice) = cap.take_exec_notice() {
            print_newt(&notice, color, verbose);
        }
        cap.fs_bindings
            .scope_sync(|| workspace_settings.protect(cap.caveats()))?;
        if let Some(notice) = workspace_settings.unprotected_notice() {
            print_newt(&notice, color, verbose);
        }
        permission_state.protection = workspace_settings
            .protection
            .clone()
            .map(|guard| guard as _);
        if workspace_settings.profile.is_some() {
            print_newt(&format!("Saved workspace settings active. Changes in /settings workspaces apply after a full {title} restart.", title = newt_core::build_info::agent_title()), color, verbose);
        }
        let smart_startup_caveats = cap.caveats().clone();
        let smart_config = cfg.smart_harness.clone().filter(|config| config.enabled);
        anyhow::ensure!(
            adoption_request.is_none() || smart_config.is_some(),
            "--adopt-frame requires [smart_harness] enabled = true"
        );
        // Admit before local MCP starts. A refused optional feature cannot open a
        // frame, but must not take the primary interactive session down with it.
        let smart_config = smart_config.and_then(|config| {
            config.admit_startup(
                &newt_core::config::HarnessLaunch {
                    workspace: std::path::Path::new(workspace),
                    caveats: cap.caveats(),
                    frame_dir: None,
                    resume_from: None,
                    hermetic: false,
                },
                |notice| print_newt(notice, color, verbose),
            )
        });
        let adoption_request = adoption_request.filter(|_| smart_config.is_some());
        let approve = crate::approve::Approve::default();
        let session_caveats = crate::caveats_panel::SessionCaveats::default();
        // Prompted ocap grants (issue #263 + #721), resolved ONCE per session.
        // #721 flipped the default: an INTERACTIVE human (BOTH stdin and stdout are
        // real terminals) now prompts on a denial BY DEFAULT — a denial that asks
        // beats a dead-end denial the model can't recover from. A piped / captured /
        // headless stream stays DEFAULT-DENY (never blocks on a prompt no one can
        // answer). `--no-prompt-for-permissions` (env NEWT_NO_PROMPT_FOR_PERMISSIONS)
        // opts back out; `--prompt-for-permissions` / config still turns it on (now
        // redundant with the default for interactive, but honored).
        let prompt_permissions_enabled = should_prompt_permissions(
            permission_prompting_configured(
                std::env::var("NEWT_PROMPT_FOR_PERMISSIONS").is_ok(),
                resolve_tui(cfg).as_ref(),
            ),
            std::env::var("NEWT_NO_PROMPT_FOR_PERMISSIONS").is_ok(),
            interactive,
            // run_chat is the INTERACTIVE entry point; headless / eval / ACP build
            // their own loop with `permission_gate: None` and never reach here, so
            // the dual-TTY `interactive` check above is the operative guard.
            false,
        );

        Ok(Access {
            permissions: Permissions {
                session_caveats,
                permission_config_path,
                key_path,
                permission_log_path,
                permission_denials_path,
                permission_state,
                cap,
                approve,
                prompt_permissions_enabled,
            },
            workspace_settings,
            worktree_session,
            worker_feedback,
            smart_config,
            smart_startup_caveats,
            adoption_request,
        })
    }

    pub(in crate::chat) fn announce(
        &self,
        backend: &Backend<'_>,
        permissions: &mut Permissions,
        conversation_store: Option<&newt_core::ConversationStore>,
        ephemeral_session: bool,
        active_conversation_id: &str,
    ) -> newt_core::launch_authority::LaunchAuthority {
        let Self {
            terminal_owns_turn,
            color,
            verbose,
            workspace,
            ..
        } = *self;
        let inf_model = &backend.inf_model;
        let inf_kind = backend.inf_kind;
        let inf_url = &backend.inf_url;
        let Permissions {
            permission_state,
            permission_log_path,
            ..
        } = permissions;
        if terminal_owns_turn {
            print_newt(
                &format!("v{VERSION} starting — {inf_model} ({})", inf_kind.label()),
                color,
                verbose,
            );
        } else {
            print_newt(
                &ready_line(VERSION, inf_model, inf_url, inf_kind),
                color,
                verbose,
            );
        }
        // N7 (#261 review): the conversation store's WAL→DELETE fallback notice
        // must actually reach the user. Shown ONCE, here at session start — the
        // store is re-created after slash commands (config refresh) but only this
        // construction reports it, so the warning never repeats mid-session.
        if let Some(notice) = conversation_store
            .and_then(|store| wal_fallback_startup_notice(store.wal_fallback_notice()))
        {
            print_newt(&notice, color, verbose);
        }
        if ephemeral_session {
            print_newt(EPHEMERAL_SESSION_NOTICE, color, verbose);
        }
        if permissions.prompt_permissions_enabled {
            print_newt(
            "prompted permissions ON — capability denials will ask: allow once / session / deny / \
             permanently deny (exec/fs/net also offer allow-permanently, which signs a durable \
             grant into ~/.newt/ocap/approve.toml). Decisions recorded; /permissions lists them; \
             permanent denials persist in ~/.newt/permission-denials.jsonl",
            color,
            verbose,
        );
        }
        // INTERIM (#297): --disable-ocap / --yolo / NEWT_DISABLE_OCAP=1 — surface
        // the open session loudly: an unmissable banner plus ONE `ocap-disabled`
        // line in the #263 permission log. The bypass itself lives at the
        // run_command dispatch (newt-core); exec never prompts under it
        // (--disable-ocap > --prompt-for-permissions for exec), while fs fencing
        // and fs prompting are unaffected. A log-write failure is reported but
        // never blocks the session — the record is a review artifact, not a gate.
        if newt_core::agentic::ocap_disabled() {
            print_newt(&ocap_disabled_banner(), color, verbose);
            if let Some(path) = permission_log_path.as_deref() {
                if let Err(e) = newt_core::permission_journal::append_record(
                    path,
                    ocap_disabled_record(active_conversation_id),
                ) {
                    print_newt(
                        &format!("warning: permission log write failed: {e}"),
                        color,
                        verbose,
                    );
                }
            }
        }
        // --full-access / NEWT_FULL_ACCESS=1 — same loud-surfacing contract as the
        // ocap bypass: an unmissable banner plus ONE `full-access` line in the
        // #263 permission log. The override itself lives in `policy_for`.
        if newt_core::agentic::full_access_requested() {
            print_newt(&full_access_banner(), color, verbose);
            if let Some(path) = permission_log_path.as_deref() {
                if let Err(e) = newt_core::permission_journal::append_record(
                    path,
                    full_access_record(active_conversation_id),
                ) {
                    print_newt(
                        &format!("warning: permission log write failed: {e}"),
                        color,
                        verbose,
                    );
                }
            }
        }

        // #3612: --allow-build / NEWT_ALLOW_BUILD=1 — record the launch workspace's
        // confined build authority at startup (the same grant a "session allow"
        // answer to the first build prompt records), plus ONE `allow-build` line in
        // the #263 permission log. A failed canonicalization warns and grants nothing.
        if std::env::var("NEWT_ALLOW_BUILD").as_deref() == Ok("1") {
            match permission_state.grant_launch_build(std::path::Path::new(workspace)) {
                Ok(root) => {
                    if let Some(path) = permission_log_path.as_deref() {
                        if let Err(e) = newt_core::permission_journal::append_record(
                            path,
                            allow_build_record(active_conversation_id, &root),
                        ) {
                            print_newt(
                                &format!("warning: permission log write failed: {e}"),
                                color,
                                verbose,
                            );
                        }
                    }
                }
                Err(e) => {
                    print_newt(
                        &format!("warning: --allow-build could not record the workspace: {e}"),
                        color,
                        verbose,
                    );
                }
            }
        }

        // --net (#3089): name the session's launch net grants.
        let net_hosts = newt_policy::caveats::cli_net_hosts();
        if !net_hosts.is_empty() {
            print_newt(
                &format!(
                    "net granted for this session (--net): {}",
                    net_hosts.join(", ")
                ),
                color,
                verbose,
            );
        }

        // --ambient / --yolo (#978): say plainly what is off, after the per-axis banners above.
        let authority = newt_core::launch_authority::current();
        if authority.ambient() {
            let shell = newt_core::ambient_shell::AmbientShell::resolve_host();
            print_newt(&ambient_banner(authority, &shell), color, verbose);
        }

        authority
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 14:42 EST | Date: 2026-12-27
