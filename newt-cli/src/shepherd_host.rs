//! Shepherd mode in newt's own program (#3370): the worktree host itself is
//! [`newt_core::agentic::shepherd::worktree_host`], so a program that embeds newt
//! can use it too.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use newt_core::agentic::flock::FlockLauncher;
use newt_core::agentic::roster::Roster;
pub use newt_core::agentic::shepherd::worktree_host::*;
use newt_core::config::BackendOverride;

mod flock;
pub use flock::FlockHost;

/// Durable sub-agents beside a session's members.
pub(crate) fn flock_launcher(
    dir: PathBuf,
    runtime: tokio::runtime::Handle,
) -> Option<Arc<dyn FlockLauncher>> {
    Some(Arc::new(FlockHost::new(dir, runtime).ok()?))
}

/// `newt member-check --probe`.
pub(crate) fn probe() -> anyhow::Result<()> {
    anyhow::ensure!(
        newt_core::confined_exec::kernel_fs_fence_available(),
        "this computer has no fence for members (it needs Landlock on Linux or Seatbelt on macOS)"
    );
    Ok(())
}

/// `newt member-check`: one check, ended early when stdin closes.
pub(crate) async fn member_check(
    cwd: &Path,
    command: &str,
    deadline: Duration,
) -> anyhow::Result<()> {
    let run = Roster::monotonic();
    let stop = Arc::clone(&run);
    // A thread, not a task: a blocked read must not hold the runtime open.
    std::thread::spawn(move || {
        let _ = std::io::copy(&mut std::io::stdin(), &mut std::io::sink());
        stop.stop_all();
    });
    let result = run_check(&cwd.canonicalize()?, command, deadline, &run).await;
    println!("{}", serde_json::to_string(&result)?);
    // Returning would wait for the executor, which waits for anything the
    // command left behind that still holds its output open.
    std::process::exit(0)
}

/// Run `plan` through shepherd members from a plain terminal: what
/// `newt plan <file> --execute` does. Each member start and end
/// is one printed line; the run's trials are appended to the operator's
/// trial file. With no session to follow, a seat that names no backend runs
/// the one this command selects (see `selected_route`).
pub async fn run_plan_shepherded(
    plan: &mut newt_core::plan::Plan,
    caveats: &newt_core::Caveats,
    cfg: &newt_core::ResolvedConfig,
    dir: PathBuf,
    default_check: Option<String>,
) -> anyhow::Result<newt_core::agentic::PlanRun> {
    use newt_core::agentic::shepherd::{persist, run_members, trials_path, Roles, ShepherdRunner};
    let tui = cfg.tui.clone().unwrap_or_default();
    let host = WorktreeHost::new(dir)?.with_default_check(default_check);
    let roster = Roster::monotonic();
    let (roles, problems) = Roles::seated(cfg).map_err(anyhow::Error::msg)?;
    for problem in problems {
        eprintln!("shepherd role {problem}");
    }
    let session = if roles.follows_the_session() {
        selected_route(cfg, std::env::var("NEWT_DGX_MODEL").ok()).map_err(|error| {
            error
                .context("shepherd: a seat that names no backend runs the one this command selects")
        })?
    } else {
        BackendOverride::default()
    };
    let routes = roles.routes(cfg, &session).map_err(anyhow::Error::msg)?;
    let member_checks = plan.member_check_steps();
    let can_build = newt_core::agentic::shepherd::build_grant::role_allows_build(&roles.coder);
    let mut runner = ShepherdRunner::new(
        std::sync::Arc::new(host),
        roles,
        std::sync::Arc::clone(&roster),
        // `--execute` is the operator's approval.
        newt_core::agentic::Presence::Prompt,
        routes,
    );
    if let Some(attempts) = tui.shepherd_attempts {
        runner = runner.with_attempts(attempts);
    }
    // Only commands from a reviewed file or --locked-verify reach this map.
    // Show the operator exactly which commands will run.
    let checks: std::collections::BTreeMap<String, String> = plan
        .subtasks
        .iter()
        .filter_map(|subtask| Some((subtask.id.clone(), subtask.verify.clone()?)))
        .collect();
    if !checks.is_empty() {
        println!("acceptance commands this run executes, on the build lane and without network:");
        for (step, command) in &checks {
            let who = if can_build && member_checks.contains(step.as_str()) {
                "host and eligible coder"
            } else {
                "host only"
            };
            println!("  {step} ({who}): {command:?}");
        }
        runner = runner.with_approved_checks(checks);
    }
    // The terminal's interrupt becomes the run's own stop, so members and a
    // running acceptance command end through the host and the trials below
    // are still written. A second interrupt ends this process outright.
    let interrupted = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = std::sync::Arc::clone(&interrupted);
    let listen = tokio::spawn(async move {
        while tokio::signal::ctrl_c().await.is_ok() {
            if flag.swap(true, std::sync::atomic::Ordering::SeqCst) {
                std::process::exit(130);
            }
        }
    });
    let run = run_members(plan, caveats, &runner, &roster, &interrupted, &mut |said| {
        println!("  {}", said.line);
    })
    .await;
    listen.abort();
    if let Some(path) = trials_path() {
        if let Err(error) = persist(&runner.trials().0, &path) {
            eprintln!("shepherd: the run's trials were not saved: {error}");
        }
    }
    Ok(run)
}

