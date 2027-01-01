//! Tool-dispatch entry points, collaborator construction, and cancellation/display lifetime.

use crate::agentic;
use crate::agentic::artifact_read::ArtifactReadContext;
use crate::agentic::content_spill::SpillStore;
use crate::agentic::display::ToolDisplay;
use crate::agentic::git_tool::GitTool;
use crate::agentic::mcp::McpTools;
use crate::agentic::memory_fetch::MemorySource;
use crate::agentic::note_sink::NoteSink;
use crate::agentic::prompt_intake::PromptDisposition;
use crate::agentic::prompt_read::PromptReadContext;
use crate::agentic::recall::RecallSource;
use crate::agentic::tools::live_output::ToolSpinner;
use crate::agentic::tools::{execute_tool_inner, shell, tool_presentation};
use newt_policy::permissions::PermissionGate;

#[allow(clippy::too_many_arguments)]
/// The optional collaborator seams a tool dispatch may carry, bundled into ONE
/// value (reuse discipline: "prefer making a bug unrepresentable"). The
/// positional form threaded ~19 `Option` params through every facade layer —
/// and a bare-`None` run misaligned by one slot compiles fine while silently
/// disabling the wrong seam (the exact hazard hit while threading `where_is`,
/// #1285). Named fields + `..Default::default()` make that miswiring
/// impossible, and a NEW seam is one field plus its construction sites, not a
/// signature change through six layers.
///
/// `Default` uses absent collaborators and the ordinary default command budget.
#[derive(Default)]
pub(crate) struct ToolCollaborators<'a, 'gate> {
    /// Resource-only probe for the real run_command route; absent in production.
    #[cfg(test)]
    pub(crate) command_probe: Option<&'a super::command_probe::Probe>,
    pub(crate) command_budget: crate::RunCommandBudget,
    /// Broker-owned read evidence; Some(None) is an unchanged bounded wait.
    pub(crate) read_progress:
        Option<&'a std::sync::OnceLock<Option<content_addressable::RawContentId>>>,
    /// Latest completed read, retained if dispatch is interrupted mid-wait.
    pub(crate) interrupted_output: Option<std::sync::Arc<std::sync::Mutex<Option<String>>>>,
    /// Dispatch lends synchronous file searches the same latch its async wait polls.
    pub(crate) cancel: Option<&'a std::sync::atomic::AtomicBool>,
    /// Empty in legacy fixtures: use the default POSIX guidance.
    pub(crate) shell_dialect: &'static str,
    /// Turn-local pages observed after successful read authorization.
    pub(crate) read_history: Option<&'a mut super::ReadHistory>,
    /// #1761: input budget the request still has for this call's result.
    /// `None` keeps `read_file` pages at today's size.
    pub(crate) read_room: Option<super::output_budget::ReadRoom>,
    /// Call-local command default supplied by the operator, without granting authority.
    pub(crate) default_command_cwd: Option<&'a std::path::Path>,
    pub(crate) worktree_session: Option<&'a crate::worktree_adoption::WorktreeSession>,
    pub(crate) invocation: Option<&'a agentic::smart_harness::ToolInvocation<'a>>,
    pub(crate) build_check_cmd: Option<&'a str>,
    /// #1947: the turn's tool ledger, distilled — what `render_report`'s
    /// capability claims are checked against.
    ///
    /// `Option` is load-bearing and not a convenience. `None` means there is
    /// no RECORDER (eval, headless), which is not the same fact as an empty
    /// ledger; conflating them would refute every report in those tiers for
    /// a reason that has nothing to do with the report.
    pub(crate) tool_evidence: Option<&'a agentic::capability_check::Evidence>,
    /// #2905: source used to create the commit-message review reader. `None`
    /// resolves to the no-op source so unit tests never spawn git.
    pub(crate) reader_source: Option<&'static dyn crate::commit_review::ReaderSource>,
    pub(crate) note_sink: Option<&'a mut dyn NoteSink>,
    pub(crate) recall_source: Option<&'a dyn RecallSource>,
    pub(crate) memory_source: Option<&'a dyn MemorySource>,
    pub(crate) prompt_context: Option<PromptReadContext<'a>>,
    pub(crate) artifact_context: Option<ArtifactReadContext<'a>>,
    pub(crate) artifact_sink: Option<&'a dyn agentic::artifact_read::PromptArtifactSink>,
    pub(crate) permission_gate: Option<&'gate mut dyn PermissionGate>,
    pub(crate) exec_floor: Option<&'a newt_policy::caveats::Scope<String>>,
    pub(crate) git_tool: Option<&'a dyn GitTool>,
    pub(crate) scratchpad_store: Option<&'a dyn agentic::scratchpad::ScratchpadStore>,
    pub(crate) code_search: Option<agentic::semantic::CodeSearch<'a>>,
    pub(crate) where_is: Option<&'a crate::where_is::WhereIsIndex>,
    /// #1387 navigator tool context (usage/graph/project). `None` ⇒ tools degrade.
    pub(crate) nav: Option<crate::navigator::NavToolCtx<'a>>,
    pub(crate) experience_store: Option<&'a dyn agentic::experiential::ExperienceStore>,
    pub(crate) step_ledger: Option<&'a dyn agentic::scheduled::StepLedger>,
    pub(crate) devops_pane: Option<&'a agentic::DevOpsPane<'a>>,
    pub(crate) herdr_panes: Option<&'a agentic::DevOpsPane<'a>>,
    pub(crate) herding: Option<&'a agentic::flock::HerdTool<'a>>,
    pub(crate) operating_mode_control: Option<&'a dyn agentic::OperatingModeControl>,
    pub(crate) plan_mode_control: Option<&'a dyn agentic::PlanModeControl>,
    /// #2424: where `render_report` stores its draft instead of printing it
    /// while the Plan disposition is active. `None` behaves as the plain
    /// `render_report` path always has (e.g. eval/headless callers that don't
    /// wire plan mode at all).
    pub(crate) plan_draft_sink: Option<&'a dyn agentic::PlanDraftSink>,
    pub(crate) spill_store: Option<&'a dyn SpillStore>,
    pub(crate) persona_tools: Option<&'a [String]>,
    /// #2331: the turn's authorized tools whose schemas are off the wire.
    /// `None` when nothing was hidden to track (the `full` profile, or a bare
    /// dispatch).
    pub(crate) hidden_tools: Option<&'a super::HiddenTools>,
    pub(crate) live_output: Option<std::sync::Arc<dyn crate::agentic::LiveOutput>>,
    /// Optional completed spill renderer for Rich TUI interactive viewport (#1640).
    pub(crate) completed_spill_renderer:
        Option<std::sync::Arc<dyn crate::agentic::CompletedSpillRenderer>>,
    /// #2315: where a shell call records its execution class for the loop's
    /// tool-event funnel. `None` when no funnel is listening.
    pub(crate) report_capture: Option<&'a std::sync::Mutex<super::super::observed_report::Capture>>,
    pub(crate) execution: Option<&'a std::sync::OnceLock<crate::ExecOutcome>>,
    /// Comparable observations captured under the dispatcher's projected authority.
    pub(crate) workspace_change:
        Option<&'a std::sync::OnceLock<(agentic::ProgressSnapshot, agentic::ProgressSnapshot)>>,
    /// A host-approved deferred retry; independent of child output or exit status.
    pub(crate) retry_authorized: Option<&'a std::sync::OnceLock<()>>,
    /// #2741/#2769: only governed brokers supply typed publication outcomes.
    pub(crate) governed_pr: Option<&'a std::sync::OnceLock<crate::git_staging::Outcome>>,
    /// Set for governed push and merge; refusals compare only with a pinned target.
    pub(crate) governed_publication:
        Option<&'a std::sync::OnceLock<Option<agentic::PublicationRefusal>>>,
    /// Actual resolved command cwd; a locator, never new filesystem authority.
    pub(crate) command_directory: Option<&'a std::sync::OnceLock<std::path::PathBuf>>,
    /// #2551 round 2: the route the `run_command` routing site acted on,
    /// recorded here (never re-derived from a second `classify_call`) so a
    /// caller like
    /// `is_progress_verification` cannot disagree with what really ran.
    /// `classify` reads the filesystem, and the call itself can change it
    /// mid-turn — `cd target; cargo test | tail -5` on a clean checkout
    /// refuses to route at dispatch (`target/` does not exist yet), runs at
    /// the root through the confined shell, and CREATES `target/`; a
    /// second classification after the call would then route successfully
    /// and count a masked `| tail` pass as verified — exactly what #2548
    /// exists to exclude. `None` when the call never routed (stayed
    /// `Exec`) or no funnel is listening.
    pub(crate) routed_to: Option<&'a std::sync::OnceLock<(&'static str, serde_json::Value)>>,
    /// #2628: the args of the most-recently-denied `run_command` invocation.
    /// Set by the `run_command` dispatch arm when the shell returns a
    /// capability denial; taken (cleared) by the `request_permissions` arm
    /// when the operator approves, which then re-runs the command with the
    /// widened one-shot caveats so the model receives the result directly
    /// instead of a "retry" instruction.
    pub(crate) pending_rerun: Option<&'gate mut Option<super::PendingRerun>>,
}

