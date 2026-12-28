//! Apply existing confined-build authority before evaluating a build-bearing
//! shell invocation. Bridle keeps the original source, argv, and pipe semantics.

#[cfg(feature = "confine")]
use super::super::content_spill::SpillStore;
#[cfg(feature = "confine")]
use super::super::display::ToolPresentation;
#[cfg(feature = "confine")]
use super::super::smart_harness::SmartHarness;
use super::shell;
#[cfg(feature = "confine")]
use super::{PermissionGate, PermissionRequest};
use crate::agentic::routing::find_build_program;
#[cfg(feature = "confine")]
use crate::confined_exec::build_tool_request;
use crate::ExecOutcome;
use newt_policy::caveats::Caveats;
use std::path::{Path, PathBuf};
#[cfg(feature = "confine")]
use std::sync::Arc;

/// Identify a build tool through the shell inspector's structural inventory. This selects
/// an existing capability; it never interprets Cargo flags or rewrites source.
#[cfg(any(test, feature = "confine"))]
pub(super) fn build_program(source: &str) -> Option<String> {
    find_build_program(source, |program, _| {
        crate::confined_exec::is_build_tool_exec(program)
    })
}

/// Select the specialized build fence independently of build-time budgeting.
#[cfg(any(test, feature = "confine"))]
pub(super) fn confined_build_program(source: &str, ocap_disabled: bool) -> Option<String> {
    // The ordinary shell path owns host execution and explicit exec floors.
    // Do not create a confined build request or scratch lease before it runs.
    (!ocap_disabled).then(|| build_program(source)).flatten()
}

/// Preserve ordinary shell source instead of translating builds to build_exec.
pub(super) fn route_for_ocap(
    decision: crate::agentic::routing::RouteDecision,
    ocap_disabled: bool,
) -> crate::agentic::routing::RouteDecision {
    use crate::agentic::routing::RouteDecision;
    match decision {
        RouteDecision::Route {
            tool: "build_exec", ..
        } if ocap_disabled => RouteDecision::Exec,
        decision => decision,
    }
}

/// Time budgets distinguish actual build work from version/help probes.
pub(super) fn has_build_work(source: &str) -> bool {
    find_build_program(source, crate::agentic::routing::is_build_work).is_some()
}

/// #2723: select the build fence from existing filesystem authority, not a
/// second workspace allowlist. Canonical containment keeps a symlink inside a
/// granted directory from authorizing an ungranted target. Build/frame approval
/// still happens below, using this same root for every part of the request.
pub(super) fn build_directory(
    workspace: &str,
    cwd: &Path,
    caveats: &Caveats,
) -> Result<(PathBuf, PathBuf), (String, ExecOutcome)> {
    let launch = Path::new(workspace).canonicalize().map_err(|error| {
        (
            format!("error: build workspace: {error}"),
            ExecOutcome::Unavailable,
        )
    })?;
    let refusal = || {
        (
            concat!(
                "capability denied: build authority requires the directory to remain inside the workspace ",
                "or an authorized write root; grant the worktree with --write <worktree> ",
                "or launch there; no command ran"
            )
            .into(),
            ExecOutcome::Denied,
        )
    };
    let cwd = shell::existing_exec_cwd(cwd)?;
    if cwd.starts_with(&launch) {
        return Ok((launch, cwd));
    }
    let root = match &caveats.fs_write {
        // The operator explicitly authorized all paths; keep this build's
        // calibrated fence narrow rather than granting the filesystem root.
        crate::Scope::All => Some(cwd.clone()),
        crate::Scope::Only(roots) => roots
            .iter()
            .filter(|root| Path::new(root).is_absolute())
            .filter_map(|root| Path::new(root).canonicalize().ok())
            .filter(|root| root.is_dir() && cwd.starts_with(root))
            .max_by_key(|root| root.components().count()),
    };
    root.map(|root| (root, cwd)).ok_or_else(refusal)
}

