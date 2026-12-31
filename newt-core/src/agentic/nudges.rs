//! Turn nudges, recovery messages and final replies after the tool budget runs out.

use super::responses_loop::dispatch_with_decoder;
use super::*;

/// Max "you ended while a plan still has open steps" nudges per turn. This is
/// state-driven from the plan ledger, not prose-matched.
pub(super) const PENDING_PLAN_NUDGE_CAP: usize = 1;
/// Max "you claimed file context changed under you without verifying" nudges
/// per turn. Kept separate from narration nudges: this is a blocker-specific
/// ground-truth check, not generic intent-to-act recovery.
pub(super) const STALE_FILE_NUDGE_CAP: usize = 1;
pub(super) const UNVERIFIED_EXEC_BLOCKER_NUDGE_CAP: usize = 1;

/// A model must not turn an assumption about `run_command` into a reported
/// capability wall. This detector is deliberately narrow: it requires the
/// concrete tool name plus denial/blocker language seen in live transcripts.
pub(super) fn looks_like_unverified_run_command_blocker(content: &str) -> bool {
    let lower = content.to_ascii_lowercase();
    lower.contains("run_command")
        && [
            "permission-denied",
            "permission denied",
            "exec not granted",
            "capability wall",
            "run_command is unavailable",
            "run_command unavailable",
            "can't run",
            "cannot run",
        ]
        .iter()
        .any(|needle| lower.contains(needle))
}

pub(super) fn run_command_is_advertised(tools: &serde_json::Value) -> bool {
    tools.as_array().is_some_and(|defs| {
        defs.iter().any(|def| {
            def.pointer("/function/name")
                .and_then(serde_json::Value::as_str)
                == Some("run_command")
                || (def.get("name").and_then(serde_json::Value::as_str) == Some("run_command"))
        })
    })
}

/// Result text that marks a REFUSED CAPABILITY in newt's OWN vocabulary — what
/// `tools::denied_fs_result` and the exec leash's `denied_run_command_result`
/// emit. Used by the exec-denial ground-truth check. An exit 126 with no
/// structured denial emits none of these (#2629 round 2): its note is
/// deliberately outside this vocabulary, so only the child's own
/// `Permission denied` (below) can ground a claim about it.
pub(super) const CONFINEMENT_DENIAL_NEEDLES: [&str; 3] = [
    "not within the granted authority",
    "does not permit",
    "capability denied",
];

/// The OS's own words when the kernel refuses a fenced child. These ground
/// an exec-denial claim; they do not prescribe how the agent should recover.
pub(super) const OS_PERMISSION_DENIAL_NEEDLES: [&str; 2] =
    ["permission denied", "permission-denied"];

/// How a `herdr_panes` result begins when the operator said no to a grant or an
/// execute (#3570). One phrase, shared with the TUI that writes it, so the
/// denial guard and the retry guard recognise it as a fact, not an error.
pub const OPERATOR_DENIED: &str = "The operator denied this.";

pub(super) fn run_command_result_is_denial(tool_name: &str, ok: bool, result: &str) -> bool {
    if tool_name == "herdr_panes" {
        return !ok && result.contains(OPERATOR_DENIED);
    }
    if tool_name != "run_command" || ok {
        return false;
    }
    let lower = result.to_ascii_lowercase();
    // The confined lane's refusal of a binary the host HAS coaches an exec
    // grant, so it is a grant gap; one not installed at all is not (#2304).
    (lower.contains(tools::ABSENT_BINARY_MARKER) && !lower.contains(tools::NOT_ON_HOST_MARKER))
        || CONFINEMENT_DENIAL_NEEDLES
            .iter()
            .chain(OS_PERMISSION_DENIAL_NEEDLES.iter())
            .any(|needle| lower.contains(needle))
}

pub(super) fn run_command_ground_truth_nudge() -> &'static str {
    "Your capability-wall claim is unsupported: no returned run_command result \
     this turn contains an exec denial. If you have not probed the relevant \
     command, call run_command now and inspect its returned result. If a probe \
     succeeded, ground the answer in that success. Report a denial only when an \
     actual returned result contains one; otherwise continue the task."
}

pub(super) fn should_ground_unverified_run_command_blocker(
    content: &str,
    tools: &serde_json::Value,
    denial_observed: bool,
    action_nudges: bool,
    nudges_used: usize,
    has_next_round: bool,
) -> bool {
    action_nudges
        && nudges_used < UNVERIFIED_EXEC_BLOCKER_NUDGE_CAP
        && has_next_round
        && run_command_is_advertised(tools)
        && !denial_observed
        && looks_like_unverified_run_command_blocker(content)
}

#[cfg(test)]
#[path = "mod_tests/exec_grounding_tests.rs"]
mod exec_grounding_tests;
/// Recent-progress horizon used to decide whether a configured workflow grace
/// window should activate at the normal round cap.
pub(super) const WORKFLOW_RECENT_PROGRESS_ROUNDS: usize = 3;

pub(super) fn tail_on_char_boundary(s: &str, max_bytes: usize) -> &str {
    let cut = s.len().saturating_sub(max_bytes);
    let start = (cut..=s.len())
        .find(|&i| s.is_char_boundary(i))
        .unwrap_or(0);
    &s[start..]
}

/// Compatibility wrapper for the narrate-then-stop classifier. Production turns
/// use [`crate::NudgeClassifier::load_default`] so `~/.newt/classifiers/nudge.toml`
/// can tune the examples; pure tests use the built-in prototypes here.
#[cfg(test)]
pub(super) fn looks_like_intent_to_act(content: &str) -> bool {
    crate::NudgeClassifier::builtin().is_pending_action(content)
}

