use super::*;
use crate::flock_workspace::tests::git_repo;

// --- B2: the `newt crew` wiring ---------------------------------------

/// An in-memory config with three role backends/loadouts and one crew.
fn crew_cfg() -> Config {
    toml::from_str(
        r#"
        [[backends]]
        name = "p"
        endpoint = "http://p:11434"
        model = "planner-m"
        tiers = []
        [[backends]]
        name = "n"
        endpoint = "http://n:11434"
        model = "nav-m"
        tiers = []
        [[backends]]
        name = "t"
        endpoint = "http://t:11434"
        model = "triage-m"
        tiers = []
        [loadouts.planner]
        provider = "p"
        [loadouts.navigator]
        provider = "n"
        [loadouts.triage]
        provider = "t"
        [crews.coder]
        planner = "planner"
        navigator = "navigator"
        triage = "triage"
        "#,
    )
    .unwrap()
}

#[test]
fn resolve_crew_name_explicit_single_none_multiple() {
    let cfg = crew_cfg();
    assert_eq!(resolve_crew_name(&cfg, Some("coder")).unwrap(), "coder");
    assert_eq!(resolve_crew_name(&cfg, None).unwrap(), "coder"); // sole crew
    assert!(resolve_crew_name(&cfg, Some("ghost"))
        .unwrap_err()
        .to_string()
        .contains("no crew named 'ghost'"));
    let empty = Config::default();
    assert!(resolve_crew_name(&empty, None)
        .unwrap_err()
        .to_string()
        .contains("no crews defined"));
}

#[test]
fn model_for_role_from_provider_backend_and_missing() {
    let cfg = crew_cfg();
    assert_eq!(model_for_role(&cfg, "planner").unwrap(), "planner-m");
    assert!(model_for_role(&cfg, "ghost").is_err());
}

/// Role-aware mock: returns the canned JSON each role's prompt expects,
/// keyed by the pinned model. The planner emits an edit that creates the
/// file the verification command checks for, so the crew converges.
struct RoleMock;
#[async_trait::async_trait]
impl Dispatcher for RoleMock {
    async fn dispatch(
        &self,
        _backend: &newt_scheduler::PoolBackend,
        model: &str,
        _req: newt_scheduler::ChatRequest,
    ) -> anyhow::Result<newt_scheduler::ChatReply> {
        let content = match model {
            "nav-m" => r#"{"relevant_files": ["marker.txt"]}"#,
            "planner-m" => r#"{"edits": [{"path": "FIXED.txt", "new_content": "ok\n"}]}"#,
            "triage-m" => r#"{"summary": "missing file", "next_action": "create it"}"#,
            _ => "{}",
        };
        Ok(newt_scheduler::ChatReply {
            content: content.to_string(),
            model_id: model.to_string(),
            usage: None,
        })
    }
}

#[cfg(unix)] // the verification command is a POSIX `test -f`
#[tokio::test]
async fn crew_converges_with_a_fixing_planner() {
    // The crew verify runs CONFINED under the DenyAll egress floor. Where the
    // kernel fs fence or the net guard cannot be established the confined
    // verify fails closed (never runs the repo command unconfined) and the
    // crew cannot converge — so the convergence assertion is only meaningful
    // when both are available (in CI's workspace build they are).
    if !newt_core::confined_exec::kernel_fs_fence_available()
        || !newt_core::confined_exec::net_guard_available()
    {
        return;
    }
    let repo = git_repo();
    let cfg = crew_cfg();
    let args = CrewArgs {
        task: "make the check pass".into(),
        crew: Some("coder".into()),
        dir: Some(repo.path().to_path_buf()),
        // fails until the planner creates FIXED.txt
        test: Some("test -f FIXED.txt".into()),
        max_attempts: Some(2),
        dry_run: false,
    };
    let code = run_with(&cfg, args, &RoleMock).await.unwrap();
    assert_eq!(code, 0, "planner's edit creates FIXED.txt → verify passes");
}

#[tokio::test]
async fn crew_dry_run_resolves_without_touching_the_repo() {
    let repo = git_repo();
    let cfg = crew_cfg();
    let args = CrewArgs {
        task: "noop".into(),
        crew: Some("coder".into()),
        dir: Some(repo.path().to_path_buf()),
        test: Some("true".into()),
        max_attempts: None,
        dry_run: true,
    };
    // dry-run never builds a worktree or dispatches.
    let code = run_with(&cfg, args, &RoleMock).await.unwrap();
    assert_eq!(code, 0);
    assert!(!repo.path().join(".scratch/worktrees").exists());
}