#[allow(clippy::too_many_arguments)]
pub async fn execute_tool(
    name: &str,
    args: &serde_json::Value,
    workspace: &str,
    color: bool,
    tool_output_lines: usize,
    caveats: &newt_policy::caveats::Caveats,
    mcp: &mut dyn McpTools,
    build_check_cmd: Option<&str>,
    note_sink: Option<&mut dyn NoteSink>,
    recall_source: Option<&dyn RecallSource>,
    memory_source: Option<&dyn MemorySource>,
    permission_gate: Option<&mut dyn PermissionGate>,
    exec_floor: Option<&newt_policy::caveats::Scope<String>>,
    git_tool: Option<&dyn GitTool>,
    scratchpad_store: Option<&dyn agentic::scratchpad::ScratchpadStore>,
    code_search: Option<agentic::semantic::CodeSearch<'_>>,
    where_is: Option<&crate::where_is::WhereIsIndex>,
    experience_store: Option<&dyn agentic::experiential::ExperienceStore>,
    step_ledger: Option<&dyn agentic::scheduled::StepLedger>,
) -> String {
    // The convenience wrapper carries no offload/persona/prompt surface —
    // callers that need those seams use the wider entry points.
    let collab = ToolCollaborators {
        build_check_cmd,
        // Reborrow the invariant `&mut dyn` seams to the local region (the
        // same coercion the loop's call sites perform on ChatCtx fields).
        note_sink: note_sink.map(|s| &mut *s as &mut dyn NoteSink),
        recall_source,
        memory_source,
        permission_gate: permission_gate.map(|g| &mut *g as &mut dyn PermissionGate),
        exec_floor,
        git_tool,
        scratchpad_store,
        code_search,
        where_is,
        nav: None,
        experience_store,
        step_ledger,
        ..Default::default()
    };
    execute_tool_with_collaborators(
        name,
        args,
        workspace,
        color,
        tool_output_lines,
        caveats,
        mcp,
        collab,
        false,
        PromptDisposition::Act,
        None,
    )
    .await
    .expect("legacy dispatch has no durable completion writer")
    .expect("tool execution without a cancellation flag cannot be interrupted")
}