/// Recording an unfinished reply does not authorize another inference. #1261's
/// action-pressure guard still owns rescue eligibility; #3256 records narration
/// even when that guard prevents a rescue. `None` denotes an empty reply.
pub(super) fn accepted_reply_end_reason(
    classification: Option<&crate::classifiers::NudgeClassification>,
    action_rescue: bool,
    more_rounds: bool,
) -> crate::TurnEndReason {
    match classification {
        None => crate::TurnEndReason::Empty,
        Some(c) if !c.is_pending_action() => crate::TurnEndReason::Completed,
        Some(_) if !action_rescue => crate::TurnEndReason::NarrationUnrescued,
        Some(_) if !more_rounds => crate::TurnEndReason::NarrationFinalRound,
        Some(_) => crate::TurnEndReason::NarrationCapExhausted,
    }
}

/// Completing an evidence question is independent of permission to mutate.
/// Reuse the classifier's bare-evidence-promise refinement. Findings, blockers,
/// and future plans can themselves be the requested read-only deliverable.
/// This is a conservative quality guard, not a general completion oracle.
pub(super) fn readonly_completion_pending(
    disposition: PromptDisposition,
    classifier: &crate::NudgeClassifier,
    content: &str,
) -> bool {
    matches!(
        disposition,
        PromptDisposition::Explain | PromptDisposition::Research
    ) && classifier.classify(content).class == crate::NudgeClass::DeferredAnswer
}

/// One quality retry, never action pressure or a permission change. Keep its
/// state separate from action nudges so compaction cannot replenish the retry.
pub(super) fn retry_readonly_completion(
    messages: &mut Vec<serde_json::Value>,
    content: &str,
    replay: Option<&[serde_json::Value]>,
    retried: &mut bool,
    more_rounds: bool,
) -> bool {
    if *retried || !more_rounds {
        return false;
    }
    *retried = true;
    strip_trailing_nudge_exchange(messages);
    // Responses reasoning items must precede their answer, unchanged.
    if let Some(items) = replay {
        messages.extend_from_slice(items);
    }
    messages.push(serde_json::json!({"role": "assistant", "content": content}));
    messages.push(serde_json::json!({
        "role": "user",
        "content": format!(
            "{} Your reply promised another step but did not answer the request. \
             Continue using only the read-only tools already available, or give the answer \
             supported by the evidence. If something is missing, ask a concrete clarification \
             or state the unresolved blocker. Do not end with another promise to check.",
            compress::LOOP_GUIDANCE_PREFIX
        ),
    }));
    true
}

#[allow(clippy::too_many_arguments)]
pub(super) fn readonly_completion_handoff(
    content: &str,
    end_reason: &mut Option<&mut Option<crate::TurnEndReason>>,
    workspace: &str,
    read_scope: &crate::Scope<String>,
    capability_evidence: &capability_check::Evidence,
    disclosure: Option<&crate::ocap::DisclosureFilter>,
    turn_claims: &claim_check::TurnClaims<'_>,
    verification: &self_verify::VerificationLedger,
) -> String {
    if let Some(slot) = end_reason {
        **slot = Some(crate::TurnEndReason::NarrationUnrescued);
    }
    finalize_final_text(
        FinalReply::from(content.to_owned()).with_notice(
            "This response appears unfinished. If the request is still unresolved, \
             reply `continue` to resume the read-only check, or clarify what evidence you need."
                .into(),
        ),
        workspace,
        read_scope,
        capability_evidence,
        disclosure,
        turn_claims,
        verification,
    )
}

/// An explicit exit request is a handoff, not another planning round. Observe
/// it only after the whole batch has been recorded; later calls in that batch
/// still see the Plan clamp. The caller alone consumes and approves the request.
/// What the approval handoff knows about the round that just ended: the
/// Plan-disposition half of plan-before-act reads these to decide that the
/// operator's answer is the next useful event.
pub(super) struct PlanRoundFacts<'a> {
    pub(super) disposition: PromptDisposition,
    pub(super) step_ledger: Option<&'a dyn StepLedger>,
    /// The ledger as the turn began, so only a plan recorded THIS turn can
    /// end it — a plan carried over from an earlier turn asks nothing.
    pub(super) plan_at_turn_start: &'a scheduled::PlanSnapshot,
    /// The round added evidence or changed the workspace.
    pub(super) progressed: bool,
}

pub(super) fn pending_plan_approval_handoff(
    control: Option<&dyn PlanModeControl>,
    round: PlanRoundFacts<'_>,
    harness: Option<&smart_harness::SmartHarness>,
    cancel: Option<&std::sync::atomic::AtomicBool>,
    end_reason: &mut Option<&mut Option<crate::TurnEndReason>>,
) -> anyhow::Result<Option<String>> {
    // Plan-before-act, the Plan-disposition half. A turn that may not act,
    // whose multi-step plan was recorded this turn, and whose latest round
    // added nothing, has reached the operator's decision: request exit on
    // the model's behalf — the same request `exit_plan_mode` records — so
    // the question comes after one idle round. Measured without this on
    // 2026-10-07: a 35B model re-loaded the same two skills for twelve idle
    // rounds until the no-progress brake stopped it, then was asked anyway.
    if let Some(control) = control {
        let plan_recorded = round.step_ledger.is_some_and(|ledger| {
            scheduled::fresh_multi_step_plan(round.plan_at_turn_start, &ledger.snapshot())
        });
        if !control.exit_requested()
            && round.disposition == PromptDisposition::Plan
            && !round.progressed
            && plan_recorded
        {
            let _ = control.request_exit();
        }
    }
    if !control.is_some_and(PlanModeControl::exit_requested) {
        return Ok(None);
    }
    if is_cancelled(cancel) {
        return smart_harness::cancelled(harness, end_reason).map(Some);
    }
    let text = "Awaiting approval to leave plan mode.";
    if let Some(harness) = harness {
        harness.outcome(crate::TurnEndReason::AwaitingOperator, text)?;
    }
    if let Some(slot) = end_reason {
        **slot = Some(crate::TurnEndReason::AwaitingOperator);
    }
    Ok(Some(text.to_owned()))
}

