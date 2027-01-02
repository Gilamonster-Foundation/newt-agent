//! Wire the live members, retry state and repository identity for a new session.

use super::*;

impl Launch<'_> {
    pub(in crate::chat) fn members(
        &self,
        surface: &mut dyn InputSurface,
        roster: Arc<newt_core::agentic::roster::Roster>,
        shepherd_host: Option<crate::ShepherdHost>,
        worker_feedback: Option<newt_core::agentic::flock::triage::Triage>,
        flock_gate: crate::flock_intake::FlockTurnGate,
    ) -> Members {
        #[cfg(all(unix, feature = "rich-tui"))]
        surface.set_agents(crate::session_view::SessionMembers::new(roster.clone()));
        crate::settings_form::session_runs_members(shepherd_host.is_some());
        // #3569: durable sub-agents, where the host can confine one.
        let flock = shepherd_host
            .as_ref()
            .and_then(|host| host.flock_launcher())
            .map(|launcher| {
                std::sync::Arc::new(newt_core::agentic::flock::Flock::new(
                    roster.clone(),
                    launcher,
                ))
            });
        #[cfg(all(unix, feature = "rich-tui"))]
        if let Some(flock) = &flock {
            surface.set_flock(flock.clone());
        }
        // #3772: one inbox for the session. The cockpit offers it what is typed
        // while a turn runs, and each turn's loop drains it every round.
        let steering = std::sync::Arc::new(newt_core::agentic::SessionSteeringInbox::new());
        surface.set_steering(steering.clone());
        Members {
            worker_feedback,
            shepherd_host,
            flock_gate,
            roster,
            flock,
            steering,
        }
    }

    pub(in crate::chat) fn tools(
        &self,
        mcp: Mcp,
        smart_config: Option<newt_core::config::SmartHarnessConfig>,
        smart_sessions: smart_sessions::Sessions,
        devops: Option<crate::devops::DevOps>,
        herdr_panes: Option<crate::herdr_panes::Panes>,
    ) -> Tools {
        let workspace = self.workspace;

        // PR4 (#461): the embedded `git` tool. Built once per session and injected
        // into every turn's ChatCtx. It is now ALWAYS advertised — previously it was
        // gated behind a `GitEngine::open` repo probe and vanished in a non-repo
        // workspace, which led agents to hunt for a (non-existent) MCP git tool and
        // conclude they had "no git tool", giving up on committing. The tool carries
        // an `init` op, so it is useful even before a repo exists. The commit author
        // is the resolved AgentIdentity (`newt-agent` User default, overridable).
        let session_identity = newt_core::AgentIdentity::resolve().unwrap_or_default();
        // #1709 family — operator identity for `Co-authored-by:` attribution,
        // resolved ONCE here as an ATOMIC `(name, email)` pair (never the two
        // halves resolved independently). A configured name is never paired with
        // an unrelated host email: an explicitly configured `operator` +
        // `operator_email` pair wins; a configured name with no configured email
        // keeps the name for `Operator:` provenance and emits no email; an
        // unconfigured operator falls to the matched host Git pair. The email is
        // real-or-`None` — never invented — so the finalizer emits an operator
        // `Co-authored-by:` only when one is actually known and the operator is
        // not the primary author. Kept out of the per-turn
        // `CommitAttribution::from_identity` ctor (which stays tool-less) and
        // threaded in here as the caller.
        let (session_operator_name, session_operator_email) = session_identity.operator_identity();
        // #1707/#1709: the session-scoped pending multi-contributor attribution
        // ledger. Every non-read-only tool call that succeeds records the
        // CURRENTLY resolved model here (see `ledger_note_attribution` in
        // newt-core's agent loop) — a `/model`/`/backend`/loadout switch mid-turn
        // therefore ADDS a contributor rather than overwriting the one computed
        // at session start, which is what silently regressed to single-model,
        // frozen-at-boot attribution before this fix.
        let attribution_ledger = std::cell::RefCell::new(
            newt_core::attribution::AttributionLedger::new(session_identity.email.clone()),
        );
        let session_git_tool: Option<newt_git::LocalGitTool> = {
            Some(newt_git::LocalGitTool {
                root: std::path::PathBuf::from(workspace),
                author: newt_git::Author {
                    name: session_identity.name.clone(),
                    email: session_identity.email.clone(),
                },
                // #1709 integration: commit attribution is the canonical, harness-
                // owned [`CommitAttribution`] envelope (active model + harness build
                // + operator/agent identity), finalized into every commit message
                // by `CommitAttribution::finalize_message` via the tool's one
                // shared boundary. Refreshed from the LIVE inference model + the
                // resolved identity at the top of every loop iteration below (the
                // latest practical point before the turn that may commit), so a
                // `/model` switch is reflected in the next commit rather than the
                // one frozen at session boot. `None` here (refreshed immediately
                // below); tests opt out of signing by leaving it `None`.
                attribution: None,
                // #1709 family: the explicit commit-success counter — starts at
                // zero; the `commit`/`amend`/`rebase` arms increment it on a
                // confirmed successful `eng.*` call, and the loop drains it below
                // to clear the ledger ONLY on a real Newt commit (not a `HEAD` diff).
                commit_succeeded: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
                // #1709 family: the contributor-consumption cursor — starts at 0,
                // reset to 0 at the top of every loop iteration (below) when the
                // envelope is refreshed from the live model + ledger snapshot.
                contributors_consumed: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
                // Refreshed each turn below, so a `/settings git-signing` change
                // applies to the next commit.
                signer: newt_core::commit_signing::session_signer(&session_identity),
                served_model: Default::default(),
            })
        };
        Tools {
            #[cfg(feature = "mesh")]
            dock: None,
            smart_config,
            smart_sessions,
            devops,
            herdr_panes,
            mcp,
            session_git_tool,
            session_identity,
            session_operator_name,
            session_operator_email,
            attribution_ledger,
        }
    }
}
impl Plans {
    pub(in crate::chat) fn new(backend: &Backend<'_>) -> Self {
        // retry technique (increment 2b): the re-prompt budget for the *current* user
        // turn, and a queued corrective re-prompt. When `pending_retry` is `Some`, the
        // next loop iteration runs it instead of reading user input — so a fabricating
        // turn is reverted (2a) and then re-prompted up to `max_retries` times before an
        // honest give-up. `retry_max` is 0 when the profile does not enable `retry`, so
        // the queue is never primed and behavior is unchanged.
        let retry_max = backend
            .active_profile
            .as_ref()
            .filter(|p| p.enables("retry"))
            .map(|p| p.retry_knobs().max_retries)
            .unwrap_or(0);
        let pending_retry: Option<PendingRetry> = None;
        let retry_budget: u32 = 0;
        let pending_plan_turn: Option<PendingPlanTurn> = None;
        // #3370: a shepherd run the approval hook queued, where a finished or
        // stopped run stands, and the roster its members are listed on.
        let last_member_host: Option<crate::ShepherdHost> = None;
        let pending_shepherd: Option<crate::shepherd_run::ShepherdStart> = None;
        // #3370: a plan to ask about again at once, because `/flock shepherd on|off`
        // in its discussion field changed what approving it does.
        let pending_reapproval: Option<AwaitingApproval> = None;

        // #1946: cross-run thrash. `RepeatCallGuard` catches an identical repeat
        // WITHIN one run and is strictly stronger there — it refuses the second
        // call rather than commenting on the third. It is also a per-run map, so
        // it resets between turns while the failing command does not. This watch
        // spans turns, which is the half the guard structurally cannot do.
        let repeated_failures = newt_core::loop_watch::RepeatedFailureWatch::default();
        Self {
            retry_max,
            pending_retry,
            retry_budget,
            pending_plan_turn,
            last_member_host,
            pending_shepherd,
            pending_reapproval,
            waiting_plan: None,
            repeated_failures,
        }
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:06 EST | Date: 2026-12-27