#[allow(clippy::too_many_arguments)]
pub async fn execute_tool_with_offload(
    name: &str,
    args: &serde_json::Value,
    workspace: &str,
    color: bool,
    tool_output_lines: usize,
    caveats: &newt_policy::caveats::Caveats,
    mcp: &mut dyn McpTools,
    build_check_cmd: Option<&str>,
    note_sink: Option<&mut dyn NoteSink>,
    recall_source: Option<&dyn RecallSource>,
    memory_source: Option<&dyn MemorySource>,
    permission_gate: Option<&mut dyn PermissionGate>,
    exec_floor: Option<&newt_policy::caveats::Scope<String>>,
    git_tool: Option<&dyn GitTool>,
    scratchpad_store: Option<&dyn agentic::scratchpad::ScratchpadStore>,
    code_search: Option<agentic::semantic::CodeSearch<'_>>,
    where_is: Option<&crate::where_is::WhereIsIndex>,
    experience_store: Option<&dyn agentic::experiential::ExperienceStore>,
    step_ledger: Option<&dyn agentic::scheduled::StepLedger>,
    tool_offload: bool,
    spill_store: Option<&dyn SpillStore>,
    persona_tools: Option<&[String]>,
) -> String {
    let collab = ToolCollaborators {
        build_check_cmd,
        // Reborrow the invariant `&mut dyn` seams to the local region (the
        // same coercion the loop's call sites perform on ChatCtx fields).
        note_sink: note_sink.map(|s| &mut *s as &mut dyn NoteSink),
        recall_source,
        memory_source,
        permission_gate: permission_gate.map(|g| &mut *g as &mut dyn PermissionGate),
        exec_floor,
        git_tool,
        scratchpad_store,
        code_search,
        where_is,
        nav: None,
        experience_store,
        step_ledger,
        spill_store,
        persona_tools,
        ..Default::default()
    };
    execute_tool_with_collaborators(
        name,
        args,
        workspace,
        color,
        tool_output_lines,
        caveats,
        mcp,
        collab,
        tool_offload,
        PromptDisposition::Act,
        None,
    )
    .await
    .expect("legacy dispatch has no durable completion writer")
    .expect("tool execution without a cancellation flag cannot be interrupted")
}