/// Heuristic: did the model stop because it *believes* a file changed under it,
/// without first proving that via git/filesystem ground truth? This catches the
/// "stale line numbers ⇒ operator should restore the file" stall: a context
/// summary or partial read gets mistaken for a concurrent edit, and the model
/// stops instead of running read-only checks.
pub(super) fn looks_like_unverified_stale_file_blocker(content: &str) -> bool {
    const FILE_CUES: &[&str] = &[
        "file",
        "line reference",
        "line references",
        "old_string",
        "edit_file",
        ".rs",
        ".toml",
        ".md",
    ];
    const STALE_CUES: &[&str] = &[
        "modified out from under",
        "changed out from under",
        "edited out from under",
        "modified concurrently",
        "changed concurrently",
        "stale context",
        "contexts are stale",
        "context is stale",
        "old line references",
        "line references are invalid",
        "file grew from",
        "grew from",
    ];
    const BLOCKER_CUES: &[&str] = &[
        "blocked",
        "cannot safely",
        "can't safely",
        "could land in the wrong place",
        "corrupt the code",
        "restore",
        "git checkout",
        "revert",
        "operator should",
        "human should",
        "recommendation",
    ];

    let lc = content.to_lowercase();
    let tail = tail_on_char_boundary(&lc, 1_200);
    FILE_CUES.iter().any(|c| tail.contains(c))
        && STALE_CUES.iter().any(|c| tail.contains(c))
        && BLOCKER_CUES.iter().any(|c| tail.contains(c))
}

/// The operator-visible names among `candidates`, phrased for a "for example"
/// clause (`a`, `a or b`, `a, b, or c`). `None` when the policy hides them all,
/// so a nudge never steers toward a tool the model cannot call (#2932): every
/// recipe below is drawn from the same resolved set the catalog was.
pub(super) fn visible_examples(
    exposure: &tools::ExposureSettings,
    candidates: &[&str],
) -> Option<String> {
    let names: Vec<&str> = candidates
        .iter()
        .copied()
        .filter(|name| exposure.operator_visible(name))
        .collect();
    match names.as_slice() {
        [] => None,
        [one] => Some((*one).to_string()),
        [a, b] => Some(format!("{a} or {b}")),
        [init @ .., last] => Some(format!("{}, or {last}", init.join(", "))),
    }
}

/// An initiative reminder and a pending narration can both follow a
/// successful edit. Neither is evidence that another file needs changing.
pub(super) fn scoped_edit_reminder(exposure: &tools::ExposureSettings) -> Option<&'static str> {
    exposure.member_writes.as_ref()?;
    Some(if exposure.operator_visible("write_file") {
        "If the assigned edits succeeded, stop and report the result. The harness runs the checks. \
         If edits remain, use only the approved paths from the brief. Report any blocker."
    } else {
        "The assigned editor is unavailable. Stop and report the blocker."
    })
}

/// #3834. A member may have completed the edit and be narrating a
/// check that only the host can run. The parent's classifier suggests
/// additional editors, and its escalation requires another tool call.
pub(super) fn narration_correction(
    attempt: usize,
    cap: usize,
    configured: Option<&str>,
    step_ledger: Option<&dyn scheduled::StepLedger>,
    exposure: &tools::ExposureSettings,
) -> String {
    if let Some(reminder) = scoped_edit_reminder(exposure) {
        return workflow_guidance(reminder, exposure);
    }
    if attempt > 1 {
        return escalated_narration_action_nudge(attempt, cap, step_ledger, exposure);
    }
    configured
        .map(|direction| workflow_guidance(direction, exposure))
        .unwrap_or_else(|| narration_action_nudge(exposure))
}

/// The corrective injected when the model narrated its next action but emitted
/// no tool call (the narrate-then-stop stall). Sibling of [`read_only_action_nudge`].
pub(super) fn narration_action_nudge(exposure: &tools::ExposureSettings) -> String {
    let example = visible_examples(exposure, &["edit_file", "write_file"])
        .map(|names| format!(" (for example {names} with the real arguments)"))
        .unwrap_or_default();
    workflow_guidance(
        format!(
            "You described what you were about to do but did not call any tool, so \
         nothing actually happened. If you intended to act, emit the tool call now\
         {example} — do not just describe it. If you are genuinely finished, say so \
         explicitly in one sentence."
        ),
        exposure,
    )
}