/// What a seat that names no backend runs on when no session is running:
/// the backend this command selects, by the rule `newt headless` follows,
/// on `model` (an exported `NEWT_DGX_MODEL`) or else that backend's own,
/// told as [`ResolvedConfig::member_route`](newt_core::ResolvedConfig::member_route)
/// says it: by name, with this command's `--backend-*` flags where they
/// shaped it.
///
/// # Errors
/// A selection `newt headless` refuses (embedded, a provider, unknown,
/// unroutable, none), one with no model to run, or a request a member could
/// not be told as this command has it.
fn selected_route(
    cfg: &newt_core::ResolvedConfig,
    model: Option<String>,
) -> anyhow::Result<BackendOverride> {
    let picked = crate::headless::pick_backend(cfg)?;
    let model = model
        .map(|model| model.trim().to_string())
        .filter(|model| !model.is_empty())
        .or_else(|| picked.backend.effective_model().map(str::to_string))
        .ok_or_else(|| {
            anyhow::anyhow!(
                "backend `{}` has no model (set `model =` in its [[backends]] entry, \
                 pass --backend-model, or export NEWT_DGX_MODEL)",
                picked.backend.name
            )
        })?;
    cfg.member_route(&picked, Some(model))
        .map_err(anyhow::Error::msg)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// With no session to follow, a seat that names no backend runs the
    /// backend the command selects, by `newt headless`'s own rule, on the
    /// exported model or else that backend's own: told by name, with this
    /// command's own flags where they shaped it. One a member could not run
    /// is refused here, before any member starts, and never replaced.
    #[test]
    fn with_no_session_a_following_member_runs_the_backend_the_command_selects() {
        let _guard = newt_core::test_guard::GlobalSettingsGuard::acquire();
        // SAFETY: guard held; restored on drop.
        unsafe { std::env::remove_var("NEWT_PROVIDER") };
        let selects = |backend: newt_core::BackendConfig, model: Option<&str>| {
            let cfg = newt_core::Config {
                backends: vec![backend],
                ..Default::default()
            };
            selected_route(
                &newt_core::ResolvedConfig::unrequested(cfg),
                model.map(str::to_string),
            )
        };
        let hosted = newt_core::BackendConfig {
            name: "hosted".into(),
            endpoint: "https://hosted.example".into(),
            model: Some("big".into()),
            api_key_env: Some("HOSTED_KEY".into()),
            card: Some("declared".into()),
            ..Default::default()
        };
        // The member reads the endpoint, key source and card from the config
        // it resolves too: a declared card is never said back as a rebind.
        assert_eq!(
            selects(hosted.clone(), None).unwrap(),
            BackendOverride {
                name: Some("hosted".into()),
                model: Some("big".into()),
                ..BackendOverride::default()
            }
        );
        // The command's own `--backend-*` flags reach the member as given.
        let flags = BackendOverride {
            endpoint: Some("http://vllm:8000/v1".into()),
            model: Some("qwen3".into()),
            card: Some("team-reasoner".into()),
            serving: Some(newt_core::config::Serving::Instance),
            ..BackendOverride::default()
        };
        let requested = newt_core::ResolvedConfig::assemble_for_test(
            newt_core::Config {
                backends: vec![hosted.clone()],
                ..Default::default()
            },
            &[],
            Some(flags.clone()),
        )
        .unwrap();
        assert_eq!(
            selected_route(&requested, None).unwrap(),
            BackendOverride {
                name: Some("cli".into()),
                ..flags
            }
        );
        // Their card is bound to their model: a member told another would
        // bind it there, so that is refused rather than said.
        let refused = selected_route(&requested, Some("small".into())).unwrap_err();
        assert!(
            refused
                .to_string()
                .contains("`--backend-card team-reasoner` is bound to `qwen3`"),
            "{refused}"
        );
        assert_eq!(
            selects(hosted.clone(), Some(" small "))
                .unwrap()
                .model
                .as_deref(),
            Some("small")
        );
        let no_model = newt_core::BackendConfig {
            model: None,
            ..hosted.clone()
        };
        let refused = selects(no_model, Some(" ")).unwrap_err().to_string();
        assert!(refused.contains("`hosted` has no model"), "{refused}");
        let embedded = newt_core::BackendConfig {
            name: "emb".into(),
            model_path: Some("/models/x.gguf".into()),
            kind: Some(newt_core::BackendKind::Embedded),
            ..Default::default()
        };
        let refused = selects(embedded, None).unwrap_err().to_string();
        assert!(refused.contains("HTTP backends only"), "{refused}");
        // SAFETY: guard held; restored on drop.
        unsafe { std::env::set_var("NEWT_PROVIDER", "ghost") };
        let refused = selects(hosted, None).unwrap_err().to_string();
        assert!(refused.contains("`ghost`"), "{refused}");
    }
}