/// Prompt- and artifact-aware tool dispatcher used by inference loops.
#[allow(clippy::too_many_arguments)]
pub async fn execute_tool_with_offload_and_prompt_and_artifacts(
    name: &str,
    args: &serde_json::Value,
    workspace: &str,
    color: bool,
    tool_output_lines: usize,
    caveats: &newt_policy::caveats::Caveats,
    mcp: &mut dyn McpTools,
    build_check_cmd: Option<&str>,
    note_sink: Option<&mut dyn NoteSink>,
    recall_source: Option<&dyn RecallSource>,
    memory_source: Option<&dyn MemorySource>,
    prompt_context: Option<PromptReadContext<'_>>,
    artifact_context: Option<ArtifactReadContext<'_>>,
    artifact_sink: Option<&dyn agentic::artifact_read::PromptArtifactSink>,
    permission_gate: Option<&mut dyn PermissionGate>,
    exec_floor: Option<&newt_policy::caveats::Scope<String>>,
    git_tool: Option<&dyn GitTool>,
    scratchpad_store: Option<&dyn agentic::scratchpad::ScratchpadStore>,
    code_search: Option<agentic::semantic::CodeSearch<'_>>,
    where_is: Option<&crate::where_is::WhereIsIndex>,
    experience_store: Option<&dyn agentic::experiential::ExperienceStore>,
    step_ledger: Option<&dyn agentic::scheduled::StepLedger>,
    tool_offload: bool,
    spill_store: Option<&dyn SpillStore>,
    persona_tools: Option<&[String]>,
    disposition: PromptDisposition,
) -> String {
    let collab = ToolCollaborators {
        build_check_cmd,
        // Reborrow the invariant `&mut dyn` seams to the local region (the
        // same coercion the loop's call sites perform on ChatCtx fields).
        note_sink: note_sink.map(|s| &mut *s as &mut dyn NoteSink),
        recall_source,
        memory_source,
        prompt_context,
        artifact_context,
        artifact_sink,
        permission_gate: permission_gate.map(|g| &mut *g as &mut dyn PermissionGate),
        exec_floor,
        git_tool,
        scratchpad_store,
        code_search,
        where_is,
        nav: None,
        experience_store,
        step_ledger,
        spill_store,
        persona_tools,
        ..Default::default()
    };
    execute_tool_with_collaborators(
        name,
        args,
        workspace,
        color,
        tool_output_lines,
        caveats,
        mcp,
        collab,
        tool_offload,
        disposition,
        None,
    )
    .await
    .expect("legacy dispatch has no durable completion writer")
    .expect("tool execution without a cancellation flag cannot be interrupted")
}