/// The act-now directive appended after a mid-turn compaction replaced the
/// middle with a summary. The summary wrapper deliberately de-actions itself
/// ("REFERENCE ONLY" — weak models otherwise treat it as fresh instructions);
/// the inverse hazard is losing momentum entirely: post-compaction is exactly
/// where a weak model narrates instead of acting, and the corrective text of
/// an already-spent narration nudge may have just been summarized away. This
/// re-arms intent: mid-task, active step named, next output a tool call.
/// Carries [`compress::CONTINUATION_PREFIX`] so later compressions neither
/// anchor the tail on it nor keep more than one alive.
/// The operator's actual instruction for this turn comes from the caller's
/// authoritative task, not from rediscovering a user message in compacted
/// history. Compaction may retain an older conversation prompt while replacing
/// the current one with a lossy summary, so role-scanning cannot identify the
/// active task reliably (#1163, 2026-07-16 multi-turn repro).
pub(super) fn post_compaction_continuation(
    worktree_session: Option<&crate::worktree_adoption::WorktreeSession>,
    step_ledger: Option<&dyn scheduled::StepLedger>,
    prompt_context: prompt_read::PromptReadContext<'_>,
    exposure: &tools::ExposureSettings,
) -> String {
    // Retain every step and status after compaction without making the saved
    // plan override a newer operator correction.
    let plan_clause = step_ledger
        .and_then(scheduled::plan_block)
        .map(|plan| {
            format!(
                " Your saved plan is below. Continue from the `→` step when it still \
                 matches the operator's request; otherwise reconcile it{}:\n{plan}\n",
                if exposure.operator_visible("update_plan") {
                    " with update_plan"
                } else {
                    ""
                }
            )
        })
        .unwrap_or_default();
    // The exact prompt is already protected in the active-prompt metadata/user pair;
    // point at its immutable identity instead of injecting a lossy 400-char
    // quote as a fresh user message. The recovery recipes name a tool only
    // when the operator left it visible (#2932): the card is still there to
    // re-read either way.
    let prompt_read_visible = exposure.operator_visible("prompt_read");
    let instruction_clause = prompt_context.active_receipt().map_or_else(
        || {
            if prompt_read_visible {
                " Re-read the protected [NEWT ACTIVE PROMPT v1] prompt pair (or call \
                 prompt_read with address `current`) before continuing."
            } else {
                " Re-read the protected [NEWT ACTIVE PROMPT v1] prompt pair before continuing."
            }
            .to_string()
        },
        |receipt| {
            format!(
                " The authoritative operator prompt is protected in the [NEWT ACTIVE \
                 PROMPT v1] metadata/user pair at address {} with model digest {}; {} \
                 before continuing.",
                receipt.id(),
                receipt.model_digest(),
                if prompt_read_visible {
                    "call prompt_read with address `current` to recover it verbatim"
                } else {
                    "re-read it there"
                }
            )
        },
    );
    let artifact_clause = if exposure.operator_visible("artifact_read") {
        " For prompt-rooted work, use artifact_read {\"address\":\"root\"} before deciding \
         what remains."
    } else {
        ""
    };
    let task_clause = worktree_session
        .and_then(crate::worktree_adoption::WorktreeSession::task_hint)
        .map(|hint| format!("\n{hint}\n"))
        .unwrap_or_default();
    workflow_guidance(format!(
        "{} You are mid-task: the context above was just compacted, not \
         completed.{instruction_clause}{plan_clause}{task_clause}{artifact_clause} \
         When continuing, your next output should be the next concrete tool call; re-read \
         files before editing. To re-anchor on ground truth, check the current branch and the last few \
         commits: earlier work may already be COMMITTED, so a clean working tree does NOT mean \
         no work happened. Preserve completed work; \
         do not repeat work the log shows is done or silently narrow the task.",
        compress::CONTINUATION_PREFIX
    ), exposure)
}

/// After a compaction pass replaced the middle with a summary (or the static
/// fallback), refund the narrate-then-stop rescue budget and (re-)append the
/// act-now continuation directive. The refund closes the counter/corrective
/// asymmetry: the spent-nudge counters are turn-locals that survive
/// compaction, while the corrective text they refer to lives in `messages`
/// and may have just been summarized away — leaving the harness refusing to
/// re-nudge a model that no longer remembers the correction. Prune-only and
/// fit passes keep the corrective text, so they neither refund nor anchor.
///
/// `enabled_mid_turn` combines action-nudge enablement and `round > 0`: the
/// pre-dispatch compaction also fires on round 0 of a FRESH turn (a long
/// session's between-turn growth is first measured there), where "You are
/// mid-task … do not summarize" would be false and would countermand an
/// informational ask ("summarize what we changed today") sitting right above
/// it. At round 0 only the required stop report is restored if missing.
/// The optional directive is installed only if `admit` accepts the
/// candidate under the provider's existing request-budget contract. A rejected
/// hint leaves the compacted transcript intact; final dispatch preflight still
/// checks that transcript and refuses an irreducible oversized request.
#[allow(clippy::too_many_arguments)]
pub(super) fn apply_post_compaction_continuation(
    worktree_session: Option<&crate::worktree_adoption::WorktreeSession>,
    messages: &mut Vec<serde_json::Value>,
    narration_nudges: &mut usize,
    action: CompressAction,
    step_ledger: Option<&dyn scheduled::StepLedger>,
    prompt_context: prompt_read::PromptReadContext<'_>,
    exposure: &tools::ExposureSettings,
    enabled_mid_turn: bool,
    admit: impl FnOnce(&[serde_json::Value]) -> bool,
) {
    if !matches!(
        action,
        CompressAction::Summarized | CompressAction::StaticFallback
    ) {
        return;
    }
    // A stopped planner must retain the outcome even on its first round.
    // It has no mandate to resume work and gets no action nudge.
    if shepherd::restore_stopped_return(messages, prompt_context) || !enabled_mid_turn {
        return;
    }
    *narration_nudges = 0;
    // Prepare without mutating the transcript. Preserve the existing
    // continuation classification; all other messages stay byte-identical.
    let mut candidate = messages.clone();
    candidate.retain(|m| !compress::is_continuation_message(m));
    candidate.push(serde_json::json!({
        "role": "user",
        "content": post_compaction_continuation(worktree_session, step_ledger, prompt_context, exposure),
    }));
    if admit(&candidate) {
        *messages = candidate;
    }
}