#[allow(clippy::too_many_arguments)]
#[cfg(feature = "confine")]
pub(super) async fn execute(
    source: &str,
    program: &str,
    cwd: &str,
    workspace: &str,
    caveats: &Caveats,
    filesystem_requests: &[PermissionRequest],
    gate: &mut Option<&mut dyn PermissionGate>,
    harness: Option<&SmartHarness>,
    tool_output_lines: usize,
    color: bool,
    tool_offload: bool,
    spill_store: Option<&dyn SpillStore>,
    live_output: Option<Arc<dyn crate::agentic::LiveOutput>>,
    presentation: &mut dyn ToolPresentation,
    command_broker: Option<Arc<dyn agent_bridle_tool_shell::CommandBroker>>,
    timeout_secs: Option<u64>,
    command_budget: crate::RunCommandBudget,
) -> (String, ExecOutcome) {
    if !crate::agentic::routing::preserves_build_environment(source) {
        return ("capability denied: build authority requires a verifiable confined environment; no command ran".into(), ExecOutcome::Denied);
    }
    // Fake build I/O before directory/toolchain discovery, grants and scratch allocation.
    #[cfg(test)]
    if super::command_probe::with_io(|probe| {
        probe
            .build
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    })
    .is_some()
    {
        return ("mock build".into(), ExecOutcome::Passed);
    }
    presentation.execution_command(source, cwd);
    if let Some(refusal) = shell::same_file_redirect_refusal(source, cwd) {
        return (refusal, ExecOutcome::Denied);
    }
    let (root, cwd) = match build_directory(workspace, Path::new(cwd), caveats) {
        Ok(directory) => directory,
        Err(refusal) => return refusal,
    };

    // The existing argv request supplies the authority, environment, and
    // scratch policy. Its argv is not executed: Brush evaluates source once.
    let request = match build_tool_request(
        &root,
        &cwd,
        program,
        std::iter::empty::<String>(),
        &caveats.net,
    )
    .with_operator_toolchains(&caveats.fs_write)
    {
        Ok(request) => request,
        Err(error) => return (error.to_string(), ExecOutcome::Denied),
    };
    let build = request.caveats();
    if let Some(harness) = harness {
        if let Err(error) = harness.validate_tool_authority(build, &root) {
            return (
                format!("Error: frame isolation: {error}"),
                ExecOutcome::Denied,
            );
        }
    }
    if !filesystem_requests
        .iter()
        .all(|declared| shell::permits_filesystem_request(build, declared))
    {
        return (
            "capability denied: declared filesystem paths exceed the confined build fence; no command ran".into(),
            ExecOutcome::Denied,
        );
    }
    if !super::build_authorized(&root, source, build, caveats, gate, None) {
        return (
            crate::agentic::shepherd::build_grant::refusal(
                &root,
                "capability denied: command requires explicit confined build authority; no command ran",
            ),
            ExecOutcome::Denied,
        );
    }

    // Never retry this source after execution: an earlier pipeline stage may
    // already have had an effect, even if a later command was denied.
    let (mut text, outcome) = match shell::dispatch_bridled_build_shell(
        source,
        &cwd,
        &request,
        live_output,
        command_broker,
        shell::command_wall(source, timeout_secs, command_budget),
    )
    .await
    {
        Ok(envelope) => shell::confined_result(
            source,
            &cwd.to_string_lossy(),
            &envelope,
            build,
            color,
            |envelope| {
                shell::shell_envelope_output(
                    envelope,
                    tool_output_lines,
                    color,
                    tool_offload,
                    spill_store,
                    Some(presentation),
                )
            },
            command_budget,
        ),
        Err(error) => (format!("error: {error}"), ExecOutcome::Unavailable),
    };
    if let Some(note) = crate::toolchains::report(request.toolchains()) {
        presentation.document(&note);
        text.push('\n');
        text.push_str(&note);
    }
    (text, outcome)
}

#[cfg(test)]
mod tests {
    use super::build_program;

    #[cfg(feature = "confine")]
    #[test]
    fn issue_3778_shell_builds_preserve_environment_grants() {
        use crate::agentic::routing::preserves_build_environment as permits;
        for source in [
            "cargo check 2>&1 | tail -20",
            "true; RUST_BACKTRACE=1 cargo test",
            "export RUST_LOG=debug; cargo check",
            "RUSTC_WRAPPER= cargo fmt",
        ] {
            assert!(permits(source), "{source}");
        }
        for name in [
            "HOME",
            "CARGO_TARGET_DIR",
            "RUSTC_WRAPPER",
            "RUSTC_WORKSPACE_WRAPPER",
            "CARGO_NET_OFFLINE",
            "LD_PRELOAD",
        ] {
            assert!(!permits(&format!("export {name}=changed")));
            assert!(!permits(&format!("true; {name}=changed true")));
        }
    }