/// Run one tool for a host that owns its own stdout (an MCP server): nothing
/// is printed, and success is the dispatcher's own verdict — the typed
/// outcome when one was recorded, the result prefix otherwise ([`tool_ok`]) —
/// so a refusal such as `user declined to write` is never reported as success.
pub async fn execute_tool_quiet(
    name: &str,
    args: &serde_json::Value,
    workspace: &str,
    caveats: &newt_policy::caveats::Caveats,
) -> (String, bool) {
    let slot = std::sync::OnceLock::new();
    let collab = ToolCollaborators {
        execution: Some(&slot),
        ..Default::default()
    };
    let mut display = ToolDisplay::new(std::io::sink(), false, 80, 20, false);
    let text = execute_tool_with_display_cancellable(
        &mut display,
        name,
        args,
        workspace,
        false,
        20,
        caveats,
        &mut crate::agentic::NoMcp,
        collab,
        false,
        PromptDisposition::Act,
        None,
    )
    .await
    .expect("quiet dispatch has no durable completion writer")
    .expect("tool execution without a cancellation flag cannot be interrupted");
    let ok = super::tool_ok(&text, slot.get().copied());
    (text, ok)
}

/// Cancellation-aware loop entry point — the collaborator-struct core every
/// public wrapper above flattens into. The header is written synchronously
/// before the cancel-first race begins; an already-set interrupt therefore
/// closes a complete audit block without ever polling the tool body.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn execute_tool_with_collaborators<'a>(
    name: &str,
    args: &serde_json::Value,
    workspace: &str,
    color: bool,
    tool_output_lines: usize,
    caveats: &newt_policy::caveats::Caveats,
    mcp: &mut dyn McpTools,
    collab: ToolCollaborators<'a, '_>,
    tool_offload: bool,
    disposition: PromptDisposition,
    cancel: Option<&'a std::sync::atomic::AtomicBool>,
) -> anyhow::Result<Option<String>> {
    let mut display = ToolDisplay::new(
        crate::tty::stdout(),
        color,
        agentic::display::term_cols(),
        agentic::display::spill_lines(),
        agentic::display::spill_summary(),
    );
    // Thread the completed spill renderer for Rich TUI interactive viewport (#1640)
    if let Some(ref renderer) = collab.completed_spill_renderer {
        display.set_completed_spill_renderer(renderer.clone());
    }
    execute_tool_with_display_cancellable(
        &mut display,
        name,
        args,
        workspace,
        color,
        tool_output_lines,
        caveats,
        mcp,
        collab,
        tool_offload,
        disposition,
        cancel,
    )
    .await
}

async fn wait_for_tool_cancellation(cancel: Option<&std::sync::atomic::AtomicBool>) {
    match cancel {
        None => std::future::pending::<()>().await,
        Some(flag) => {
            while !flag.load(std::sync::atomic::Ordering::Relaxed) {
                tokio::time::sleep(std::time::Duration::from_millis(15)).await;
            }
        }
    }
}

type LiveSink = std::sync::Arc<dyn agentic::LiveOutput>;