/// The stronger corrective for the second and later narration nudges
/// (`[tui] narration_nudge_cap` > 1). The generic first nudge already failed
/// to convert intent into action, so this one is state-driven like
/// [`read_only_action_nudge`]: it names the active plan step and demands the
/// next output be a bare tool call.
pub(super) fn escalated_narration_action_nudge(
    attempt: usize,
    cap: usize,
    step_ledger: Option<&dyn scheduled::StepLedger>,
    exposure: &tools::ExposureSettings,
) -> String {
    let step_clause = active_step_description(step_ledger)
        .map(|step| format!(" Active step: '{step}'."))
        .unwrap_or_default();
    let example = visible_examples(exposure, &["read_file", "edit_file", "run_command"])
        .map(|names| format!(" (for example {names} with real arguments)"))
        .unwrap_or_default();
    workflow_guidance(
        format!(
            "Reminder {attempt}/{cap}: you again described an action without calling \
         a tool, so nothing has happened.{step_clause} Your NEXT output must be \
         exactly one tool call that starts that action{example} — no prose before it. \
         If you are blocked, state the one concrete blocker in a single \
         sentence instead of announcing more intentions."
        ),
        exposure,
    )
}

pub(super) fn stale_file_ground_truth_nudge(exposure: &tools::ExposureSettings) -> String {
    // The git probes run through run_command (or the git tool); without either
    // the model can only re-read, so the recipe says so (#2932).
    let can_probe = exposure.operator_visible("run_command") || exposure.operator_visible("git");
    let probe = if can_probe {
        "run read-only verification: git status --short, git diff -- <file>, wc -l <file>, \
         and re-read the exact target range"
    } else {
        "re-read the exact target range with the read tools you have"
    };
    let revert = if can_probe {
        "Never recommend git checkout/revert unless git diff proves unwanted changes and the \
         operator approves."
    } else {
        "Never recommend a checkout or revert unless a diff proves unwanted changes and the \
         operator approves."
    };
    workflow_guidance(
        format!(
            "You claimed the file changed under you or that your edit context is stale, \
             but you did not prove that with ground truth. Before stopping or asking the \
             operator to restore/revert anything, {probe}. If those checks do not prove an \
             actual concurrent change, continue from the verified file contents. {revert}"
        ),
        exposure,
    )
}

pub(super) fn workflow_classifier_text(
    messages: &[serde_json::Value],
    current_content: &str,
) -> String {
    let mut parts = Vec::new();
    let start = messages.len().saturating_sub(12);
    for message in &messages[start..] {
        if let Some(text) = message_text(message) {
            if !text.trim().is_empty() {
                parts.push(text);
            }
        }
    }
    if !current_content.trim().is_empty() {
        parts.push(current_content.to_string());
    }
    parts.join("\n")
}