    #[test]
    fn refused_timeout_descendants_grant_no_build_or_broker_projection() {
        use super::super::governed_command::GovernedCommand;
        for prefix in [
            "timeout -f 5",
            "timeout -p 5",
            "timeout 5 --",
            "timeout 5 '-v'",
            r"timeout 5 \-v",
            "timeout 5 @(cargo)",
            "timeout 5 {x}{cargo,}",
            "timeout 5 a=(b c)",
            r#"timeout 5 "$PROGRAM""#,
        ] {
            let source = format!("{prefix} cargo check");
            assert!(
                crate::shell_inspect::inspect_shell(&source).is_err(),
                "{source}"
            );
            assert_eq!(build_program(&source), None, "{source}");
            assert!(!super::has_build_work(&source), "{source}");
            assert_eq!(
                crate::agentic::routing::RouteTable::builtin().classify(
                    &source,
                    std::path::Path::new("."),
                    &crate::Scope::All,
                ),
                crate::agentic::routing::RouteDecision::Exec,
                "{source}",
            );
            assert!(GovernedCommand::parse(&source).is_err(), "{source}");
        }
        assert_eq!(
            build_program("timeout -- 5 cargo check").as_deref(),
            Some("cargo")
        );
    }

    #[test]
    fn build_selection_uses_executables_not_text_or_pipeline_shapes() {
        for source in [
            "cargo build --lib 2>&1 | grep error",
            "'cargo' fmt --all && printf formatted",
            "printf before; cargo check",
            "make all | grep result",
            "cd newt-core && echo before; timeout 120 cargo check 2>&1 | tail -30",
        ] {
            assert!(build_program(source).is_some(), "{source}");
        }
        for source in [
            "git status && grep cargo Cargo.toml",
            "printf 'cargo build | grep error'",
            "python -c 'print(\"cargo build\")'",
        ] {
            assert!(build_program(source).is_none(), "{source}");
        }
    }
    /// #2784: classified builds must reach the ordinary host route when OCAP
    /// is disabled, on Windows as well as Unix; confined builds retain their fence.
    #[test]
    fn disabled_ocap_builds_reach_the_portable_host_route() {
        use super::super::shell::{select_shell_route, ShellRoute};
        for source in [
            "cargo check",
            "cargo check --quiet 2>&1",
            "cargo check 2>&1 | head",
            "cd task && cargo check",
            "printf before; cargo check",
        ] {
            assert!(
                super::has_build_work(source),
                "budget classification: {source}"
            );
            assert!(
                super::confined_build_program(source, false).is_some(),
                "confined: {source}"
            );
            assert!(
                super::confined_build_program(source, true).is_none(),
                "host: {source}"
            );
            for windows in [false, true] {
                assert_eq!(
                    select_shell_route(
                        true,
                        false,
                        false,
                        true,
                        windows,
                        false,
                        true,
                        crate::ShellEngine::SafeSubset
                    ),
                    if windows {
                        ShellRoute::AmbientBrush
                    } else {
                        ShellRoute::BashSh
                    }
                );
                assert!(
                    matches!(
                        select_shell_route(
                            true,
                            false,
                            false,
                            false,
                            windows,
                            false,
                            true,
                            crate::ShellEngine::SafeSubset
                        ),
                        ShellRoute::Bridled(_)
                    ),
                    "an explicit exec floor still wins"
                );
            }
        }
    }
    /// #2784: the earlier argv build route must not bypass the host decision.
    #[test]
    fn disabled_ocap_builds_keep_original_source_at_l2() {
        use crate::agentic::routing::{RouteDecision, RouteTable};
        for source in [
            "cargo check",
            "cargo check 2>&1 | tail -5",
            "timeout 10 cargo check",
        ] {
            let decision = RouteTable::builtin().classify(
                source,
                std::path::Path::new("."),
                &crate::Scope::All,
            );
            assert!(
                matches!(
                    decision,
                    RouteDecision::Route {
                        tool: "build_exec",
                        ..
                    }
                ),
                "{source}: {decision:?}"
            );
            assert_eq!(super::route_for_ocap(decision.clone(), false), decision);
            assert_eq!(
                super::route_for_ocap(decision, true),
                RouteDecision::Exec,
                "{source}"
            );
        }
        let read = RouteDecision::Route {
            tool: "read_file",
            args: serde_json::json!({"path": "src/lib.rs"}),
        };
        assert_eq!(
            super::route_for_ocap(read.clone(), true),
            read,
            "read routing stays governed"
        );
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:03 EST | Date: 2026-12-25