/// Choose who owns the in-flight row before starting a spinner. The guard
/// must live until just before the final display, even for a silent tool.
fn tool_feedback(
    activity: Option<LiveSink>,
    fallback: Option<LiveSink>,
    start: impl FnOnce() -> ToolSpinner,
) -> (Option<ToolSpinner>, Option<LiveSink>) {
    if activity.is_some() {
        return (None, activity);
    }
    let spinner = start();
    let live = spinner.wrap(fallback);
    (Some(spinner), live)
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn execute_tool_with_display_cancellable<'a, W: std::io::Write + Send>(
    display: &mut ToolDisplay<W>,
    name: &str,
    args: &serde_json::Value,
    workspace: &str,
    color: bool,
    tool_output_lines: usize,
    caveats: &newt_policy::caveats::Caveats,
    mcp: &mut dyn McpTools,
    collab: ToolCollaborators<'a, '_>,
    tool_offload: bool,
    disposition: PromptDisposition,
    cancel: Option<&'a std::sync::atomic::AtomicBool>,
) -> anyhow::Result<Option<String>> {
    // Check the live session before even predicting a presentation. In
    // particular, file tools cannot use a copy of a grant after revocation.
    use newt_policy::CaveatsExt as _;
    let clock = collab
        .permission_gate
        .as_deref()
        .and_then(|gate| gate.session_clock())
        .or_else(crate::session_generation::clock);
    let generation = clock.as_ref().map_or(0, |clock| clock.current());
    if !caveats.permits_generation(generation) {
        let refusal = "capability denied: the permission belongs to an expired session generation";
        display.call_for(
            collab.invocation.map(|call| call.occurrence()),
            name,
            "permission expired",
        );
        if let Some(slot) = collab
            .execution
            .or_else(|| collab.invocation.map(|call| call.execution_slot()))
        {
            let _ = slot.set(crate::ExecOutcome::Denied);
        }
        if let Some(call) = collab.invocation {
            call.observe(
                refusal,
                Some(crate::ExecOutcome::Denied),
                collab.spill_store,
            )?;
        }
        display.execution(Some(crate::ExecOutcome::Denied));
        display.result(refusal);
        return Ok(Some(refusal.into()));
    }
    // Prediction and execution share the same call-local cwd projection; the
    // original model arguments still reach the invocation/audit boundary.
    let presentation_args = shell::command_args_with_default_cwd(
        name,
        args,
        workspace,
        collab.default_command_cwd,
        collab.worktree_session,
    )
    .unwrap_or(std::borrow::Cow::Borrowed(args));
    let (presentation_name, presentation_detail) = tool_presentation(
        name,
        presentation_args.as_ref(),
        std::path::Path::new(workspace),
        &caveats.fs_read,
    );
    let invocation = collab.invocation;
    let cancelled_before_start = agentic::is_cancelled(cancel);
    display.call_for(
        invocation.map(|call| call.occurrence()),
        &presentation_name,
        &presentation_detail,
    );
    let execution = collab
        .execution
        .or_else(|| invocation.map(|call| call.execution_slot()));
    let interrupted_output = std::sync::Arc::new(std::sync::Mutex::new(None));
    let read_progress = collab.read_progress;
    let mut collab = ToolCollaborators {
        cancel,
        interrupted_output: Some(interrupted_output.clone()),
        execution,
        ..collab
    };
    let mut permission_gate = collab.permission_gate.take();
    if let Some(gate) = permission_gate.as_mut() {
        // A previous cancelled call must not annotate this call's result.
        gate.take_refusal_cause();
    }
    let spill = collab.spill_store;
    let result = {
        // #1727: when the host does not own this action, the first live
        // chunk takes over the spinner's row. Drop the guard on every path
        // before `display.result` below.
        let (_spinner, live_output) =
            tool_feedback(display.activity_stream(), collab.live_output, || {
                ToolSpinner::start(&presentation_name, color)
            });
        let collab = ToolCollaborators {
            live_output,
            permission_gate: permission_gate
                .as_mut()
                .map(|gate| &mut **gate as &mut dyn PermissionGate),
            ..collab
        };
        let execution = execute_tool_inner(
            display,
            name,
            args,
            workspace,
            color,
            tool_output_lines,
            caveats,
            mcp,
            collab,
            tool_offload,
            disposition,
        );
        let execution = agentic::shepherd::build_grant::scope_call(
            name,
            presentation_args.as_ref(),
            workspace,
            caveats,
            Box::pin(execution),
        );
        let execution = crate::session_generation::scope(clock, execution);
        tokio::pin!(execution);
        tokio::select! {
            biased;
            _ = wait_for_tool_cancellation(cancel) => {
                interrupted_output.lock().unwrap_or_else(|e| e.into_inner()).take().map(|last| {
                    if let Some(slot) = read_progress {
                        let _ = slot.set(None);
                    }
                    format!("{last}\nWait interrupted; showing the last observed checks.")
                })
            },
            // A synchronous search can observe the interrupt and return in the
            // same poll, before the timer above is polled again. Close the
            // interrupted block without recording a partial result as success.
            result = &mut execution => {
                if name == "grep" && agentic::is_cancelled(cancel) {
                    None
                } else {
                    Some(result)
                }
            },
        }
    };
    match result {
        Some(mut result) => {
            display.execution(execution.and_then(|slot| slot.get().copied()));
            if let Some(cause) = permission_gate
                .as_mut()
                .and_then(|gate| gate.take_refusal_cause())
            {
                // A pre-prompt refusal is not an operator declining the form.
                // Other tools may carry partial execution output; retain it.
                if name == "request_permissions" {
                    result.clear();
                } else {
                    result.push('\n');
                }
                result.push_str(&format!("Permission refused ({cause}); a retry or a permission request cannot override this refusal."));
            }
            let result = super::member_hook::redact_result(name, args, result);
            if let Some(invocation) = invocation {
                if let Err(error) = invocation.observe(
                    &result,
                    execution.and_then(|slot| slot.get().copied()),
                    spill,
                ) {
                    display.result(&result);
                    display.result(&format!("error: tool completion failed: {error:#}"));
                    return Err(error);
                }
            }
            display.result(&result);
            Ok(Some(result))
        }
        None => {
            // The turn is being torn down — an interactive viewport painted
            // here would outlive every dismiss hook (the provider loops
            // return immediately) and strand a dead frame above the caller's
            // interrupt notice. Static excerpt only.
            display.interrupt(cancelled_before_start);
            display.drop_completed_spill_renderer();
            let result = format!("error: {name} interrupted — tool cancelled before completion");
            display.result(&result);
            Ok(None)
        }
    }
}