pub(super) fn combine_nudge_hints(first: Option<&str>, second: Option<&str>) -> Option<String> {
    let text = [first, second]
        .into_iter()
        .flatten()
        .map(str::trim)
        .filter(|hint| !hint.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    (!text.is_empty()).then_some(text)
}

pub(super) fn message_text(message: &serde_json::Value) -> Option<String> {
    match message.get("content")? {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Array(parts) => {
            let text = parts
                .iter()
                .filter_map(|part| part.get("text").and_then(|text| text.as_str()))
                .collect::<Vec<_>>()
                .join("\n");
            (!text.is_empty()).then_some(text)
        }
        _ => None,
    }
}

pub(super) fn pending_plan_completion_nudge(
    step_ledger: Option<&dyn scheduled::StepLedger>,
    needs_plan_update: bool,
    workflow_hint: Option<&str>,
    exposure: &tools::ExposureSettings,
) -> Option<String> {
    let snapshot = step_ledger?.snapshot();
    let total = snapshot.steps.len();
    if total == 0 {
        return None;
    }
    let unfinished = snapshot
        .steps
        .iter()
        .filter(|s| s.status != StepStatus::Done)
        .count();
    if unfinished == 0 {
        return None;
    }
    let active = snapshot
        .steps
        .iter()
        .position(|s| s.status == StepStatus::Active)
        .or_else(|| {
            snapshot
                .steps
                .iter()
                .position(|s| s.status != StepStatus::Done)
        });
    let active_clause = active
        .map(|index| format!(" Active step {}.", index + 1))
        .unwrap_or_default();
    let step_word = if unfinished == 1 { "step" } else { "steps" };
    let workflow_clause = workflow_hint
        .map(str::trim)
        .filter(|hint| !hint.is_empty())
        .map(|hint| format!("\n\n{hint}"))
        .unwrap_or_default();
    // The plan is harness-owned either way; the tool recipe rides only when
    // the operator left update_plan visible (#2932).
    let plan_tool = exposure.operator_visible("update_plan");
    if needs_plan_update {
        let restate = if plan_tool {
            "Call update_plan now"
        } else {
            "Restate the plan now"
        };
        Some(workflow_guidance(
            format!(
                "You ended with a findings/next-steps summary while the agent-maintained, advisory plan still has \
                 {unfinished}/{total} unfinished {step_word}.{active_clause} Your summary says \
                 immediate prerequisite repair work now blocks the active step. {restate} \
                 with the full ordered plan: mark completed steps completed, make the immediate \
                 blocker repair the active step, and keep later feature work pending. Then call the \
                 next concrete tool for that active repair. Do not repeat the findings summary or \
                 claim a tool-round limit while this nudge is giving you another round.{workflow_clause}"
            ),
            exposure,
        ))
    } else {
        let mark = if plan_tool {
            "call update_plan with completed steps marked completed"
        } else {
            "restate the plan with completed steps marked completed"
        };
        Some(workflow_guidance(
            format!(
                "You ended the turn while the agent-maintained, advisory plan still has {unfinished}/{total} unfinished \
                 {step_word}.{active_clause} Either {mark}, call the next tool for the active step, \
                 or state the concrete blocker. Do not hand off by only describing remaining work."
            ),
            exposure,
        ))
    }
}

/// #1761: the loop-written messages the send after a tool round can carry.
/// Each is set when its gate would fire should this round change nothing, the
/// pricing that never under-charges.
#[derive(Clone, Copy)]
pub(super) struct NextSend {
    pub(super) steer: bool,
    pub(super) nudge: bool,
    pub(super) pointer: bool,
}

impl NextSend {
    /// The steer and the pointer as the next round's gate decides them, and a
    /// read-only nudge gated on `read_only_rounds` (the loop's own counter).
    pub(super) fn after(
        runtime: &WorkflowRuntimeState,
        read_only_rounds: usize,
        action_nudges: bool,
    ) -> Self {
        Self {
            steer: runtime.steer_due_next(action_nudges),
            nudge: action_nudges
                && read_only_rounds + 1 >= runtime.initiative.read_only_nudge_after(),
            pointer: action_nudges,
        }
    }
}

/// #1761: estimated tokens a provider loop adds to the request between a tool
/// round and its next send, priced from the code that writes them: the
/// no-progress steer, the read-only nudge and the plan re-seat pointer, each
/// only when `next` says it can come. The compaction marker is priced by
/// [`send_budget::tool_result_room`], which knows what compaction could drop.
pub(super) fn loop_added_tokens(
    next: NextSend,
    step_ledger: Option<&dyn scheduled::StepLedger>,
    exposure: &tools::ExposureSettings,
    disposition: PromptDisposition,
    estimation: crate::tokens::TokenEstimation,
) -> usize {
    let steer = next
        .steer
        .then(|| WorkflowRuntimeState::no_progress_steer(usize::MAX, disposition));
    let nudge = next
        .nudge
        .then(|| read_only_action_nudge(usize::MAX, Some(usize::MAX), step_ledger, exposure));
    let pointer = step_ledger
        .filter(|_| next.pointer)
        .and_then(|ledger| plan_reseat_pointer(ledger, exposure));
    [steer, nudge, pointer]
        .iter()
        .flatten()
        .map(|text| {
            estimate_request_tokens(
                &[serde_json::json!({"role": "user", "content": text})],
                None,
                estimation,
            )
        })
        .sum()
}

pub(super) fn read_only_action_nudge(
    read_only_rounds: usize,
    hard_rounds_remaining: Option<usize>,
    step_ledger: Option<&dyn scheduled::StepLedger>,
    exposure: &tools::ExposureSettings,
) -> String {
    // Steer toward the write tools only when the operator left them visible;
    // under `read_only` the change the model can still make is its answer.
    let act_clause = visible_examples(exposure, &["edit_file", "write_file"])
        .map(|names| format!("call {names} now"))
        .unwrap_or_else(|| "act on it now with the tools you have, or answer".to_string());
    let edit_clause = if exposure.operator_visible("edit_file") {
        " Before edit_file, read the ONE file you are about to change so old_string \
         matches exact text; never guess old_string or repeat a failed edit."
    } else {
        ""
    };
    let plan_clause = if step_ledger
        .and_then(|ledger| plan_reseat_pointer(ledger, exposure))
        .is_some()
    {
        " You have an active multi-step plan; continue the ACTIVE step when it still \
         matches the operator's request."
    } else {
        ""
    };
    // A renewable allowance is not a final deadline. For a hard bound, name
    // only later rounds: this reminder precedes the current admitted round.
    let round_clause = hard_rounds_remaining
        .map(|remaining| {
            format!(
                " After this round, at most {remaining} further tool rounds remain under the configured hard limit."
            )
        })
        .unwrap_or_default();
    if let Some(reminder) = scoped_edit_reminder(exposure) {
        if exposure.windowed_headless {
            return format!(
                "{} {reminder} Respect denials and newer instructions. Preserve completed work.{round_clause}",
                compress::LOOP_GUIDANCE_PREFIX,
            );
        }
        return workflow_guidance(
            format!("[{read_only_rounds} read-only rounds so far. {reminder}{round_clause}]"),
            exposure,
        );
    }
    if exposure.windowed_headless {
        // #1761. A long reminder could occupy the last page's entire
        // budget. Mark the short advice as replaceable loop guidance.
        return format!(
            "{} {read_only_rounds} read-only rounds so far. Follow the latest operator instruction, \
             including newer steering and stop or report-only requests. Respect denials. \
             Preserve completed work. If ready, {act_clause}. Otherwise continue or explain the blocker.{round_clause}",
            compress::LOOP_GUIDANCE_PREFIX,
        );
    }
    let permission_recovery = permission_recovery_guidance(exposure);
    workflow_guidance(
        format!(
            "[{read_only_rounds} read-only rounds so far. Stop AIMLESS exploring and start \
         making the change. This is a nudge, not a limit — you may still read, but if \
         you have enough context, {act_clause}. {permission_recovery} \
         If you truly cannot proceed yet, state the \
         exact blocker.{edit_clause}\
         {plan_clause}{round_clause}]"
        ),
        exposure,
    )
}

/// Append the memory-nudge line to the current user message — the last
/// message in the list per the memory-manager contract. Defensive fallback:
/// if the last message somehow isn't a user turn, push a standalone user
/// message instead (mirrors the read-only-rounds nudge injection).
/// Make narration nudges EPHEMERAL (#1158): remove the previously-injected
/// nudge exchange — a trailing `[assistant: narration][user: LOOP_GUIDANCE …]`
/// pair — before the loop injects the next one. Without this, a narrate →
/// nudge → narrate → nudge sequence PILES its own dithering into the
/// transcript, and the accumulated "I said I'd act, I was told to act, I said
/// I'd act…" residue is exactly what drove the model (Opus 4.8, 2026-07-14)
/// to defend its idleness ("I'm genuinely finished") and then refuse fresh
/// prompts. Keeping only the CURRENT correction means the model sees the
/// steer once, not a wall of its own hesitation. The escalation counter still
/// climbs, so the escalated wording still fires — only the stale pairs are
/// dropped. A no-op unless the tail actually is a nudge exchange.
pub(super) fn strip_trailing_nudge_exchange(messages: &mut Vec<serde_json::Value>) {
    let tail_is_nudge = messages.last().is_some_and(|m| {
        m["role"] == "user"
            && m["content"]
                .as_str()
                .is_some_and(|c| c.starts_with(compress::LOOP_GUIDANCE_PREFIX))
    });
    if tail_is_nudge {
        messages.pop(); // the LOOP_GUIDANCE nudge
        if messages.last().is_some_and(|m| m["role"] == "assistant") {
            messages.pop(); // the narration it corrected
        }
    }
}

pub(super) fn append_nudge_line(messages: &mut Vec<serde_json::Value>, line: &str) {
    match messages.last_mut() {
        Some(last) if last["role"] == "user" => {
            let cur = last["content"].as_str().unwrap_or_default();
            last["content"] = serde_json::Value::String(format!("{cur}\n\n{line}"));
        }
        _ => messages.push(serde_json::json!({"role": "user", "content": line})),
    }
}

/// Apply the same evidence and disclosure gates to every provider's FINAL
/// answer for a turn — cap-exit handoff AND normal (no-tool) finish alike
/// (#1964: this used to run only on the cap-exit path, so a normal finish —
/// including a fabricated "verified working" report — returned unannotated).
/// The Responses wire used to bypass all three checks on cap-exit even
/// though the shared summary prompt promised the workspace would be
/// verified; the same promise holds for any final answer, not just one
/// forced out by the round cap.
pub(super) fn finalize_final_text(
    text: impl Into<FinalReply>,
    workspace: &str,
    read_scope: &crate::Scope<String>,
    capability_evidence: &capability_check::Evidence,
    disclosure: Option<&crate::ocap::DisclosureFilter>,
    // #2683: HEAD captured before this turn's tool calls ran, so a
    // "committed" claim can be checked against whether HEAD actually moved.
    turn_claims: &claim_check::TurnClaims<'_>,
    verification: &self_verify::VerificationLedger,
) -> String {
    let mut reply = text.into();
    let source_draft = redact_model_facing(disclosure, reply.model.clone());
    reply.model = observed_report::assistant_prose(&source_draft);
    // Evaluate each gate against model prose only. Its appended diagnostics are
    // harness evidence, not words to attribute to the assistant.
    reply.annotation(capability_check::annotate_unobserved_probe(
        reply.model.clone(),
        capability_evidence,
    ));
    reply.annotation(turn_claims.annotate(
        reply.model.clone(),
        workspace,
        verification.claim_directories(),
        read_scope,
    ));
    reply.annotation(verification.annotate_cargo_claim(reply.model.clone()));
    reply.annotation(verification.annotate_pr_claim(reply.model.clone()));
    reply.annotation(verification.annotate_push_claim(reply.model.clone()));
    turn_claims.set_notices(workspace, read_scope, &reply.notices);
    redact_model_facing(
        disclosure,
        turn_claims.final_report(
            workspace,
            read_scope,
            &reply.model,
            &source_draft,
            disclosure,
        ),
    )
}

/// The cap-exit context threaded into a final tools-disabled summary (Step
/// 27.5): the round limit, accumulated usage, the count of failed tool calls
/// (drives honest advice), the salvaged `<plan>`/`<state>` progress, and the
/// #867 observed-paths manifest (verified paths from tool results, collected
/// before the trim could delete them).
pub(super) struct CapExit {
    pub(super) max_tool_rounds: usize,
    pub(super) accumulated: Option<crate::TokenUsage>,
    pub(super) wasted_calls: usize,
    pub(super) progress: Option<String>,
    pub(super) observed: Vec<String>,
    /// Complete-request ceiling for the final tools-disabled dispatch.
    pub(super) request_budget: Option<usize>,
    pub(super) calibration: f32,
    pub(super) estimation: crate::tokens::TokenEstimation,
    /// Ollama's request `options` (see [`ollama_options`]), repeated on every
    /// request including the tools-disabled cap exit. Ignored by OpenAI chat.
    pub(super) ollama_options: Option<serde_json::Value>,
    /// Learning evidence from fresh counts of this immutable summary request.
    /// Admission still probes anew on every attempt; this is never a count cache.
    pub(super) prompt_measurement: std::sync::Mutex<Option<context_recovery::PromptMeasurement>>,
    /// Set when the harness wrote the cap-exit text itself (#2372).
    pub(super) fell_back: std::sync::atomic::AtomicBool,
}

impl CapExit {
    pub(super) fn push_nudge(&self, messages: &mut Vec<serde_json::Value>) {
        messages.push(serde_json::json!({
            "role": "user",
            "content": cap_exit_nudge(self.max_tool_rounds, self.progress.as_deref(), &self.observed),
        }));
    }

    pub(super) fn fits(&self, messages: &[serde_json::Value], model: &str) -> bool {
        preflight_full_message_request(
            messages,
            None,
            self.request_budget,
            self.calibration,
            self.estimation,
            model,
        )
        .is_ok()
    }

    pub(super) fn fallback(&self) -> (FinalReply, bool, Option<crate::TokenUsage>) {
        self.fell_back
            .store(true, std::sync::atomic::Ordering::Relaxed);
        (
            cap_exit_fallback(
                self.max_tool_rounds,
                self.accumulated,
                self.wasted_calls,
                self.progress.as_deref(),
            ),
            false,
            self.accumulated,
        )
    }

    pub(super) fn record_measurement(
        &self,
        measurement: context_recovery::PromptMeasurement,
    ) -> anyhow::Result<()> {
        let mut observed = self
            .prompt_measurement
            .lock()
            .map_err(|_| anyhow::anyhow!("optional prompt measurement lock poisoned"))?;
        // The final request body is immutable across transport retries. Retain
        // its strongest count for learning, independent of each fresh admission.
        if observed
            .as_ref()
            .is_none_or(|previous| measurement.tokens > previous.tokens)
        {
            *observed = Some(measurement);
        }
        Ok(())
    }

    pub(super) fn learn_measurement(&self, state: &mut CompressState) -> anyhow::Result<()> {
        if let Some(measurement) = *self
            .prompt_measurement
            .lock()
            .map_err(|_| anyhow::anyhow!("optional prompt measurement lock poisoned"))?
        {
            measurement.learn(state);
        }
        Ok(())
    }

    pub(super) fn recover_rejection(
        &self,
        result: anyhow::Result<(FinalReply, bool, Option<crate::TokenUsage>)>,
        observations: &mut Option<&mut observability::SolveObservation>,
        state: &mut CompressState,
        round: usize,
        attempt: u32,
    ) -> anyhow::Result<(FinalReply, bool, Option<crate::TokenUsage>)> {
        self.learn_measurement(state)?;
        if let Err(error) = &result {
            if let Some(rejection) = error.downcast_ref::<context_recovery::OptionalRejection>() {
                context_recovery::terminal_optional(
                    observations,
                    state,
                    self.calibration,
                    round,
                    attempt,
                    rejection.estimated_tokens,
                )?;
                observability::observe_harness_reply(observations);
                return Ok(self.fallback());
            }
        }
        if self.fell_back.load(std::sync::atomic::Ordering::Relaxed) {
            observability::observe_harness_reply(observations);
        }
        result
    }

    pub(super) async fn finish<Fut>(
        &self,
        endpoint: &str,
        attempts: Option<attempt_capture::AttemptScope<'_>>,
        request: impl Fn() -> Fut,
        http_error_prefix: &str,
        estimated_tokens: usize,
        extract: impl FnOnce(serde_json::Value) -> (String, Option<crate::TokenUsage>),
    ) -> anyhow::Result<(FinalReply, bool, Option<crate::TokenUsage>)>
    where
        Fut: std::future::Future<Output = anyhow::Result<reqwest::RequestBuilder>>,
    {
        self.finish_with_decoder(
            endpoint,
            attempts,
            request,
            http_error_prefix,
            estimated_tokens,
            |bytes| Ok(serde_json::from_slice(bytes)?),
            extract,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn finish_with_decoder<Fut>(
        &self,
        endpoint: &str,
        attempts: Option<attempt_capture::AttemptScope<'_>>,
        request: impl Fn() -> Fut,
        http_error_prefix: &str,
        estimated_tokens: usize,
        decode: fn(&[u8]) -> anyhow::Result<serde_json::Value>,
        extract: impl FnOnce(serde_json::Value) -> (String, Option<crate::TokenUsage>),
    ) -> anyhow::Result<(FinalReply, bool, Option<crate::TokenUsage>)>
    where
        Fut: std::future::Future<Output = anyhow::Result<reqwest::RequestBuilder>>,
    {
        let retry = tui_retry_policy(endpoint);
        let result = dispatch_with_decoder(
            &retry,
            attempts,
            request,
            http_error_prefix,
            |_, _, _| {},
            None,
            decode,
        )
        .await;
        let result = match result {
            Err(error)
                if crate::retry::classify(&error)
                    == crate::retry::Retryability::ContextExceeded =>
            {
                return Err(error.context(context_recovery::OptionalRejection { estimated_tokens }));
            }
            other => other,
        };
        if let Err(error) = &result {
            if error.downcast_ref::<generation_bounds::Stopped>().is_some() {
                let (mut text, streamed, usage) = self.fallback();
                generation_bounds::append_notice(&mut text, error);
                return Ok((
                    text,
                    streamed,
                    merge_round_usage(usage, observability::reported_usage(error)),
                ));
            }
        }
        if let Ok((json, attempt)) = result {
            let limited = generation_bounds::output_limited(&json);
            let (content, usage) = extract(json);
            attempt_capture::complete(attempt.as_ref(), usage);
            let total = merge_round_usage(self.accumulated, usage);
            if limited {
                return Ok((
                    generation_bounds::output_limit_notice(content, usage),
                    false,
                    total,
                ));
            }
            if !content.is_empty() {
                return Ok((
                    cap_exit_model_reply(
                        self.max_tool_rounds,
                        self.accumulated,
                        &content,
                        self.progress.as_deref(),
                    ),
                    false,
                    total,
                ));
            }
        }
        // Failed or empty summaries retain only usage from preceding rounds.
        Ok(self.fallback())
    }
}