#[cfg(test)]
mod stack_tests {
    use super::*;

    /// #3792. A spinner written to the same PTY as an owned action
    /// used to become a second label when a permission notice arrived.
    #[test]
    fn owned_action_never_starts_an_inline_spinner() {
        struct Sink;
        impl agentic::LiveOutput for Sink {
            fn start(&self, _: u64) {}
            fn write(&self, _: u64, _: agentic::LiveOutputStream, _: &[u8]) {}
            fn finish(&self, _: u64) {}
            fn abandon(&self, _: u64) {}
        }
        let owner: LiveSink = std::sync::Arc::new(Sink);
        let other: LiveSink = std::sync::Arc::new(Sink);
        let (guard, live) = tool_feedback(Some(owner.clone()), Some(other.clone()), || {
            panic!("duplicate tool spinner")
        });
        assert!(guard.is_none());
        assert!(std::sync::Arc::ptr_eq(&owner, &live.unwrap()));

        let (guard, live) = tool_feedback(None, Some(other.clone()), || {
            ToolSpinner::from_spinner(None)
        });
        assert!(guard.is_some());
        assert!(std::sync::Arc::ptr_eq(&other, &live.unwrap()));
    }

    /// #2831: inline tool futures overflowed the provider cancellation stack
    /// under coverage. Keep dispatch state bounded independently of tool growth.
    #[test]
    fn publish_early_dispatch_future_has_bounded_inline_state() {
        let args = serde_json::json!({});
        let caveats = crate::Caveats::top();
        let mut mcp = crate::agentic::mcp::NoMcp;
        let future = execute_tool_with_collaborators(
            "read_file",
            &args,
            ".",
            false,
            20,
            &caveats,
            &mut mcp,
            ToolCollaborators::default(),
            false,
            PromptDisposition::Act,
            None,
        );
        let size = std::mem::size_of_val(&future);
        assert!(size < 16 * 1024, "dispatch future occupies {size} bytes");
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 22:57 EST | Date: 2026-12-27
