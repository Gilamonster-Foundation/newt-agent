//! Transitional native Git checks, not a replacement for a repository broker.
//! Keep the caller's shell source unchanged and preserve the embedded adapter's
//! destructive-operation confirmations while the command interface migrates.

pub(super) mod fetch;
#[cfg(unix)]
mod gh_http;
pub(super) mod gh_issue;
pub(in crate::agentic) mod gh_merge;
pub(super) mod gh_read;
mod push_failure;
pub(super) mod read_loop;
mod remote_delete;
use push_failure::classify_failure;

use super::git_words::{
    bare_git_invocations, git_verb_in, invocation, is_gh, is_git, literal, name_it_literally,
    unresolved,
};
use super::governed_command::GovernedCommand;
use super::{DenialKind, PermissionDecision, PermissionGate, PermissionRequest};
use crate::git_caveats::GitCaveats;
use crate::shell_inspect::{inspect_shell, ShellInspection};
use newt_policy::caveats::{Caveats, CaveatsExt};
use std::path::{Path, PathBuf};

pub(super) fn preflight(
    source: &str,
    cwd: &Path,
    caveats: &Caveats,
    gate: &mut Option<&mut dyn PermissionGate>,
    native_commit_broker: bool,
) -> Result<(), String> {
    let inspection = match inspect_shell(source) {
        Ok(inspection) => inspection,
        // The shell inspector cannot see into xargs, sh -c, env and the like, so a delete
        // behind one would run without the confirmation below. Refuse it.
        Err(_) if hides_git_delete(source) => {
            if source.split_whitespace().next() == Some("for") {
                return Err(format!("refused: {agent} could not verify the Git operations in this loop. Run the Git commands separately with literal directories and arguments for review.", agent = crate::build_info::agent_name()));
            }
            return Err(format!(
                "refused: this command uses a program {agent} cannot see into (xargs, \
                 env, nice), so {agent} cannot show the operator what its git command \
                 destroys. {hint}",
                agent = crate::build_info::agent_name(),
                hint = name_it_literally()
            ));
        }
        // Other interpreter/dispatcher execution remains the confined
        // executor's responsibility. Text mentioning Git is not proof of
        // execution. Descendant/dynamic ref semantics still require a
        // repository broker; this direct-command safeguard must not pretend to
        // supply one.
        Err(_) => return Ok(()),
    };
    super::git_words::check_policy_words(&inspection)?;
    let caps = GitCaveats::from_session(caveats);
    let mut destroys = Vec::new();
    inspect_commands(
        &inspection,
        true,
        cwd,
        caveats,
        &caps,
        &mut destroys,
        native_commit_broker,
    )?;
    if destroys.is_empty() {
        return Ok(());
    }
    destroys.sort_unstable();
    destroys.dedup();
    let ops = destroys.join(" and ");
    // #3117: one confirmation for the whole command. Newt cannot vouch for a
    // cd, -C, redirect or echo around a delete, so the operator sees all of it,
    // and where it runs: a leading `cd` has already become `cwd`.
    let Some(gate) = gate.as_deref_mut() else {
        return Err(format!(
            "refused: git {ops} needs an operator to confirm it, and none is available"
        ));
    };
    let mut subject = format!("{source}\n(run in {})", cwd.display());
    if destroys.contains(&"worktree-prune") {
        subject.push_str(&prune_listing(cwd));
    }
    if super::git_data_loss_confirmed(gate, &destroys, &subject) {
        Ok(())
    } else {
        Err(format!("refused: the operator declined git {ops}"))
    }
}

/// What the host's own `git worktree prune --dry-run --verbose` would drop (#3145),
/// as lines to append to the prompt. The confined git sees only part of the
/// repository, so the operator is shown the host's list, not its own. git writes
/// the list to stderr.
fn prune_listing(cwd: &Path) -> String {
    let listed =
        crate::git_hardening::hardened_git(cwd, &["worktree", "prune", "--dry-run", "--verbose"])
            .ok()
            .and_then(|mut command| command.output().ok())
            .filter(|output| output.status.success());
    match listed {
        Some(output) => {
            let text = String::from_utf8_lossy(&output.stderr);
            let lines: Vec<&str> = text.lines().take(20).collect();
            if lines.is_empty() {
                "\n(git worktree prune would drop nothing)".to_string()
            } else {
                format!("\n(git worktree prune would drop:\n{})", lines.join("\n"))
            }
        }
        None => "\n(git could not list what a prune would drop)".to_string(),
    }
}

/// The work-destroying git ops beyond a branch or stash delete (#3145), by what the
/// command names: `worktree remove`, `worktree prune` without `--dry-run`, `reset
/// --hard`, and `clean -f` without `-n`. A tripwire on literal words, like the
/// delete checks beside it: a word it cannot read is not seen.
fn other_data_loss_op(verb: &str, args: &[String]) -> Option<&'static str> {
    let words: Vec<String> = args.iter().filter_map(|arg| literal(arg)).collect();
    match verb {
        "worktree" => match words.first().map(String::as_str) {
            Some("remove") => Some("worktree-remove"),
            Some("prune") => {
                (!has_option(&words[1..], "n", &["--dry-run"])).then_some("worktree-prune")
            }
            _ => None,
        },
        "reset" => has_option(&words, "", &["--hard"]).then_some("reset-hard"),
        "clean" => (has_option(&words, "f", &["--force"])
            && !has_option(&words, "n", &["--dry-run"]))
        .then_some("clean"),
        _ => None,
    }
}

/// Whether `source`, which the shell inspector could not inspect, runs a branch or stash
/// delete, or another work-destroying op, as a bare word, as `xargs git branch -d`
/// does. Without this,
/// `git branch --merged | xargs git branch -d` deleted `main` unasked. A
/// tripwire, not a boundary: it reads the bare words of [`bare_git_invocations`],
/// which says what that sees and what it does not.
fn hides_git_delete(source: &str) -> bool {
    bare_git_invocations(source).iter().any(|argv| {
        let Ok((verb, args)) = super::git_words::policy_invocation(argv) else {
            return true;
        };
        other_data_loss_op(&verb, args).is_some()
            || match verb.as_str() {
                "branch" => has_option(args, "dD", &["--delete"]),
                "stash" => args
                    .first()
                    .is_some_and(|action| matches!(action.as_str(), "drop" | "clear")),
                _ => false,
            }
    })
}

/// Git verbs that read from a remote. Pure data: a three-Cs candidate for the
/// tooling packs once a second forge CLI needs the same prompt.
const NETWORK_READ_VERBS: &[&str] = &["fetch", "pull", "clone", "ls-remote"];

/// Git's own http(s) transport helpers, from the exec-path the host git
/// reports, each passing the broker's trust predicate (never model-writable).
/// Empty when git, its exec-path, or a helper cannot be established.
fn http_transport_helpers(caveats: &Caveats) -> Vec<String> {
    crate::git_staging::TrustContext::bind(&caveats.fs_write)
        .and_then(crate::git_staging::TrustedTools::authenticate)
        .map(|tools| tools.http_transport_helpers())
        .unwrap_or_default()
}

/// A confined shell child has no network unless the session's `net` is `All`:
/// a host allowlist cannot be bound to a spawn (`caveats::spawn_net_scope`),
/// and the kernel's refusal is not a structured denial, so nothing prompts
/// and the model sees only Git's own transport error. For a command that runs
/// a [`NETWORK_READ_VERBS`] verb, ask the operator for this ONE command's
/// egress up front and return the caveats to dispatch it under.
///
/// `Ok(None)` leaves the dispatch unchanged: `net` is already `All`, the
/// command reads no remote, or no operator is present (headless runs as
/// before). A declined prompt refuses the command rather than running it into
/// the fence.
#[cfg(test)]
fn approve_network_read(
    source: &str,
    caveats: &Caveats,
    gate: &mut Option<&mut dyn PermissionGate>,
) -> Result<Option<Caveats>, String> {
    approve_network_read_with(source, caveats, gate, || http_transport_helpers(caveats))
}

fn approve_network_read_with(
    source: &str,
    caveats: &Caveats,
    gate: &mut Option<&mut dyn PermissionGate>,
    helpers: impl FnOnce() -> Vec<String>,
) -> Result<Option<Caveats>, String> {
    if caveats.net == crate::Scope::All {
        return Ok(None);
    }
    let (Some(verb), Some(gate)) = (git_verb_in(source, NETWORK_READ_VERBS), gate.as_deref_mut())
    else {
        return Ok(None);
    };
    let mut prepared = Caveats {
        net: crate::Scope::All,
        ..caveats.clone()
    };
    let request = PermissionRequest {
        tool: "run_command".into(),
        kind: DenialKind::Net,
        target: format!("all destinations for one git {verb}"),
        reason: format!(
            "Run `{source}` once with network access. A shell command cannot be held to a host \
             allowlist: this ONE command gets unrestricted network egress and may run Git's own \
             http(s) transport helper, with every other limit unchanged. SSH remotes stay \
             disabled. This does NOT grant network access to later commands or the session."
        ),
        harness_bound: true,
    };
    match gate.ask_dependency_fetch(&prepared, &request) {
        PermissionDecision::Allow(granted)
            if prepared.leq_at(&granted, crate::session_generation::current()) =>
        {
            prepared = prepared.meet(&granted);
            // Only consent can reach discovery's host subprocess, and discovery
            // authenticates Git before its first exec. The prompt covers Git's
            // http(s) helpers; SSH hardening is unchanged.
            if let crate::Scope::Only(exec) = &mut prepared.exec {
                exec.extend(helpers());
                // The exact helper paths were unknown before consent. Reuse the
                // non-interactive gate refresh to enforce preset/delegation bounds
                // on them, retaining only this invocation's prepared authority.
                if !matches!(gate.refresh_caveats(&prepared), PermissionDecision::Allow(bounded) if prepared.leq_at(&bounded,crate::session_generation::current()))
                {
                    return Err("denied: Git transport helpers exceed the session's authority ceiling. No network command ran.".into());
                }
            }
            Ok(Some(prepared))
        }
        _ => Err(format!(
            "denied: network access for this `git {verb}` was not granted: the operator declined \
             it, no operator could be asked, or the session's authority ceiling forbids it. No \
             command ran. Do not retry it; take a different approach."
        )),
    }
}

/// The model's next move after a denial is `request_permissions`, and no grant lifts
/// this one: the operator was prompted, allowed exec for `git`, and the retry was
/// denied again (#3750).
const FETCH_NEEDS_THE_OPERATOR: &str = "capability denied: `git fetch` is unavailable while Git metadata is read-only. Calling request_permissions will not help. Ask the operator to run the fetch, for example `! git fetch <remote>`, then retry the task. No command ran and no network approval was requested.";

#[cfg(test)]
#[test]
fn the_read_only_fetch_denial_rules_out_a_permission_request() {
    assert!(FETCH_NEEDS_THE_OPERATOR.contains("request_permissions will not help"));
    assert!(FETCH_NEEDS_THE_OPERATOR.contains("Ask the operator to run the fetch"));
}

/// Shared dispatch boundary: a broker refusal falls through only to the same
/// consent-first network-read path used by pull, clone and ls-remote.
pub(super) fn dispatch_network_read(
    source: &str,
    cwd: &Path,
    caveats: &Caveats,
    gate: &mut Option<&mut dyn PermissionGate>,
) -> std::ops::ControlFlow<String, Option<Caveats>> {
    if git_verb_in(source, &["fetch"]).is_some() {
        if let Ok((common, admin)) = crate::git_staging::HeldRoots::bind(&caveats.fs_read)
            .and_then(|held| crate::git_staging::discover_git_dirs(cwd, &held))
        {
            if [&common, &admin].iter().any(|dir| {
                !newt_policy::caveats::permits_path(&caveats.fs_write, &dir.to_string_lossy())
            }) {
                return std::ops::ControlFlow::Break(FETCH_NEEDS_THE_OPERATOR.into());
            }
        }
    }
    dispatch_network_read_with(
        source,
        caveats,
        gate,
        |gate| fetch::execute(source, cwd, caveats, gate),
        || http_transport_helpers(caveats),
    )
}

fn dispatch_network_read_with(
    source: &str,
    caveats: &Caveats,
    gate: &mut Option<&mut dyn PermissionGate>,
    broker: impl FnOnce(&mut Option<&mut dyn PermissionGate>) -> Option<fetch::Brokered>,
    helpers: impl FnOnce() -> Vec<String>,
) -> std::ops::ControlFlow<String, Option<Caveats>> {
    if fetch::wanted(source, caveats) {
        match broker(gate) {
            Some(fetch::Brokered::Answered(result)) => return std::ops::ControlFlow::Break(result),
            // A local-path remote reads no network: run it in the fence, no prompt.
            Some(fetch::Brokered::LocalRemote) => return std::ops::ControlFlow::Continue(None),
            None => {}
        }
    }
    match approve_network_read_with(source, caveats, gate, helpers) {
        Ok(approved) => std::ops::ControlFlow::Continue(approved),
        Err(reason) => std::ops::ControlFlow::Break(reason),
    }
}

/// issue-1188 amendment A1/A2: the exact push this broker will execute —
/// never taken verbatim from the model's argv, only VALIDATED against it. The
/// remote name is the only thing the model's command may choose; the branch
/// is always the workspace's OWN checked-out branch, resolved independently
/// (never trusted from argv), so an explicit branch/refspec operand must
/// match it exactly or the whole call is refused.
struct GovernedPush {
    delete: bool,
    dry_run: bool,
    remote: String,
    /// The destination half of `<remote> <branch>:<branch>` or `HEAD:<branch>`
    /// operand, if the model's command supplied one — never used to BUILD
    /// the eventual refspec (that is always the workspace's own resolved
    /// branch, fully qualified), only to verify the model's operand actually
    /// names that same branch (issue-1188 review #2641, finding 2: a
    /// `git push origin other:other` must not silently push the current
    /// branch under a name the model never asked for).
    requested_branch: Option<String>,
}

fn parse_governed_push(argv: &[String]) -> Result<GovernedPush, String> {
    let (verb, args, same_repository) = invocation(argv)?;
    if !argv.first().is_some_and(|a| is_git(a)) || verb != "push" {
        return Err(unresolved("not a `git push` invocation"));
    }
    if !same_repository {
        return Err(unresolved(
            "`-C`/`--git-dir`/`--work-tree` on a governed push",
        ));
    }
    // Match before dropping upstream and dry-run flags. A malformed
    // deletion must never be interpreted as a normal push.
    if let Some(delete) = remote_delete::parse(args)? {
        return Ok(delete);
    }
    let dry_run = args.iter().any(|a| a == "--dry-run");
    // `-u` only asks Git to record an upstream. The broker pushes by URL from
    // a staging repository, so the flag selects nothing and is dropped.
    let args: Vec<_> = args
        .iter()
        .filter(|a| !matches!(a.as_str(), "--dry-run" | "-u" | "--set-upstream"))
        .cloned()
        .collect();
    if args.iter().any(|a| a.starts_with('-')) {
        return Err(unresolved(
            "a governed push accepts no flags except --dry-run and -u (no --force, --all, --mirror, --tags, …)",
        ));
    }
    match args.len() {
        0 => Ok(GovernedPush {
            delete: false,
            dry_run,
            remote: "origin".to_string(),
            requested_branch: None,
        }),
        1 => Ok(GovernedPush {
            delete: false,
            dry_run,
            remote: args[0].clone(),
            requested_branch: None,
        }),
        2 => {
            let remote = args[0].clone();
            let refspec = &args[1];
            let (src, dst) = refspec.split_once(':').unwrap_or((refspec, refspec));
            if src != dst && src != "HEAD" {
                return Err(unresolved(
                    "a governed push only pushes a branch to its own name",
                ));
            }
            Ok(GovernedPush {
                delete: false,
                dry_run,
                remote,
                requested_branch: Some(dst.strip_prefix("refs/heads/").unwrap_or(dst).to_string()),
            })
        }
        _ => Err(unresolved("unsupported governed push form")),
    }
}

/// issue-1188 #2641 design round 4: execute a governed `git push` through the
/// staging-repo broker (`crate::git_staging`). The repository's pre-push hook
/// runs in the confined shell before any host-side staging or publication.
/// `cwd` is the resolved directory the model's `run_command` targeted (after
/// any folded leading `cd`).
///
/// F6: raw child output and refusal details can contain operator config and
/// are dropped, except for the confined repository hook's failure diagnostics.
/// #2719 adds only harness-authored syntax/permission guidance
/// to the fixed outcome and interprets validated presentation wrappers in
/// process. No model-supplied shell is executed by this host-side broker.
///
/// [`Unavailable`]: crate::git_staging::Unavailable
/// [`Outcome`]: crate::git_staging::Outcome
pub(super) async fn execute_governed_push(
    source: &str,
    cwd: &Path,
    caveats: &Caveats,
    gate: &mut Option<&mut dyn PermissionGate>,
    observed: Option<&std::sync::OnceLock<crate::git_staging::Outcome>>,
    refusal: Option<&std::sync::OnceLock<Option<crate::agentic::PublicationRefusal>>>,
    wall: std::time::Duration,
) -> (String, crate::ExecOutcome) {
    use crate::ExecOutcome::{Denied, Failed, Passed, Unavailable};

    #[cfg(test)]
    if let Ok((oid, branch, timed_out)) = PUSH_FIXTURE.try_with(|calls| {
        calls
            .borrow_mut()
            .next()
            .expect("unexpected push in fixture")
    }) {
        let command = GovernedCommand::parse(source).unwrap();
        let hook = Ok(
            serde_json::json!({"exit_code":1, "timed_out":timed_out, "stderr":format!("fixture check failed for {source}")}),
        );
        let error = after_pre_push(hook, || panic!("refused hook staged")).unwrap_err();
        return pre_push_refused(
            &command,
            false,
            ("owner", "repo", branch, oid),
            cwd,
            refusal,
            error,
        );
    }
    if let Err(unavailable) = broker_available(caveats) {
        return (
            format!("{unavailable}. {}", remote_delete::retry(source)),
            Unavailable,
        );
    }
    let command = match GovernedCommand::parse(source) {
        Ok(command) => command,
        Err(reason) => {
            return (
                format!("refused: {reason}. {}", remote_delete::retry(source)),
                Denied,
            )
        }
    };
    // These parser errors contain only harness-authored text, never config or
    // child diagnostics. Do not collapse an actionable syntax error into F6.
    let request = match parse_governed_push(&command.argv) {
        Ok(request) => request,
        Err(reason) => {
            return (
                format!("{reason}. {}", remote_delete::retry(source)),
                Denied,
            )
        }
    };
    if request.delete
        && !gate
            .as_deref()
            .is_some_and(|g| g.requires_publication_review())
    {
        return (command.render("refused: remote branch deletion requires an interactive operator. No deletion was attempted.".into(), false), Denied);
    }
    // The read roots are bound ONCE, before planning, and the same held
    // handles serve planning reads and the confined copy's admission.
    let planned = (|| {
        let held = crate::git_staging::HeldRoots::bind(&caveats.fs_read)?;
        let plan = plan_governed_push(source, cwd, caveats, gate, &held)?;
        held.verify_identities()?;
        Ok::<_, crate::git_staging::Refusal>((held, plan))
    })();
    let (held, plan) = match planned {
        Ok(planned) => planned,
        Err(error) => {
            return (
                render_governed_result(
                    &command,
                    Err(error),
                    if request.delete {
                        remote_delete::USAGE
                    } else {
                        PUSH_RETRY
                    },
                ),
                Denied,
            )
        }
    };
    let target = (
        plan.owner.as_str(),
        plan.name.as_str(),
        plan.branch.as_str(),
        plan.oid.as_str(),
    );
    let hook_wall = pre_push_wall(wall);
    if let Err((mut message, outcome)) = after_pre_push(
        run_pre_push(&plan, cwd, caveats, gate, &held, hook_wall).await,
        || (),
    ) {
        if plan.delete {
            return (command.render(message, false), outcome);
        }
        if let Some(advice) = own_guard_advice(outcome, hook_wall) {
            message.push('\n');
            message.push_str(&advice);
        }
        return pre_push_refused(
            &command,
            plan.dry_run,
            target,
            &plan.worktree,
            refusal,
            (message, outcome),
        );
    }
    if plan.delete {
        return remote_delete::execute(&command, &plan, gate, observed);
    }
    if !plan.dry_run {
        if let Some(operator) = gate
            .as_deref_mut()
            .filter(|g| g.requires_publication_review())
        {
            let history = gh_read::push_context(&plan, caveats).await;
            let question = format!(
                "Push this commit to github.com/{}/{}?\n\n    Branch  {:?}\n    Commit  {}\n    {history}",
                plan.owner, plan.name, plan.branch, plan.oid
            );
            if !gh_merge::confirm(operator, &question) {
                return publication_declined(&command, "the push");
            }
        }
    }
    let result = run_staged_push(&plan, caveats, &held);
    if let (Some(slot), Ok(outcome)) = (observed, &result) {
        let _ = slot.set(outcome.clone());
    }
    let outcome = match &result {
        Err(error) => {
            if let Some(reason) = error.safe_reason {
                record_push_refusal(refusal, plan.dry_run, target, None, reason);
            }
            Denied
        }
        Ok(crate::git_staging::Outcome::Failed { .. }) => Failed,
        Ok(_) => Passed,
    };
    (
        render_governed_result(&command, result, PUSH_RETRY),
        outcome,
    )
}

fn pre_push_refused(
    command: &GovernedCommand,
    dry_run: bool,
    target: (&str, &str, &str, &str),
    worktree: &Path,
    refusal: Option<&std::sync::OnceLock<Option<crate::agentic::PublicationRefusal>>>,
    (message, outcome): (String, crate::ExecOutcome),
) -> (String, crate::ExecOutcome) {
    let reason = match outcome {
        crate::ExecOutcome::TimedOut => {
            "pre-push hook refused: configured command deadline expired"
        }
        crate::ExecOutcome::Denied => "pre-push hook refused: confined execution denied",
        crate::ExecOutcome::Unavailable => "pre-push hook refused: hook execution unavailable",
        _ => "pre-push hook refused",
    };
    record_push_refusal(refusal, dry_run, target, Some(worktree), reason);
    (command.render(message, false), outcome)
}

fn record_push_refusal(
    slot: Option<&std::sync::OnceLock<Option<crate::agentic::PublicationRefusal>>>,
    dry_run: bool,
    (owner, repo, branch, oid): (&str, &str, &str, &str),
    worktree: Option<&Path>,
    reason: &'static str,
) {
    if let Some(slot) = slot {
        let operation = if dry_run {
            "git push --dry-run"
        } else {
            "git push"
        };
        // The verified plan pins the commit and remote ref. Neither the
        // model's argv nor untrusted hook output proves refusal identity.
        // Staging acts on the pinned commit. A local hook also depends on
        // the discovered worktree, which can move without changing that pin.
        let _ = slot.set(crate::agentic::PublicationRefusal::new(
            operation,
            (
                owner.to_ascii_lowercase(),
                repo.to_ascii_lowercase(),
                branch,
                oid,
                worktree.map(|root| root.as_os_str().as_encoded_bytes()),
            ),
            reason,
            crate::TurnEndReason::RepeatedPushRefusal,
        ));
    }
}

#[cfg(test)]
type PushFixture = std::cell::RefCell<std::vec::IntoIter<(&'static str, &'static str, bool)>>;

#[cfg(test)]
tokio::task_local! {
    pub(in crate::agentic) static PUSH_FIXTURE: PushFixture;
}

/// The pre-push hook's time limit. An explicit per-call hang guard is kept:
/// `timeout_secs: 1` ends a hook that hangs after one second (the real-tier
/// contract, `native_git_broker_pipeline/pre_push.rs`). The one exception is a
/// request at the cap. `timeout_secs` cannot exceed
/// `RunCommandBudget::MAX_SECS`, so a model that asks for the longest time it
/// is offered is asking for time, not for a guard, and used to get a SHORTER
/// hook than one that asked for nothing. That request gets the build budget.
/// What a push is told when its own `timeout_secs` ended the hook. Live, a
/// model set 120 seconds on a push whose hook builds from cold; told only
/// "Configured command deadline expired", it tried 290, was refused again, and
/// the session stopped. The hook had not failed, and the remedy is to ask for
/// no time limit at all, which nothing said. `None` when the hook ran out the
/// whole build budget, or was refused for any other reason.
fn own_guard_advice(outcome: crate::ExecOutcome, hook_wall: std::time::Duration) -> Option<String> {
    let budget = super::shell::LIFECYCLE_BUILD_TIMEOUT;
    (outcome == crate::ExecOutcome::TimedOut && hook_wall < budget).then(|| {
        format!(
            "The hook did not fail: this push's own timeout_secs ({} s) ended it before it \
             finished. Run the same push again without timeout_secs, and the hook has up to {} \
             minutes.",
            hook_wall.as_secs(),
            budget.as_secs() / 60
        )
    })
}

fn pre_push_wall(command_wall: std::time::Duration) -> std::time::Duration {
    if command_wall >= std::time::Duration::from_secs(crate::RunCommandBudget::MAX_SECS) {
        command_wall.max(super::shell::LIFECYCLE_BUILD_TIMEOUT)
    } else {
        command_wall
    }
}

async fn run_pre_push(
    plan: &GovernedPushPlan,
    cwd: &Path,
    caveats: &Caveats,
    gate: &mut Option<&mut dyn PermissionGate>,
    held: &crate::git_staging::HeldRoots,
    wall: std::time::Duration,
) -> agent_bridle::ToolResult<serde_json::Value> {
    let (root, common, admin) = crate::git_staging::discover_worktree(cwd, held)
        .map_err(|error| agent_bridle::ToolError::denied(error.to_string()))?;
    let (root, cwd) = super::build_shell::build_directory(&root.to_string_lossy(), cwd, caveats)
        .map_err(|(reason, _)| agent_bridle::ToolError::denied(reason))?;
    let cmd = format!(
        "git hook run pre-push -- {} {}",
        newt_mcp_config::mcp::shell_quote_arg(&plan.remote),
        newt_mcp_config::mcp::shell_quote_arg(&plan.url)
    );
    // A repository hook is build code: use the existing Build fence, including
    // its private environment and scratch. Publication consent never grants it network.
    let request = crate::confined_exec::build_tool_request(
        &root,
        &cwd,
        "git",
        std::iter::empty::<String>(),
        &crate::Scope::none(),
    )
    .with_operator_toolchains(&caveats.fs_write)
    .map_err(|e| agent_bridle::ToolError::denied(e.to_string()))?;
    // Planning uses the session's read roots. A build only inherits external
    // Git metadata bound at bootstrap/adoption. A parent session can otherwise
    // plan a sibling checkout's push and then fail Git's first repository probe.
    let reads = request.spawn_caveats(&[]).fs_read;
    if [&common, &admin]
        .iter()
        .any(|dir| !newt_policy::caveats::covers_path(&reads, &dir.to_string_lossy()))
    {
        return Err(agent_bridle::ToolError::denied(
            format!("the pre-push build cannot read the checkout's Git metadata; start {title} in the linked worktree and retry; no hook ran", title = crate::build_info::agent_title()),
        ));
    }
    if !super::build_authorized(
        &root,
        &cmd,
        request.caveats(),
        caveats,
        gate,
        Some("the repository pre-push hook runs build checks"),
    ) {
        return Err(agent_bridle::ToolError::denied(
            "pre-push requires explicit confined build authority; no hook ran",
        ));
    }
    // Pre-push needs only one-way input, never a signing or publication
    // callback. On macOS keep the ordinary offline Build worker and give
    // native Git the approved ref line without delegating a broker socket.
    if cfg!(target_os = "macos") || plan.delete {
        use agent_bridle::ToolError;
        use newt_mcp_config::mcp::shell_quote_arg;
        let input = if plan.delete {
            remote_delete::hook_input(plan)
        } else {
            let tracking = crate::git_staging::read_ref_oid(
                &common,
                &format!("refs/remotes/{}/{}", plan.remote, plan.branch),
                held,
            )
            .map_err(|_| ToolError::denied("cannot verify the pre-push tracking ref"))?;
            crate::native_git_broker::pre_push_input(&plan.branch, &plan.oid, tracking.as_deref())
                .map_err(ToolError::denied)?
        };
        let git = plan
            .tools
            .git_path()
            .to_str()
            .ok_or_else(|| ToolError::denied("non-UTF8 trusted Git path"))?;
        let source = format!(
            "printf '%s' {} | {} hook run --to-stdin=/dev/stdin \
             --ignore-missing pre-push -- {} {}",
            shell_quote_arg(&input),
            shell_quote_arg(git),
            shell_quote_arg(&plan.remote),
            shell_quote_arg(&plan.url),
        );
        return super::shell::dispatch_bridled_build_shell(
            &source, &cwd, &request, None, None, None, wall,
        )
        .await;
    }
    let broker =
        crate::native_git_broker::NativeGitBroker::pre_push(plan.branch.clone(), plan.oid.clone())
            .map_err(agent_bridle::ToolError::denied)?;
    super::shell::dispatch_bridled_build_shell(&cmd, &cwd, &request, None, None, Some(broker), wall)
        .await
}

/// A diagnostic hint only. Hook output never grants authority to retry.
fn reports_test_restriction(line: &str) -> bool {
    line.contains("sandbox-exec: sandbox_apply: Operation not permitted")
        || (line.contains("Failed to bind an OS port for a mock server.")
            && (line.contains("PermissionDenied") || line.contains("Permission denied")))
}

/// Keep staging unreachable for every hook failure, including missing confinement
/// or timeout. The callback is the existing staging implementation (mocked in units).
fn after_pre_push<T>(
    hook: agent_bridle::ToolResult<serde_json::Value>,
    stage: impl FnOnce() -> T,
) -> Result<T, (String, crate::ExecOutcome)> {
    use super::shell::{envelope_outcome, shell_envelope_output};

    let (status, output, outcome) = match hook {
        Ok(envelope) => {
            let outcome = envelope_outcome(&envelope);
            if outcome == crate::ExecOutcome::Passed {
                return Ok(stage());
            }
            let output = shell_envelope_output(&envelope, usize::MAX, false, false, None, None);
            let status = match outcome {
                crate::ExecOutcome::TimedOut => " Configured command deadline expired.",
                crate::ExecOutcome::Denied => " Confined execution denied.",
                crate::ExecOutcome::Failed if output.lines().any(reports_test_restriction) => {
                    " A test may need a nested sandbox or a local port. Stop and report this. \
                     Ask the operator to verify the cause and review the command before retrying \
                     it from the operator terminal with the original hook enabled."
                }
                crate::ExecOutcome::Failed => " To diagnose this, preserve the original hook and test it in an isolated fixture.",
                _ => "",
            };
            (status, output, outcome)
        }
        Err(error) => {
            let outcome = if matches!(error, agent_bridle::ToolError::Denied { .. }) {
                crate::ExecOutcome::Denied
            } else {
                crate::ExecOutcome::Unavailable
            };
            ("", error.to_string(), outcome)
        }
    };
    // #3295: bound bytes as well as lines before exempting this diagnostic
    // from folding; a single long hook line must not flood the transcript.
    let tail = super::OutputTrim::Tail(6).apply(
        crate::agentic::tail_on_char_boundary(&output, 2_048 - status.len()),
        "",
    );
    Err((
        format!(
            "{}{status}\n{tail}",
            crate::agentic::display::PRE_PUSH_REFUSAL
        ),
        outcome,
    ))
}

/// Only harness-authored reasons cross the fixed-form boundary; raw config
/// and child diagnostics remain private for both governed publication paths.
fn render_governed_result(
    command: &GovernedCommand,
    result: Result<crate::git_staging::Outcome, crate::git_staging::Refusal>,
    retry: &str,
) -> String {
    let success = result
        .as_ref()
        .is_ok_and(|outcome| !matches!(outcome, crate::git_staging::Outcome::Failed { .. }));
    let reason = result.as_ref().err().map(|error| error.safe_reason.unwrap_or(
        "trusted staging checks failed; the operator must check tool/config ownership and repository read authority"));
    let mut output = fixed_form_with_notice(result, crate::tty::stdout());
    if let Some(reason) = reason {
        output.push_str(&format!(": {reason}. {retry}"));
    }
    command.render(output, success)
}

/// SPEC-FINAL F5/F4 preconditions, checked before any argv or file is read.
fn broker_available(caveats: &Caveats) -> Result<(), crate::git_staging::Unavailable> {
    crate::git_staging::preflight_availability(caveats)?;
    if !crate::confined_exec::kernel_fs_fence_available() {
        return Err(crate::git_staging::Unavailable::NoConfinement);
    }
    Ok(())
}

/// The broker boundary's F6 normalisation (see [`execute_governed_push`]).
fn fixed_form(result: Result<crate::git_staging::Outcome, crate::git_staging::Refusal>) -> String {
    use crate::git_staging::{FailureCategory, Outcome};
    result
        .unwrap_or(Outcome::Failed {
            category: FailureCategory::RefusedByHarness,
        })
        .to_string()
}

/// Writes a refusal's typed operator hints (a chmod fix) to the harness notice
/// channel. Shared by the push and fetch brokers.
fn notice_trust_hints(refusal: &crate::git_staging::Refusal, mut notice: impl std::io::Write) {
    for hint in refusal.hints() {
        crate::agentic::display::write_harness_notice(&mut notice, &hint.render(), false);
    }
    if !refusal.hints().is_empty() {
        crate::agentic::display::write_harness_notice(
            &mut notice,
            "Run `newt doctor` to check all git broker tool paths.",
            false,
        );
    }
}

/// Item 8: routes the operator-actionable hint (a chmod fix) to the harness
/// notice channel before normalising the model-facing result to F6 fixed
/// form. The hint is the refusal's TYPED [`TrustHint`] field — the detail
/// string, which can quote repository bytes (a branch name, a URL), is never
/// scanned, so nothing a repository controls can reach the operator sink.
///
/// [`TrustHint`]: crate::git_staging::TrustHint
fn fixed_form_with_notice(
    result: Result<crate::git_staging::Outcome, crate::git_staging::Refusal>,
    notice: impl std::io::Write,
) -> String {
    if let Err(refusal) = &result {
        notice_trust_hints(refusal, notice);
    }
    fixed_form(result)
}

/// Everything [`execute_governed_push`] must verify BEFORE it may create a
/// staging repo at all: argv shape, executables (authenticated before ANY
/// subprocess), administrative-dir read authority, main/master refusal, the
/// literal destination URL, the PINNED source commit (F3: read from the ref
/// file and verified to be a commit by a confined `cat-file` — nothing
/// resolves a ref after this), and the net-gate prompt, which names that
/// commit. Split out so the tests can pin every refusal and the exact plan.
fn plan_governed_push(
    source: &str,
    cwd: &Path,
    caveats: &Caveats,
    gate: &mut Option<&mut dyn PermissionGate>,
    held: &crate::git_staging::HeldRoots,
) -> Result<GovernedPushPlan, crate::git_staging::Refusal> {
    use crate::git_staging as staging;
    staging::preflight_availability(caveats).map_err(|e| e.to_string())?;

    let command = GovernedCommand::parse(source).map_err(str::to_owned)?;
    let request = parse_governed_push(&command.argv)?;

    // Finding 6 (issue-1188 review #2641): the broker runs outside the
    // confined shell's fence, so it binds itself to the SAME authority a
    // confined command would have needed.
    let cwd_str = cwd.to_string_lossy();
    if !newt_policy::caveats::permits_path(&caveats.fs_read, &cwd_str) {
        return Err(staging::Refusal::from(format!(
            "refused: '{cwd_str}' is outside this session's filesystem read authority"
        ))
        .with_reason("worktree read permission is missing; grant read access before retrying"));
    }
    if !exec_granted(caveats, gate, "git") {
        return Err(
            staging::Refusal::from("refused: no exec authority for 'git'".to_string()).with_reason(
                "git execution permission is missing; grant git execution before retrying",
            ),
        );
    }

    // F1/F2: authenticate git/gh/sh/exec-path BEFORE any planning subprocess,
    // under the write roots bound once for this call.
    let tools =
        staging::TrustedTools::authenticate(staging::TrustContext::bind(&caveats.fs_write)?)?;
    // Administrative dirs by file reads beneath the held read roots.
    let (worktree, common_dir, git_dir) = staging::discover_worktree(cwd, held)?;

    let branch = staging::read_head_branch(&git_dir, held)?;
    if staging::is_default_branch(&common_dir, &branch, held) {
        return Err(staging::Refusal::from(format!(
            "refused: cannot push the default branch '{branch}' (open a feature branch instead)"
        ))
        .with_reason("pushing the default branch is prohibited; switch to a feature branch"));
    }
    // Finding 2: an explicit `<remote> <branch>:<branch>` operand must name
    // the SAME branch this broker is about to push.
    if let Some(requested) = &request.requested_branch {
        if requested != &branch {
            return Err(staging::Refusal::from(format!(
                "refused: requested branch '{requested}' does not match the checked-out \
                 branch '{branch}' — a governed push always pushes the workspace's own branch"
            ))
            .with_reason("the destination must match the checked-out branch"));
        }
    }

    // The LITERAL `remote.<name>.url` (never `git remote get-url`, which
    // applies insteadOf): what the operator approves is what staging dials.
    let url = staging::literal_remote_url(&common_dir, &request.remote, held)?;
    // The detail names the URL, so only this fixed reason reaches the model.
    let unsupported = |detail: String| {
        staging::Refusal::from(detail)
            .with_reason("a governed push supports only an https or ssh remote on github.com")
    };
    let host = crate::git_hardening::push_url_host(&url).map_err(unsupported)?;
    let Some((owner, name)) = crate::git_hardening::github_owner_repo(&url) else {
        return Err(unsupported(format!(
            "refused: a governed push is only supported for a github.com remote (got {url})"
        )));
    };

    // F3: pin the commit at PLAN time; it is carried to the dial unchanged.
    let oid = staging::read_branch_oid(&git_dir, &branch, held)
        .or_else(|_| staging::read_branch_oid(&common_dir, &branch, held))?;
    staging::resolve_alternates_chain(&common_dir.join("objects"), held)?;
    // Item 3: verify_commit_in_staging runs AFTER the confined fetch (in
    // run_staged_push), not here against workspace objects.

    let operation = if request.delete {
        format!("check the remote tip for possible deletion of {branch:?} at {oid} on github.com/{owner}/{name}. Deletion needs separate approval")
    } else {
        format!(
            "{}push commit {oid} as branch '{branch}' to {host} ({url})",
            if request.dry_run {
                "dry-run (no publication): "
            } else {
                ""
            }
        )
    };
    ensure_net_granted(caveats, gate, &host, &operation).map_err(|detail| {
        staging::Refusal::from(detail).with_reason(
            "destination network permission was not granted; an operator must approve the push",
        )
    })?;

    Ok(GovernedPushPlan {
        delete: request.delete,
        dry_run: request.dry_run,
        remote: request.remote,
        url,
        owner,
        name,
        branch,
        oid,
        source_repo: common_dir,
        worktree,
        tools,
    })
}

/// The exact push [`execute_governed_push`] will stage and dial — the
/// approved commit and destination, resolved and net-gated but not yet
/// spawned. The read authority is NOT in the plan: it is the
/// [`HeldRoots`](crate::git_staging::HeldRoots) bound in
/// [`execute_governed_push`], which outlives planning and the dial alike.
#[derive(Debug, Clone, PartialEq, Eq)]
struct GovernedPushPlan {
    delete: bool,
    dry_run: bool,
    remote: String,
    url: String,
    owner: String,
    name: String,
    branch: String,
    /// The commit the operator approved; the refspec's source.
    oid: String,
    /// The workspace REPOSITORY (common dir) the confined copy reads from.
    source_repo: PathBuf,
    /// The root containing this checkout's hook, independent of the requested subdirectory.
    worktree: PathBuf,
    tools: crate::git_staging::TrustedTools,
}

/// Phases 2-6 of the staging-repo broker (`crate::git_staging`) for a push
/// already planned and net-gated by [`plan_governed_push`]. Every child is
/// the plan's checked git with the allowlist env and captured output (F2/F6).
fn run_staged_push(
    plan: &GovernedPushPlan,
    caveats: &Caveats,
    held: &crate::git_staging::HeldRoots,
) -> Result<crate::git_staging::Outcome, crate::git_staging::Refusal> {
    use crate::git_staging::{self, Outcome};

    let staging = publication_stage(&plan.tools)?;

    // F4: the ONLY step that reads workspace objects, kernel-confined, from
    // the held roots (identity-verified immediately before admission).
    git_staging::confined::confined_fetch(
        &plan.tools,
        &staging,
        &plan.source_repo,
        &plan.oid,
        caveats,
        held,
    )?;
    git_staging::remove_alternates(&staging)?;
    // Item 3: verify after alternates are removed so the commit is checked in
    // self-contained staging, not against live workspace objects.
    git_staging::verify_commit_in_staging(&plan.tools, &staging, &plan.oid)?;
    let fsck = plan
        .tools
        .git(["fsck", "--connectivity-only", plan.oid.as_str()])
        .current_dir(staging.path())
        .output()
        .map_err(|e| e.to_string())?;
    if !fsck.status.success() {
        return Err(
            "refused: staging repo failed connectivity check after the confined fetch"
                .to_string()
                .into(),
        );
    }

    // F3: push the APPROVED oid; no ref is resolved after approval.
    let refspec = format!("{}:refs/heads/{}", plan.oid, plan.branch);
    let mut push_args = vec!["-c", "http.followRedirects=false", "push", "--porcelain"];
    if plan.dry_run {
        push_args.push("--dry-run");
    }
    push_args.extend([plan.url.as_str(), refspec.as_str()]);
    let output = plan
        .tools
        .git(push_args)
        // Classify Git-authored porcelain/status text independently of host locale.
        .env("LC_ALL", "C")
        .current_dir(staging.path())
        .output()
        .map_err(|e| e.to_string())?;
    Ok(if output.status.success() {
        if plan.dry_run {
            Outcome::DryRunChecked
        } else {
            Outcome::Pushed {
                oid: plan.oid.clone(),
                owner: plan.owner.clone(),
                name: plan.name.clone(),
                branch: plan.branch.clone(),
            }
        }
    } else {
        Outcome::Failed {
            category: push_failure::classify_push(
                &output.stdout,
                &output.stderr,
                &refspec,
                &plan.branch,
                &plan.remote,
            ),
        }
    })
}

/// #2740: requested branches are assertions, never authority to select a
/// different destination. Planning resolves both branches independently.
struct GovernedPrCreate {
    title: String,
    /// None asks for the shepherd's prepared body (`--fill`).
    body: Option<String>,
    requested_base: Option<String>,
    requested_head: Option<String>,
    draft: bool,
}

const PUSH_RETRY: &str = "Retry with run_command using the worktree as cwd and command `git push origin` (or `git push --dry-run origin` for a dry run).";

const PR_CREATE_RETRY: &str = "Retry with run_command using the worktree as cwd and command `gh pr create --base <default-branch> --head <current-branch> --title '<title>' --body '<body>'`.";

fn parse_governed_pr_create(argv: &[String]) -> Result<GovernedPrCreate, &'static str> {
    if !argv.first().is_some_and(|arg| is_gh(arg))
        || argv.get(1).map(String::as_str) != Some("pr")
        || argv.get(2).map(String::as_str) != Some("create")
    {
        return Err("expected a literal gh pr create command");
    }
    let (mut title, mut body, mut requested_base, mut requested_head) = (None, None, None, None);
    let mut i = 3;
    let (mut fill, mut draft) = (false, false);
    while i < argv.len() {
        let word = argv[i].as_str();
        if let Some(seen) = match word {
            "--fill" => Some(&mut fill),
            "--draft" | "-d" => Some(&mut draft),
            _ => None,
        } {
            if std::mem::replace(seen, true) {
                return Err("duplicate gh pr create flags are unsupported");
            }
            i += 1;
            continue;
        }
        let (flag, inline_value) = match word.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f, Some(v)),
            _ => (word, None),
        };
        let (slot, requirement) = match flag {
            "--title" | "-t" => (&mut title, "--title is required with a value"),
            "--body" | "-b" => (&mut body, "--body is required with a value"),
            "--base" => (&mut requested_base, "--base requires a branch value"),
            "--head" => (&mut requested_head, "--head requires a branch value"),
            _ => return Err("unsupported gh pr create flag; supported flags are --title, --body, --fill, --draft, --base and --head"),
        };
        if slot.is_some() {
            return Err("duplicate gh pr create flags are unsupported");
        }
        let value = match inline_value {
            Some(value) => value,
            None => {
                i += 1;
                argv.get(i)
                    .map(String::as_str)
                    // A missing value must not consume the next supported flag.
                    // Other literal text (including Markdown list markers)
                    // is data; gh receives it as this option's value.
                    .filter(|value| {
                        !matches!(
                            *value,
                            "--title"
                                | "-t"
                                | "--body"
                                | "-b"
                                | "--base"
                                | "--head"
                                | "--fill"
                                | "--draft"
                                | "-d"
                        )
                    })
                    .ok_or(requirement)?
            }
        };
        *slot = Some(value.to_string());
        i += 1;
    }
    let title = title
        .filter(|value| !value.trim().is_empty())
        .ok_or("--title is required with a nonempty value")?;
    if body.is_none() && !fill {
        return Err("--body is required with a value (or use --fill on a shepherd task)");
    }
    Ok(GovernedPrCreate {
        title,
        body,
        requested_base,
        requested_head,
        draft,
    })
}

/// issue-1188 #2641 design round 4: execute a governed `gh pr create` from a
/// fresh staging directory (Phase 4 — `cwd = staging`, so no workspace
/// `.git/config` is ever in scope for `gh`'s own git children). Same F6
/// boundary as [`execute_governed_push`].
#[cfg(all(test, unix))]
fn execute_governed_pr_create(
    source: &str,
    cwd: &Path,
    caveats: &Caveats,
    gate: &mut Option<&mut dyn PermissionGate>,
    observed: Option<&std::sync::OnceLock<crate::git_staging::Outcome>>,
) -> String {
    execute_session_pr_create(source, cwd, caveats, gate, observed, None).0
}

pub(super) fn execute_session_pr_create(
    source: &str,
    cwd: &Path,
    caveats: &Caveats,
    gate: &mut Option<&mut dyn PermissionGate>,
    observed: Option<&std::sync::OnceLock<crate::git_staging::Outcome>>,
    task: Option<(
        &crate::worktree_adoption::WorktreeSession,
        std::path::PathBuf,
    )>,
) -> (String, crate::ExecOutcome) {
    use crate::ExecOutcome::{Denied, Failed, Passed, Unavailable};

    if let Err(unavailable) = broker_available(caveats) {
        return (format!("{unavailable}. {PR_CREATE_RETRY}"), Unavailable);
    }
    let command = match GovernedCommand::parse(source) {
        Ok(command) => command,
        Err(reason) => return (format!("refused: {reason}. {PR_CREATE_RETRY}"), Denied),
    };
    if let Err(reason) = parse_governed_pr_create(&command.argv) {
        return (format!("refused: {reason}. {PR_CREATE_RETRY}"), Denied);
    }
    let planned = (|| {
        let held = crate::git_staging::HeldRoots::bind(&caveats.fs_read)?;
        plan_governed_pr_create(
            source,
            cwd,
            caveats,
            gate,
            &held,
            task.as_ref()
                .map(|(session, path)| (*session, path.as_path())),
        )
    })();
    let plan = match planned {
        Ok(plan) => plan,
        Err(error) => {
            return (
                render_governed_result(&command, Err(error), PR_CREATE_RETRY),
                Denied,
            )
        }
    };
    if !publication_approved(gate, || plan.preview()) {
        return publication_declined(&command, "PR creation");
    }
    let result = run_staged_pr_create(&plan);
    if let (Some((session, task)), Ok(outcome)) = (task, &result) {
        session.record_broker_create(&task, &plan.repo, &plan.head, outcome);
    }
    if let (Some(slot), Ok(outcome)) = (observed, &result) {
        let _ = slot.set(outcome.clone());
    }
    let outcome = match &result {
        Ok(crate::git_staging::Outcome::PrCreated { .. }) => Passed,
        Ok(_) => Failed,
        Err(_) => Denied,
    };
    (
        render_governed_result(&command, result, PR_CREATE_RETRY),
        outcome,
    )
}

/// Phase 2/4/5 for `gh pr create`: a bare staging dir (no objects needed —
/// `gh` never reads repository content to open a PR), the plan's checked gh
/// with the allowlist env, and the fixed-form outcome (F6): a `pr_created`
/// URL is validated by [`crate::git_staging::validate_pr_url`] or the outcome
/// degrades to `failed(parse)`.
fn run_staged_pr_create(
    plan: &GovernedPrCreatePlan,
) -> Result<crate::git_staging::Outcome, crate::git_staging::Refusal> {
    use crate::git_staging::{self, FailureCategory, Outcome};

    let staging = publication_stage(&plan.tools)?;
    let repo = format!("github.com/{}", plan.repo);
    let output = plan
        .tools
        .gh([
            "pr",
            "create",
            "--repo",
            repo.as_str(),
            "--base",
            plan.base.as_str(),
            "--head",
            plan.head.as_str(),
            "--title",
            plan.title.as_str(),
            "--body",
            plan.body.as_str(),
        ]
        .into_iter()
        .chain(plan.draft.then_some("--draft")))?
        .current_dir(staging.path())
        .output()
        .map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Ok(Outcome::Failed {
            category: classify_failure(&output.stderr),
        });
    }
    Ok(
        match git_staging::validate_pr_url(&String::from_utf8_lossy(&output.stdout)) {
            Some(url) => Outcome::PrCreated { url },
            None => Outcome::Failed {
                category: FailureCategory::Parse,
            },
        },
    )
}

fn publication_stage(
    tools: &crate::git_staging::TrustedTools,
) -> Result<crate::git_staging::StagingRepo, crate::git_staging::Refusal> {
    use crate::git_staging;
    let state_dir = crate::config::Config::user_config_dir()
        .ok_or_else(|| "refused: no resolvable state directory for a staging repo".to_string())?
        .join("staging");
    let staging = git_staging::StagingRepo::create(&state_dir, tools.ctx())?;
    git_staging::import_credentials(&staging, tools)?;
    Ok(staging)
}

/// The exact `gh pr create` invocation [`execute_session_pr_create`] will
/// run, resolved and net-gated but not yet spawned — same split rationale as
/// [`plan_governed_push`].
#[derive(Debug)]
struct GovernedPrCreatePlan {
    repo: String,
    base: String,
    head: String,
    title: String,
    body: String,
    draft: bool,
    tools: crate::git_staging::TrustedTools,
}

fn plan_governed_pr_create(
    source: &str,
    cwd: &Path,
    caveats: &Caveats,
    gate: &mut Option<&mut dyn PermissionGate>,
    held: &crate::git_staging::HeldRoots,
    task: Option<(&crate::worktree_adoption::WorktreeSession, &Path)>,
) -> Result<GovernedPrCreatePlan, crate::git_staging::Refusal> {
    use crate::git_staging as staging;
    staging::preflight_availability(caveats).map_err(|e| e.to_string())?;

    let syntax_refusal =
        |reason: &'static str| staging::Refusal::from(reason.to_string()).with_reason(reason);
    let command = GovernedCommand::parse(source).map_err(syntax_refusal)?;
    let request = parse_governed_pr_create(&command.argv).map_err(syntax_refusal)?;

    // Finding 6: same cwd authority/exec binding as the push broker.
    let cwd_str = cwd.to_string_lossy();
    if !newt_policy::caveats::permits_path(&caveats.fs_read, &cwd_str) {
        return Err(syntax_refusal(
            "worktree read authority is missing; grant read access before retrying",
        ));
    }
    if !exec_granted(caveats, gate, "gh") {
        return Err(syntax_refusal(
            "no exec authority for gh; grant gh execution before retrying",
        ));
    }

    // F1/F2: authenticate BEFORE any planning subprocess; gh is required.
    let tools =
        staging::TrustedTools::authenticate(staging::TrustContext::bind(&caveats.fs_write)?)?;
    if tools.gh_path().is_none() {
        return Err(syntax_refusal("no trusted gh executable is installed"));
    }
    let (common_dir, git_dir) = staging::discover_git_dirs(cwd, held)?;

    // The `gh` dial runs from a fresh staging directory (Phase 4), so a
    // repo-local config gadget has nothing to reach.
    let url = staging::literal_remote_url(&common_dir, "origin", held)?;
    let Some((owner, name)) = crate::git_hardening::github_owner_repo(&url) else {
        return Err(syntax_refusal(
            "gh pr create requires a github.com origin remote",
        ));
    };
    let host = "github.com".to_string();

    let head = staging::read_head_branch(&git_dir, held).map_err(|error| {
        error.with_reason(
            "a verified checked-out branch is required; detached HEAD cannot open a PR",
        )
    })?;
    let base = staging::origin_default_branch(&common_dir, held)
        .ok_or_else(|| syntax_refusal("repository default branch is unknown; the operator must establish a valid origin/HEAD before retrying"))?;
    if request
        .requested_base
        .as_ref()
        .is_some_and(|requested| requested != &base)
    {
        return Err(syntax_refusal(
            "--base must match the repository default branch",
        ));
    }
    if request
        .requested_head
        .as_ref()
        .is_some_and(|requested| requested != &head)
    {
        return Err(syntax_refusal("--head must match the checked-out branch"));
    }
    if head == base {
        return Err(syntax_refusal(
            "cannot open a PR from the default branch to itself; switch to a feature branch",
        ));
    }

    let repo = format!("{owner}/{name}");
    let body = match request.body {
        Some(body) => body,
        None => {
            let missing = || {
                syntax_refusal(
                    "no matching shepherd draft for the pushed branch; use an explicit --body",
                )
            };
            let (session, path) = task.ok_or_else(missing)?;
            let oid = staging::read_branch_oid(&git_dir, &head, held)
                .or_else(|_| staging::read_branch_oid(&common_dir, &head, held))?;
            session
                .pushed_shepherd_body(path, &repo, &base, &head, &oid)
                .ok_or_else(missing)?
        }
    };
    let preview = body
        .split('\n')
        .map(|line| format!("  {line:?}"))
        .collect::<Vec<_>>()
        .join("\n");
    ensure_net_granted(
        caveats,
        gate,
        &host,
        &format!(
            "open a {}PR on {repo}\nTitle: {:?}\nBody:\n{preview}",
            if request.draft { "draft " } else { "" },
            request.title
        ),
    )
    .map_err(|detail| {
        staging::Refusal::from(detail).with_reason(
            "destination network permission was not granted; an operator must approve PR creation",
        )
    })?;

    Ok(GovernedPrCreatePlan {
        repo,
        base,
        head,
        title: request.title,
        body,
        draft: request.draft,
        tools,
    })
}

impl GovernedPrCreatePlan {
    fn preview(&self) -> String {
        // Render model and repository text as literal data on rich and plain surfaces.
        let body = self
            .body
            .split('\n')
            .map(|line| format!("    | {line:?}"))
            .collect::<Vec<_>>()
            .join("\n");
        format!(
            "Open a {}PR on github.com/{}?\n\n    Head   {:?}\n    Base   {:?}\n    Title  {:?}\n\nBody\n\n{body}",
            if self.draft { "draft " } else { "" },
            self.repo, self.head, self.base, self.title
        )
    }
}

fn publication_declined(
    command: &GovernedCommand,
    action: &'static str,
) -> (String, crate::ExecOutcome) {
    let reason = format!(
        "refused: operator did not approve {action}. Do not retry without a new instruction."
    );
    (command.render(reason, false), crate::ExecOutcome::Denied)
}

/// A human decision binds just this already-planned operation. No capability
/// is issued, saved, or reused. Headless hosts retain the existing net gate.
fn publication_approved(
    gate: &mut Option<&mut dyn PermissionGate>,
    preview: impl FnOnce() -> String,
) -> bool {
    match gate.as_deref_mut() {
        Some(gate) if gate.requires_publication_review() => gh_merge::confirm(gate, &preview()),
        _ => true,
    }
}

/// The exec authority a confined `name` would have run under (finding 6): the
/// bare name, or the binary this broker selects, which is how a saved approval
/// names it. A grant made earlier in the turn is held by the gate and not by the
/// turn's caveats, so the gate is asked before refusing (#3688).
fn exec_granted(caveats: &Caveats, gate: &mut Option<&mut dyn PermissionGate>, name: &str) -> bool {
    let held = |caveats: &Caveats| crate::git_hardening::exec_held(caveats, name);
    if held(caveats) {
        return true;
    }
    let request = PermissionRequest {
        tool: "run_command".to_string(),
        kind: DenialKind::Exec,
        target: name.to_string(),
        reason: format!("this command runs {name} outside the confined shell"),
        harness_bound: false,
    };
    // As for a host: only a returned authority that covers the program is a yes.
    gate.as_deref_mut().is_some_and(|gate| {
        matches!(gate.ask(std::slice::from_ref(&request)), PermissionDecision::Allow(granted) if held(&granted))
    })
}

/// issue-1188 amendment A5: fold into the existing `net:<host>` vocabulary —
/// the same [`DenialKind::Net`]/[`PermissionRequest`] shape `web_fetch`
/// already uses (`tools.rs`'s `web_fetch` arm), so a granted host from either
/// path satisfies the other, and durable persistence (if the concrete gate
/// offers it) is the SAME store, not a second one.
fn ensure_net_granted(
    caveats: &Caveats,
    gate: &mut Option<&mut dyn PermissionGate>,
    host: &str,
    action: &str,
) -> Result<(), String> {
    if caveats.permits_net(host) {
        return Ok(());
    }
    let Some(gate) = gate.as_deref_mut() else {
        return Err(format!(
            "refused: no network authority for '{host}' and no operator to ask"
        ));
    };
    let request = PermissionRequest {
        tool: "run_command".to_string(),
        kind: DenialKind::Net,
        target: host.to_string(),
        reason: format!("{action} — net does not permit '{host}'"),
        harness_bound: false,
    };
    match gate.ask(std::slice::from_ref(&request)) {
        // Finding 6 (issue-1188 review #2641): the returned capability is the
        // authority — an `Allow` that does not actually cover `host` (a gate
        // that granted a DIFFERENT host, or nothing at all) must not be read
        // as a yes just because the variant is `Allow`.
        PermissionDecision::Allow(granted) if granted.permits_net(host) => Ok(()),
        PermissionDecision::Allow(_) => Err(format!(
            "refused: granted authority does not cover network access to '{host}'"
        )),
        PermissionDecision::Deny => Err(format!(
            "refused: operator did not grant network access to '{host}'"
        )),
    }
}

fn inspect_commands(
    inspection: &ShellInspection,
    top_level: bool,
    cwd: &Path,
    caveats: &Caveats,
    caps: &GitCaveats,
    destroys: &mut Vec<&'static str>,
    native_commit_broker: bool,
) -> Result<(), String> {
    for command in &inspection.commands {
        for descendant in &command.descendant_execs {
            if is_git(&descendant.program) {
                let mut delegated = command.clone();
                delegated.source = descendant.source.clone();
                delegated.program = Some(descendant.program.clone());
                delegated.argv = descendant.argv.clone();
                delegated.redirects.clear();
                delegated.descendant_execs.clear();
                let nested = ShellInspection {
                    schema_version: inspection.schema_version,
                    source: descendant.source.clone(),
                    commands: vec![delegated],
                    constructs: vec![],
                    warnings: vec![],
                };
                inspect_commands(
                    &nested, false, cwd, caveats, caps, destroys,
                    // Native dispatchers spawn outside Brush's final command
                    // filter; another direct command's broker cannot cover them.
                    false,
                )?;
            }
        }
        if !command.program.as_deref().is_some_and(is_git) {
            continue;
        }
        let (verb, args) = super::git_words::policy_invocation(&command.argv)?;
        // #3145: work-destroying ops beyond a branch or stash delete are confirmed
        // the same way, and refused when newt cannot show what they run.
        if let Some(op) = other_data_loss_op(&verb, args) {
            if !top_level {
                return Err(format!(
                    "refused: git {verb} run by another program or inside a substitution \
                     cannot show the operator what it destroys. {hint}",
                    hint = name_it_literally()
                ));
            }
            if op == "worktree-remove" {
                protect_worker_checkout(cwd, &command.argv)?;
            }
            destroys.push(op);
            continue;
        }
        match verb.as_str() {
            "commit" if native_commit_broker => continue,
            // Keep a native launcher's delegated operations on the same
            // conservative preflight. Direct Git spawns also pass through
            // the worker after redirection and expansion (#3784).
            "commit" | "merge" | "rebase" | "cherry-pick" | "revert" => {
                if !super::git_words::recovery(&verb,args) {
                    return Err("refused: native commit creation requires harness-managed attribution and signing integration".into());
                }
                continue;
            }
            "checkout" | "switch" => {
                // -b/-c consumes its attached branch name; characters in
                // `-bfeature` / `-cfeature` are not bundled force options.
                let create_option = if verb == "checkout" { "-b" } else { "-c" };
                let words: Vec<String> = args
                    .iter()
                    .filter_map(|arg| literal(arg))
                    .filter(|word| !word.starts_with(create_option))
                    .collect();
                if has_option(
                    &words,
                    "BCf",
                    &["--force", "--force-create", "--discard-changes"],
                ) {
                    return Err(unresolved("forced branch replacement or checkout"));
                }
                continue;
            }
            "update-ref" => return Err(unresolved("direct ref update")),
            // Finding 7 (issue-1188 review #2641): a standalone top-level
            // `git push` never reaches this preflight at all —
            // `needs_push_broker` diverts it to the governed broker before
            // `preflight` is even called. Anything that DOES land here
            // (composed, redirected, or reached only through a descendant
            // dispatcher like `timeout`/`find -exec`) must be refused
            // outright rather than falling through to the confined shell,
            // where it would run ungoverned by the broker's branch/force
            // fixed-argv guarantees if net authority happened to be broader
            // than the `net: none` narrowing this whole broker exists to
            // route around.
            "push" => return Err(unresolved(
                "`git push` must be a single, standalone command handled by the governed push broker",
            )),
            "symbolic-ref" => {
                let words = literal_arguments(args)?;
                let query_flags = ["-q", "--quiet", "--short", "--recurse", "--no-recurse"];
                let operands: Vec<_> = words
                    .iter()
                    .filter(|word| !query_flags.contains(&word.as_str()))
                    .collect();
                if operands.len() != 1 || operands[0].starts_with('-') {
                    return Err(unresolved("symbolic ref mutation"));
                }
                continue;
            }
            "reflog" => {
                if let Some(first) = args.first() {
                    let action =
                        literal(first).ok_or_else(|| unresolved("dynamic reflog operation"))?;
                    if matches!(action.as_str(), "expire" | "delete" | "drop" | "write") {
                        return Err(unresolved("reflog mutation"));
                    }
                }
                continue;
            }
            "stash" => {
                let action = args
                    .first()
                    .map(|word| literal(word).ok_or_else(|| unresolved("dynamic stash operation")))
                    .transpose()?;
                if !matches!(action.as_deref(), Some("drop" | "clear")) {
                    continue;
                }
            }
            "branch" => {}
            // The existing attribution guard runs before this preflight.
            // This is a small destructive-operation guard, not a replacement
            // command catalog: all other Git verbs execute normally.
            _ => continue,
        }
        let words = literal_arguments(args)?;
        if verb == "branch" {
            if has_option(&words, "fmMcC", &["--force", "--move", "--copy"]) {
                return Err(unresolved("branch overwrite, rename, or copy"));
            }
            if !has_option(&words, "dD", &["--delete"]) {
                continue;
            }
        }
        // The flattened inventory does not promise shell state or control
        // flow, so the checks below see names, not which repository a cd or -C
        // reaches. The operator confirms the whole command for that (#3117).
        // A delete run by another program or inside a substitution cannot be
        // shown that way.
        if !top_level {
            return Err(format!(
                "refused: git {verb} run by another program or inside a substitution \
                 cannot show the operator what it deletes. {hint}",
                hint = name_it_literally()
            ));
        }
        let op = if verb == "branch" {
            let branches = deleted_branches(&words)?;
            for branch in branches {
                if !caps.permits_ref(&format!("refs/heads/{branch}")) {
                    return Err("refused: native branch deletion requires git-ref authority".into());
                }
                refuse_protected_branch(cwd, branch, caveats)?;
            }
            "branch-delete"
        } else {
            if !caps.permits_stage() {
                return Err("refused: native stash deletion requires git-write authority".into());
            }
            "stash-drop"
        };
        destroys.push(op);
    }
    for construct in &inspection.constructs {
        if let Some(nested) = &construct.inspection {
            inspect_commands(
                nested,
                false,
                cwd,
                caveats,
                caps,
                destroys,
                native_commit_broker,
            )?;
        }
    }
    Ok(())
}

/// Brush reopens the running executable for each command. Removing its
/// checkout can succeed, then strand every subsequent command in this session.
/// Only inspect the literal Git invocation already admitted by preflight.
fn protect_worker_checkout(cwd: &Path, argv: &[String]) -> Result<(), String> {
    let words = literal_arguments(argv)?;
    let mut base = cwd.to_owned();
    let (_, args, _) = super::git_words::invocation_with_dirs(&words, |dir| base.push(dir))?;
    let mut positional = false;
    let target = args.iter().skip(1).find(|word| {
        if !positional && word.as_str() == "--" {
            positional = true;
            return false;
        }
        positional || !word.starts_with('-')
    });
    let Some(target) = target.filter(|name| !name.is_empty()) else {
        return Ok(());
    };
    let exe = std::env::current_exe().map_err(|_| {
        format!(
            "refused: cannot locate the running {title} executable to check this worktree",
            title = crate::build_info::agent_title()
        )
    })?;
    let requested = base.join(target);
    let resolved = requested.canonicalize().unwrap_or(requested);
    // Git also accepts the unique trailing components of a registered checkout.
    // Require the linked checkout marker for this shorthand, so a directory
    // like target/debug beside an installed binary does not reserve 'debug'.
    let contains = |image: &Path| {
        image.starts_with(&resolved)
            || image
                .ancestors()
                .skip(1)
                .any(|dir| dir.ends_with(target) && dir.join(".git").is_file())
    };
    if contains(&exe) || exe.canonicalize().is_ok_and(|path| contains(&path)) {
        return Err(format!(
            "refused: this worktree contains the running {title} executable. \
            Removing it would prevent new shell commands. Ask the operator to \
            restart {title} outside this worktree before removing it.",
            title = crate::build_info::agent_title()
        ));
    }
    Ok(())
}

fn literal_arguments(args: &[String]) -> Result<Vec<String>, String> {
    args.iter()
        .map(|arg| {
            literal(arg).ok_or_else(|| {
                format!(
                    "refused: git branch and stash arguments must be written out, \
                     since a variable or substitution could hide a delete. {hint}",
                    hint = name_it_literally()
                )
            })
        })
        .collect()
}

fn has_option(words: &[String], short: &str, long: &[&str]) -> bool {
    words
        .iter()
        .take_while(|word| word.as_str() != "--")
        .any(|word| {
            long.contains(&word.as_str())
                || (word.starts_with('-')
                    && !word.starts_with("--")
                    && word[1..].chars().any(|flag| short.contains(flag)))
        })
}

fn deleted_branches(words: &[String]) -> Result<Vec<&str>, String> {
    let mut deleting = false;
    let mut positional = false;
    let mut branches = vec![];
    for word in words {
        match word.as_str() {
            "--" if !positional => positional = true,
            "-d" | "-D" | "--delete" if !positional => deleting = true,
            "-q" | "--quiet" if !positional => {}
            option if !positional && option.starts_with('-') => {
                return Err(unresolved("unsupported branch mutation options"))
            }
            branch => branches.push(branch),
        }
    }
    if !deleting || branches.is_empty() {
        return Err(unresolved("unclassified branch mutation"));
    }
    Ok(branches)
}

fn refuse_protected_branch(cwd: &Path, branch: &str, caveats: &Caveats) -> Result<(), String> {
    let refused = || format!("refused: cannot delete protected default branch '{branch}'");
    if matches!(branch, "main" | "master") {
        return Err(refused());
    }
    // Read origin/HEAD as one file inside the session's read grant. A `git`
    // process needs unrestricted reads, which a workspace-scoped session does
    // not have, so every delete used to be refused here (#3117).
    let default =
        crate::git_hardening::remote_default_branch(cwd, &caveats.fs_read).map_err(|error| {
            format!(
                "refused: {agent} cannot read this repository's default branch within the \
                 session's read grant ({error}), so it cannot check a branch delete here",
                agent = crate::build_info::agent_name()
            )
        })?;
    if default.as_deref() == Some(branch) {
        return Err(refused());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::git_words::{
        commit_in_an_uninspectable_source, needs_commit_broker, needs_push_broker,
    };
    use super::super::{
        disable_ocap_tests::{env_lock, EnvVar},
        execute_tool_with_collaborators, PermissionDecision, PermissionRequest, ToolCollaborators,
    };
    use super::*;
    use crate::agentic::{NoMcp, PromptDisposition};

    #[test]
    fn refused_timeout_descendants_cannot_acquire_commit_broker_authority() {
        for prefix in [
            "timeout -f 5",
            "timeout -p 5",
            "timeout 5 --",
            "timeout 5 '-v'",
            r"timeout 5 \-v",
            "timeout 5 @(git)",
            "timeout 5 {x}{git,}",
            "timeout 5 a=(b c)",
            r#"timeout 5 "$PROGRAM""#,
        ] {
            let source = format!("{prefix} git commit -m message");
            assert!(inspect_shell(&source).is_err(), "{source}");
            assert!(commit_in_an_uninspectable_source(&source), "{source}");
            assert!(!needs_commit_broker(&source), "{source}");
            assert!(GovernedCommand::parse(&source).is_err(), "{source}");
        }
    }

    /// Policy words must not disappear when static classification refuses them.
    #[test]
    fn dynamic_policy_words_are_refused() {
        let mut admitted = Vec::new();
        for word in ["@(a|b)", "+(x)", "!(x)", "{a}{b,c}", "a=(b c)"] {
            for source in [
                format!("git {word}"),
                format!("git -C {word} status"),
                format!("git reset {word}"),
                format!("git clean {word}"),
                format!("git checkout {word}"),
                format!("git switch {word}"),
                format!("git branch {word}"),
                format!("git stash {word}"),
                format!("git reflog {word}"),
                format!("git symbolic-ref {word}"),
                format!("git worktree {word}"),
                format!("git worktree list {word}"),
                format!("git merge --abort {word}"),
                format!("gh {word} list"),
                format!("gh pr {word}"),
                format!("echo $(git {word})"),
                format!("timeout 5 git {word}"),
            ] {
                if preflight(&source, Path::new("."), &Caveats::top(), &mut None, false).is_ok() {
                    admitted.push(source);
                }
            }
        }
        assert!(
            admitted.is_empty(),
            "dynamic policy words admitted: {admitted:?}"
        );
    }

    #[test]
    fn unresolved_policy_words_in_the_fallback_tripwire_are_refused() {
        for source in [
            "env git {a}{b,c}",
            "env git clean {a}{b,c}",
            "env git reset {a}{b,c}",
            "env git worktree {a}{b,c}",
            "env git -C {a}{b,c} status",
            "env git -c {a}{b,c} status",
        ] {
            assert!(
                preflight(source, Path::new("."), &Caveats::top(), &mut None, false).is_err(),
                "{source}"
            );
        }
    }

    #[test]
    fn static_policy_words_preserve_literal_data_and_brokered_messages() {
        for source in [
            "git status --short",
            "git 'status'",
            "git '-C' 'two words' status",
            "git log --format=\"$(printf literal)\"",
            "git diff -- '*.rs'",
            "git checkout 'a=(b c)'",
            "git worktree list",
            "gh pr list",
            "git commit -m \"$(cat <<'EOF'\nLiteral message\nEOF\n)\"",
        ] {
            assert_eq!(
                preflight(source, Path::new("."), &Caveats::top(), &mut None, true),
                Ok(()),
                "{source}"
            );
        }
    }

    /// #3295: the hook's diagnostic must survive the actual result fold, even
    /// when the broker adds its generic refusal after the failing line.
    #[test]
    fn pre_push_3295_refusal_tail_stays_visible() {
        let diagnostic = ".githooks/pre-push: line 523: just: Permission denied";
        for stream in ["stdout", "stderr"] {
            let mut hook = serde_json::json!({"exit_code": 1});
            hook[stream] = format!(
                "checking format\nchecking clippy\nchecking tests\n{diagnostic}\n\
                 native Git helper refused: original pre-push hook refused\n"
            )
            .into();
            let (output, _) =
                after_pre_push(Ok(hook), || panic!("refused hook staged")).unwrap_err();
            assert!(output.contains(diagnostic), "model diagnostic: {output}");
            assert!(output.contains("preserve the original hook"), "{output}");
            for summary in [false, true] {
                let mut display =
                    crate::agentic::display::ToolDisplay::new(Vec::new(), false, 80, 3, summary);
                display.result(&output);
                let shown = String::from_utf8(display.into_inner()).unwrap();
                assert!(shown.contains(diagnostic), "fold hid diagnostic: {shown}");
                assert!(!shown.contains("lines hidden"), "{shown}");
            }
        }
    }

    /// #3435, live: a push with `timeout_secs: 120` was refused, the model
    /// tried 290 and was refused again, and the session stopped. A push whose
    /// own guard ended the hook is told so, and told what to do.
    #[test]
    fn a_push_ended_by_its_own_timeout_is_told_to_push_without_one() {
        use std::time::Duration;
        let budget = super::super::shell::LIFECYCLE_BUILD_TIMEOUT;
        for guard in [120, 290] {
            let advice = own_guard_advice(crate::ExecOutcome::TimedOut, Duration::from_secs(guard))
                .expect("the model's own guard ended the hook");
            assert!(
                advice.contains(&format!("timeout_secs ({guard} s)")),
                "{advice}"
            );
            assert!(advice.contains("again without timeout_secs"), "{advice}");
            assert!(
                advice.contains(&format!("{} minutes", budget.as_secs() / 60)),
                "{advice}"
            );
        }
        // A hook that used the whole build budget was not ended by the model.
        assert_eq!(own_guard_advice(crate::ExecOutcome::TimedOut, budget), None);
        // Nor is any other refusal a matter of time.
        assert_eq!(
            own_guard_advice(crate::ExecOutcome::Denied, Duration::from_secs(120)),
            None
        );
    }

    #[test]
    fn pre_push_build_restrictions_explain_the_operator_handoff_without_publishing() {
        for diagnostic in [
            "sandbox-exec: sandbox_apply: Operation not permitted",
            "Failed to bind an OS port for a mock server.: Os { code: 1, kind: PermissionDenied, message: \"Operation not permitted\" }",
            "Failed to bind an OS port for a mock server.: Permission denied",
        ] {
            // A test runner can bury the reason behind a summary longer than the tail.
            let log = format!("{diagnostic}\n{}runner failed", "more details\n".repeat(200));
            let hook = serde_json::json!({"exit_code": 101, "stderr": log});
            let (output, outcome) =
                after_pre_push(Ok(hook), || panic!("refused hook staged")).unwrap_err();
            assert_eq!(outcome, crate::ExecOutcome::Failed);
            assert!(output.contains("operator terminal"), "{output}");
            assert!(output.contains("hook enabled"), "{output}");
            assert!(output.contains("remote not contacted"), "{output}");
            assert!(output.ends_with("runner failed"), "{output}");
            assert!(output.len() <= 2_200);
        }
        for diagnostic in [
            "assertion failed",
            "Failed to bind an OS port for a mock server.: AddrInUse\nPermission denied",
            "Permission denied reading a test fixture",
        ] {
            let failed = serde_json::json!({"exit_code": 1, "stderr": diagnostic});
            let (output, _) =
                after_pre_push(Ok(failed), || panic!("refused hook staged")).unwrap_err();
            assert!(!output.contains("operator terminal"), "{output}");
            assert!(output.contains("preserve the original hook"), "{output}");
        }
    }

    #[test]
    fn pre_push_3295_refusal_is_bounded_and_names_stage() {
        for progress in ["old progress\n".repeat(1_000), "界".repeat(10_000)] {
            let (output, _) = after_pre_push(
                Ok(serde_json::json!({
                    "exit_code": 1,
                    "stdout": format!("{progress}\nlast check\n"),
                    "stderr": "decisive failure\nhelper refused\n"
                })),
                || panic!("refused hook staged"),
            )
            .unwrap_err();
            let first = output.lines().next().unwrap();
            assert!(
                first.starts_with("failed(refused_by_harness): pre-push hook refused"),
                "{first}"
            );
            assert!(first.contains("local pre-push stage"), "{first}");
            assert!(first.contains("remote not contacted"), "{first}");
            assert!(first.contains("no push was staged"), "{first}");
            assert!(output.ends_with("last check\ndecisive failure\nhelper refused"));
            assert!(output.lines().count() <= 7, "hook tail must be bounded");
            assert!(output.len() <= 2_200, "long lines must also be bounded");
            assert!(!output.contains("old progress\nold progress\nold progress\nold progress"));
        }
    }

    #[test]
    fn pre_push_3258_refusal_never_stages_or_dials() {
        for hook in [
            Err(agent_bridle::ToolError::denied("kernel fence unavailable")),
            Ok(
                serde_json::json!({"exit_code": 1, "stdout": "format failed", "stderr": "hook diagnostic"}),
            ),
            Ok(serde_json::json!({"exit_code": 0, "timed_out": true})),
            Ok(serde_json::json!({"exit_code": 0, "denied": true})),
            Ok(serde_json::json!({})),
        ] {
            let result = after_pre_push(hook, || panic!("refused hook reached staging"));
            assert!(result.is_err());
        }
        let (refused, _) = after_pre_push(
            Ok(serde_json::json!({
                "exit_code": 1, "stdout": "format failed", "stderr": "hook diagnostic"
            })),
            || (),
        )
        .unwrap_err();
        assert!(refused.contains("format failed"), "{refused}");
        assert!(refused.contains("hook diagnostic"), "{refused}");
        assert_eq!(
            after_pre_push(Ok(serde_json::json!({"exit_code": 0})), || "staged").unwrap(),
            "staged"
        );
    }

    /// Answers the one-operation egress prompt and records what it was shown.
    #[derive(Default)]
    pub(super) struct EgressGate {
        pub(super) allow: bool,
        pub(super) seen: Vec<PermissionRequest>,
        pub(super) exec_ceiling: Option<crate::Scope<String>>,
    }

    impl PermissionGate for EgressGate {
        fn refresh_caveats(&mut self, baseline: &Caveats) -> PermissionDecision {
            let mut allowed = baseline.clone();
            if let Some(exec) = &self.exec_ceiling {
                allowed.exec = exec.clone();
            }
            PermissionDecision::Allow(allowed)
        }

        fn ask(&mut self, _: &[PermissionRequest]) -> PermissionDecision {
            panic!("a network read must use the one-operation prompt, never a host grant")
        }
        fn ask_dependency_fetch(
            &mut self,
            prepared: &Caveats,
            request: &PermissionRequest,
        ) -> PermissionDecision {
            self.seen.push(request.clone());
            if self.allow {
                PermissionDecision::Allow(prepared.clone())
            } else {
                PermissionDecision::Deny
            }
        }
        fn ask_question(&mut self, _: &str) -> newt_policy::permissions::HumanQuestionOutcome {
            newt_policy::permissions::HumanQuestionOutcome::Unavailable
        }
    }

    fn approve(
        source: &str,
        net: crate::Scope<String>,
        gate: Option<&mut EgressGate>,
    ) -> Result<Option<Caveats>, String> {
        let caveats = Caveats {
            net,
            ..Caveats::top()
        };
        let mut gate = gate.map(|gate| gate as &mut dyn PermissionGate);
        approve_network_read(source, &caveats, &mut gate)
    }

    /// The live transcript: `git fetch` and `git ls-remote` wrapped in a
    /// pipeline died at the fence with no prompt. Each now asks once, names
    /// the whole command, and dispatches with `net: All` for that command.
    #[test]
    fn a_git_network_read_asks_for_one_commands_egress() {
        let hosts = || crate::Scope::only(["lms.example.com".to_string()]);
        for (source, verb) in [
            (
                "git fetch --prune --quiet 2>&1 | head -20; echo \"EXIT=$?\"",
                "fetch",
            ),
            (
                "git remote -v; git ls-remote --heads origin 2>&1 | head -5",
                "ls-remote",
            ),
            ("git pull --ff-only", "pull"),
            ("git clone https://example.invalid/r.git", "clone"),
        ] {
            for net in [crate::Scope::none(), hosts()] {
                let mut gate = EgressGate {
                    allow: true,
                    ..Default::default()
                };
                let approved = approve(source, net, Some(&mut gate)).unwrap().unwrap();
                assert_eq!(approved.net, crate::Scope::All, "{source}");
                let [request] = gate.seen.as_slice() else {
                    panic!("{source}: expected one prompt, saw {:?}", gate.seen)
                };
                assert!(request.operation_egress(), "{source}");
                assert_eq!(
                    request.target,
                    format!("all destinations for one git {verb}")
                );
                assert!(request.reason.contains(source), "{}", request.reason);
            }
        }
    }

    /// Denial (including a ceiling veto) must precede helper discovery: its
    /// production implementation authenticates Git and then spawns it on the host.
    #[test]
    fn a_declined_network_read_with_empty_exec_never_discovers_helpers() {
        let caveats = Caveats {
            net: crate::Scope::none(),
            exec: crate::Scope::none(),
            ..Caveats::top()
        };
        let mut gate = EgressGate {
            allow: false,
            ..Default::default()
        };
        let mut spawned = false;
        let result = approve_network_read_with(
            "git ls-remote origin",
            &caveats,
            &mut Some(&mut gate),
            || {
                spawned = true;
                Vec::new()
            },
        );
        assert!(
            !spawned,
            "declined approval with empty exec scope reached host helper discovery"
        );
        assert!(result.unwrap_err().contains("No command ran"));
        assert_eq!(gate.seen.len(), 1);
    }

    /// Grounds the actual broker/fallback dispatch decision without filesystem
    /// or processes: trust rejection returns None, then consent must stop discovery.
    #[test]
    fn broker_trust_failure_then_declined_approval_never_spawns() {
        let caveats = Caveats {
            net: crate::Scope::none(),
            exec: crate::Scope::only(["git".to_string()]),
            ..Caveats::top()
        };
        let mut gate = EgressGate::default();
        let mut rejected = false;
        let mut spawned = false;
        let result = dispatch_network_read_with(
            "git fetch origin",
            &caveats,
            &mut Some(&mut gate),
            |_| {
                // The broker's authentication refusal is a fall-through, not
                // permission to execute the rejected executable in the fallback.
                rejected = true;
                None
            },
            || {
                spawned = true;
                Vec::new()
            },
        );
        assert!(rejected, "fetch broker was not offered the dispatch");
        assert!(
            !spawned,
            "broker trust failure plus declined approval reached host discovery"
        );
        assert!(
            matches!(result, std::ops::ControlFlow::Break(ref reason) if reason.contains("No command ran"))
        );
        assert_eq!(gate.seen.len(), 1);
    }

    /// #3148: a broker verdict of "local-path remote" runs the fetch in the fence
    /// with no network prompt, as before #3097's prompt, instead of asking for
    /// unrestricted egress the command does not use. Fully mocked: no Git, no
    /// filesystem; the real-repo twin is `a_local_path_remote_..._real_repo`.
    #[test]
    fn a_local_remote_verdict_runs_in_the_fence_without_a_network_prompt() {
        let caveats = Caveats {
            net: crate::Scope::none(),
            exec: crate::Scope::only(["git".to_string()]),
            ..Caveats::top()
        };
        let mut gate = EgressGate::default();
        let flow = dispatch_network_read_with(
            "git fetch upstream",
            &caveats,
            &mut Some(&mut gate),
            |_| Some(fetch::Brokered::LocalRemote),
            Vec::new,
        );
        assert!(
            matches!(flow, std::ops::ControlFlow::Continue(None)),
            "{flow:?}"
        );
        assert!(gate.seen.is_empty(), "no network prompt for a local path");
    }

    /// The transport helper grant remains bounded after discovery, and a gate
    /// returning broader standing authority cannot widen unrelated limits.
    #[test]
    fn discovered_network_helpers_must_fit_the_exec_ceiling() {
        let helper = "/trusted/git-remote-http".to_string();
        let caveats = Caveats {
            net: crate::Scope::none(),
            exec: crate::Scope::none(),
            ..Caveats::top()
        };
        for ceiling in [
            crate::Scope::none(),
            crate::Scope::only([helper.clone()]),
            crate::Scope::All,
        ] {
            let mut gate = EgressGate {
                allow: true,
                exec_ceiling: Some(ceiling.clone()),
                ..Default::default()
            };
            let result = approve_network_read_with(
                "git fetch origin",
                &caveats,
                &mut Some(&mut gate),
                || vec![helper.clone()],
            );
            if ceiling == crate::Scope::none() {
                assert!(
                    result.is_err(),
                    "discovered helpers bypassed the exec ceiling"
                );
            } else {
                let approved = result.unwrap().unwrap();
                assert_eq!(approved.exec, crate::Scope::only([helper.clone()]));
                assert_eq!(approved.net, crate::Scope::All);
                assert_eq!(approved.fs_write, caveats.fs_write);
            }
            assert_eq!(gate.seen.len(), 1, "only one operator prompt");
        }
    }

    #[test]
    fn a_declined_network_read_runs_nothing_and_says_so() {
        let mut gate = EgressGate {
            allow: false,
            ..Default::default()
        };
        let refusal =
            approve("git fetch origin", crate::Scope::none(), Some(&mut gate)).unwrap_err();
        assert!(
            refusal.starts_with("denied: network access for this `git fetch` was not granted"),
            "{refusal}"
        );
        // #3148: it names every cause, not only a decline no one was asked for.
        assert!(refusal.contains("no operator could be asked"), "{refusal}");
        assert!(refusal.contains("No command ran"), "{refusal}");
    }

    /// No prompt where none can help: the session already has the network,
    /// the command reads no remote, or nobody is there to answer.
    #[test]
    fn a_network_read_prompt_is_not_raised_needlessly() {
        let mut gate = EgressGate {
            allow: true,
            ..Default::default()
        };
        for (source, net) in [
            ("git fetch origin", crate::Scope::All),
            ("git status && git branch -a", crate::Scope::none()),
            ("python -c 'print(\"git fetch\")'", crate::Scope::none()),
        ] {
            assert_eq!(approve(source, net, Some(&mut gate)), Ok(None), "{source}");
        }
        assert!(gate.seen.is_empty(), "{:?}", gate.seen);
        assert_eq!(
            approve("git fetch origin", crate::Scope::none(), None),
            Ok(None)
        );
    }

    #[test]
    fn python_text_mentioning_git_keeps_the_existing_execution_path() {
        for source in [
            "python -c 'print(\"git branch -D example\")'",
            "git status && python -m pytest",
        ] {
            assert!(
                preflight(source, Path::new("."), &Caveats::top(), &mut None, false).is_ok(),
                "{source}"
            );
        }
    }

    #[test]
    fn native_broker_selection_preserves_compound_and_quoted_commit_forms() {
        for source in [
            "git add .gitignore && git commit -m 'Ignore bytecode'",
            "'git' 'commit' -m message",
            "git -C directory -c user.email=author@example.invalid commit -F message.txt",
            "printf 'message' | git commit -F -",
        ] {
            assert!(needs_commit_broker(source), "{source}");
            assert!(
                preflight(source, Path::new("."), &Caveats::top(), &mut None, true).is_ok(),
                "{source}"
            );
        }
        assert!(!needs_commit_broker("python -c 'print(\"git commit\")'"));
        assert!(preflight(
            "git rebase HEAD~1",
            Path::new("."),
            &Caveats::top(),
            &mut None,
            true
        )
        .is_err());
    }

    struct Gate {
        allow: bool,
        requests: Vec<PermissionRequest>,
    }

    const WORKTREE_INVENTORY: &str = r#"for d in */; do if [ -d "$d/.git" ] || [ -f "$d/.git" ]; then echo "=== ${d%/} ==="; git -C "$d" worktree list --porcelain 2>/dev/null; fi; done"#;
    const PROBED_INVENTORY: &str = r#"for d in */; do d=${d%/}; if git -C "$d" rev-parse --is-inside-work-tree >/dev/null 2>&1; then printf '\n=== %s ===\n' "$d"; git -C "$d" worktree list --porcelain; fi; done"#;
    const WORKTREE_REPORT: &str =
        include_str!("../../../tests/native_git_broker_pipeline/worktree_report.txt");
    const COMPOUND_INVENTORY: &str =
        include_str!("../../../tests/native_git_broker_pipeline/worktree_inventory.txt");
    const WORKTREE_SUMMARY: &str =
        include_str!("../../../tests/native_git_broker_pipeline/worktree_summary.txt");
    const FILTERED_INVENTORY: &str =
        include_str!("../../../tests/native_git_broker_pipeline/worktree_filtered.txt");

    #[test]
    fn review_git_loop_checks_the_quoted_directory_and_literal_suffix() {
        for path in [r#""$d".git"#, r#""${d}"/.git"#, r#""${d%/}/.git""#] {
            let source = FILTERED_INVENTORY.replace(r#""$d.git""#, path);
            assert!(read_loop::recognizes(&source), "{source}");
        }
        let trimmed = r#"for d in */; do [ -e "$d"/.git ] || continue; echo "Repository: ${d%/}"; git -C "${d%/}" worktree list; done"#;
        assert!(read_loop::recognizes(trimmed));
        for (from, to) in [
            (r#""$d"/.git"#, r#"$d/.git"#),
            (r#""$d"/.git"#, r#""$d"/.git$(run)"#),
            (r#""$d"/.git"#, r#""$d"/.git*"#),
            (r#""$d"/.git"#, r#""$d"/$other"#),
            ("${d%/}", "${!d}"),
            ("${d%/}", "${d%$(run)}"),
            ("${d%/}", "${d[0]}"),
            ("Repository:", "$(run)"),
            (r#""${d%/}" worktree"#, r#""${d%/}"/elsewhere worktree"#),
        ] {
            let changed = trimmed.replace(from, to);
            assert_ne!(changed, trimmed);
            assert!(!read_loop::recognizes(&changed), "accepted {changed}");
        }
    }

    #[test]
    fn review_git_loop_checks_each_pipeline_and_branch() {
        for source in [
            FILTERED_INVENTORY,
            r#"for dir in ./*/; do test -e "${dir}.git" || continue; git -C "$dir" worktree list --porcelain | grep '^branch ' | wc -l; done"#,
            r#"for d in */; do [ -d "$d.git" ] && { git -C "$d" worktree list | grep -F 'main'; git -C "$d" branch --show-current; }; done"#,
            r#"for d in */; do if [ -f "$d.git" ]; then git -C "$d" rev-parse HEAD; else git -C "$d" worktree list; fi; done"#,
        ] {
            assert!(read_loop::recognizes(source), "{source}");
        }
        for (from, to) in [
            ("$d.git", "$other.git"),
            ("$d.git", "$d.$(run)"),
            ("grep -E", "grep -f"),
            ("grep -E", "grep -E file"),
            ("grep -E", "run | grep -E"),
            ("grep -E", "grep -E $(run)"),
            ("'^(worktree|branch|prunable|HEAD)'", "'-fconfig'"),
            (" ; fi", " file; fi"),
            (" ; fi", " >file; fi"),
            (" ; fi", " | run; fi"),
            (" ; fi", " || run; fi"),
            (" ; fi", " ; else run; fi"),
            ("worktree list --porcelain", "worktree prune"),
        ] {
            let changed = FILTERED_INVENTORY.replace(from, to);
            assert_ne!(changed, FILTERED_INVENTORY);
            assert!(!read_loop::recognizes(&changed), "accepted {changed}");
        }
    }

    #[test]
    fn review_git_loop_checks_each_operation_in_a_direct_inventory() {
        for source in [
            COMPOUND_INVENTORY,
            WORKTREE_SUMMARY,
            r#"for repo in ./*; do test -d "$repo" || continue; git -C "$repo" worktree list; git -C "$repo" worktree prune --verbose --dry-run; done"#,
            r#"for d in ./*; do git -C "$d" worktree list; done; printf 'Preview\n'; for d in ./*; do git -C "$d" worktree prune --dry-run; done"#,
            r#"for d in ./* ./.[!.]*; do [ -d "$d" ] || continue; list="$(git -C "$d" worktree list --porcelain)"; printf '%s\n' "$list"; git -C "$d" worktree prune --dry-run; done"#,
        ] {
            assert!(read_loop::recognizes(source), "{source}");
        }
        for (from, to) in [
            ("./.[!.]*", "./.[!.]*$(run)"),
            ("-d \"$d\"", "-d \"$(run)\""),
            ("|| continue", "|| run"),
            ("${d#./}", "${d#$(run)}"),
            ("worktree list", "worktree remove"),
            ("2>&1\n  printf", "2>&1 &\n  printf"),
            ("2>&1\n  printf", "2>&1\n  run\n  printf"),
            ("'%s\\n'", "'%n'"),
            ("'--- prunable (dry run) ---'", "\"$(run)\""),
            ("--dry-run ", ""),
            ("--verbose", "--verbose --no-dry-run"),
            ("--verbose 2>&1", "--verbose >output"),
            ("done", "done; run"),
            (
                "done",
                "done; for d in ./*; do git -C \"$d\" worktree prune; done",
            ),
        ] {
            let changed = COMPOUND_INVENTORY.replace(from, to);
            assert_ne!(changed, COMPOUND_INVENTORY);
            assert!(!read_loop::recognizes(&changed), "accepted {changed}");
        }
        assert!(!read_loop::recognizes(
            &WORKTREE_SUMMARY.replace("rev-parse HEAD", "reset --hard")
        ));
        assert!(!read_loop::recognizes(
            r#"for d in ./*; do [ -d "$d/.git" ] || continue; printf '%s\n' "$d"; done"#
        ));
    }

    #[test]
    fn review_git_loop_checks_every_stage_of_a_compound_report() {
        assert!(read_loop::recognizes(WORKTREE_REPORT));
        assert!(read_loop::recognizes(
            r#"for root in . ./*; do [ -d "$root/.git" ] || continue; list="$(git -C "$root" worktree list --porcelain)" || continue; printf '%s\n' "$list"; done"#
        ));
        assert!(read_loop::recognizes(
            r#"for root in */; do git -C "$root" worktree prune --dry-run --verbose; done"#
        ));
        assert!(read_loop::recognizes(
            r#"for repo in . ./* ./.??*; do [ -d "$repo/.git" ] || continue; git -C "$repo" worktree list --porcelain; done"#
        ));
        let shorter = WORKTREE_REPORT
            .replace("log -1 --format='%h %cs %s'", "log -1 --oneline")
            .replace("--porcelain=v1 --untracked-files=normal", "--porcelain")
            .replace("upstream", "tracking")
            .replace("@{tracking}", "@{upstream}")
            .replace("1,8s", "1,12s");
        assert!(read_loop::recognizes(&shorter));
        for (from, to) in [
            ("prune --dry-run", "prune"),
            ("--dry-run", "--dry-run --no-dry-run"),
            ("worktree list", "worktree remove"),
            ("git -C", "git -c x=y -C"),
            ("git -C", "env git -C"),
            ("git -C", "$program -C"),
            ("git -C", "git -C $(run)"),
            ("status --porcelain", "reset --hard --porcelain"),
            ("log -1", "log --output=report -1"),
            (
                "--untracked-files=normal",
                "--no-optional-locks --output=report",
            ),
            ("--count", "--count $(run)"),
            ("head branch flags;", "head branch PATH;"),
            ("data=", "PATH="),
            ("count=", "count=$(run); count="),
            ("n+1", "n+$(run)"),
            ("n=0", "n=\"$data\""),
            ("read -r wt head", "read -r wt n"),
            ("n=$((n+1))", "n=$((n+1)); n=\"$wt\""),
            (
                r#"IFS="$(printf '\t')" read -r wt head branch flags"#,
                r#"[ -n "$data" ]"#,
            ),
            ("| grep", "| run | grep"),
            ("| awk '", "| awk 'BEGIN { system(\"run\") } "),
            ("sed -n", "sed -i"),
            ("1,8s/^/    /p", "1,8w report"),
            ("2>/dev/null", "2>log"),
            ("2>&1", "2>&3"),
            ("|| continue", "|| run"),
            ("./.??*", "$(run)"),
            ("done\n", "done\nrun\n"),
            ("data=", "data=$(git -C \"$dir\" worktree prune); data="),
        ] {
            let changed = WORKTREE_REPORT.replace(from, to);
            assert_ne!(changed, WORKTREE_REPORT);
            assert!(!read_loop::recognizes(&changed), "accepted {to}");
        }
    }

    #[test]
    fn review_git_loop_accepts_basename_only_as_a_directory_label() {
        let fixture =
            include_str!("../../../tests/native_git_broker_pipeline/worktree_basename.txt");
        // A slash without a drive is rooted but not absolute on Windows.
        let cwd = if cfg!(windows) {
            "C:/workspace"
        } else {
            "/workspace"
        };
        let source = fixture.replace("/workspace", cwd);
        for variant in [
            source.clone(),
            source.replace(&format!("{cwd}/"), ""),
            source.replace(cwd, &format!(r#""{cwd}""#)),
            source.replace(r#"$(basename "$d")"#, "$d"),
            source.replace(r#"basename "$d""#, r#"basename -- "${d}""#),
        ] {
            assert!(read_loop::recognizes_in(&variant, cwd), "{variant}");
        }
        #[cfg(windows)]
        assert!(!read_loop::recognizes_in(fixture, "/workspace"));
        for (from, to) in [
            ("/workspace/", "/other/"),
            ("/workspace/", "/workspace/../"),
            ("/workspace/", "/workspace/$(run)/"),
            ("basename", "run"),
            ("basename", "A=B basename"),
            ("basename", "basename -a"),
            (r#"basename "$d""#, r#"basename "$other""#),
            (r#"basename "$d""#, r#"basename "$d"; run"#),
            (r#"basename "$d""#, r#"basename "$d" | run"#),
            (r#"basename "$d""#, r#"basename "$d" > file"#),
            (r#"basename "$d""#, r#"basename "$(run)""#),
            (r#"git -C "$d""#, r#"git -C "$(basename "$d")""#),
            ("worktree list", "worktree prune"),
        ] {
            let changed = source.replace(from, to);
            assert_ne!(source, changed);
            assert!(!read_loop::recognizes_in(&changed, cwd), "{changed}");
        }
    }

    #[test]
    fn review_git_loop_recognizes_a_read_only_repository_probe() {
        assert!(read_loop::recognizes(PROBED_INVENTORY));
        assert!(read_loop::recognizes(
            r#"for repo in ./*/; do repo="${repo%/}"; if git -C "${repo}" rev-parse --is-inside-work-tree >/dev/null; then printf '%s\n' "$repo"; git -C "$repo" worktree list; fi; done"#
        ));
        for (from, to) in [
            ("d=${d%/}", "other=${d%/}"),
            ("d=${d%/}", "d=$(run)"),
            ("d=${d%/}", "d=${other%/}"),
            ("d=${d%/}", "d=${d%/} run"),
            ("d=${d%/}", "d=${d%/} x=y"),
            ("d=${d%/}", "d=${d%/} >file"),
            ("d=${d%/}", "d=${d%/}; run"),
            ("if git", "if run || git"),
            ("\"$d\" rev-parse", "\"$other\" rev-parse"),
            ("rev-parse --is-inside-work-tree", "worktree prune"),
            ("rev-parse --is-inside-work-tree", "$probe"),
            (">/dev/null", ">output"),
            ("2>&1", "2>&3"),
            ("2>&1", "2>&1 >output"),
            ("2>&1", "2>&1 && run"),
            ("printf", "printf -v d"),
            ("%s", "%n"),
            ("%s", "%s %s"),
            (r#"'\n=== %s ===\n'"#, r#""$(run)%s""#),
            ("\"$d\"; git", "\"$d\" \"$(run)\"; git"),
            ("worktree list --porcelain", "worktree prune"),
            (
                "worktree list --porcelain",
                "worktree list --porcelain; run",
            ),
        ] {
            let changed = PROBED_INVENTORY.replace(from, to);
            assert_ne!(changed, PROBED_INVENTORY);
            assert!(!read_loop::recognizes(&changed), "{changed}");
        }
    }

    #[test]
    fn review_git_loop_requires_the_entire_program_to_be_inspectable() {
        for source in [
            WORKTREE_INVENTORY,
            "for d in 'a b' repo; do\n git -C \"${d}\" branch --show-current\ndone",
            r#"for repo in ./*/; do if test -e "$repo/.git"; then git -C "$repo" rev-parse HEAD; fi; done"#,
        ] {
            assert!(read_loop::recognizes(source), "{source}");
        }
        for (from, to) in [
            ("*/", "$(get_dirs)"),
            ("*/", "*.sh $(run)"),
            ("-d", "-d $(run)"),
            ("||", "|| run ||"),
            ("${d%/}", "${d%/} $(run)"),
            ("echo", "echo test; run; echo"),
            ("git -C", "X=y git -C"),
            ("git -C", "git -c x=y -C"),
            ("\"$d\" worktree", "$d worktree"),
            ("\"$d\" worktree", "\"$other\" worktree"),
            ("worktree list", "worktree prune"),
            ("worktree list", "$action"),
            ("--porcelain", "--porcelain | run"),
            ("--porcelain", ">(run)"),
            ("/dev/null", "file"),
            ("fi;", "else run; fi;"),
            ("done", "done &"),
            ("done", "done; another"),
            ("done", "done\nanother"),
            ("done", "done >file"),
            ("for d", "for PATH"),
        ] {
            let source = WORKTREE_INVENTORY.replace(from, to);
            assert!(!read_loop::recognizes(&source), "{source}");
        }
    }

    #[tokio::test]
    async fn review_git_loop_requires_an_explicit_decision_before_confined_dispatch() {
        use std::sync::atomic::Ordering;
        let _lock = env_lock().await;
        let _authority = crate::launch_authority::ScopedAuthority::new(false, false);
        let _engine = EnvVar::set("NEWT_SHELL_ENGINE", "brush");
        let probe = super::super::command_probe::Probe::default();
        let mut gate = Gate {
            allow: true,
            requests: vec![],
        };
        assert!(read_loop::confirm(WORKTREE_INVENTORY, "/workspace", &mut None).is_err());
        {
            let _engine = EnvVar::set("NEWT_SHELL_ENGINE", "safe-subset");
            let reason = read_loop::confirm(WORKTREE_INVENTORY, "/workspace", &mut Some(&mut gate))
                .unwrap_err();
            assert!(reason.contains("safe-subset"), "{reason}");
        }
        let prune = WORKTREE_INVENTORY.replace("worktree list --porcelain", "worktree prune");
        let probed_prune = PROBED_INVENTORY.replace("worktree list --porcelain", "worktree prune");
        let destructive_report = WORKTREE_REPORT.replace("prune --dry-run", "prune");
        for (source, allow, expected) in [
            (WORKTREE_INVENTORY, true, 1),
            (WORKTREE_INVENTORY, false, 1),
            (
                r#"for repo in */; do git -C "$repo" worktree list; done"#,
                true,
                2,
            ),
            (
                r#"for repo in */; do git -C "$repo" worktree prune; done"#,
                true,
                2,
            ),
            (prune.as_str(), true, 2),
            (PROBED_INVENTORY, false, 2),
            (PROBED_INVENTORY, true, 3),
            (probed_prune.as_str(), true, 3),
            (destructive_report.as_str(), true, 3),
            (WORKTREE_REPORT, false, 3),
            (WORKTREE_REPORT, true, 4),
            (COMPOUND_INVENTORY, false, 4),
            (COMPOUND_INVENTORY, true, 5),
            (WORKTREE_SUMMARY, true, 6),
            (FILTERED_INVENTORY, false, 6),
            (FILTERED_INVENTORY, true, 7),
        ] {
            gate.allow = allow;
            let text = execute_tool_with_collaborators(
                "run_command",
                &serde_json::json!({"command": source}),
                "/workspace",
                false,
                40,
                &Caveats::top(),
                &mut NoMcp,
                ToolCollaborators {
                    command_probe: Some(&probe),
                    permission_gate: Some(&mut gate),
                    ..Default::default()
                },
                false,
                PromptDisposition::Act,
                None,
            )
            .await
            .unwrap()
            .unwrap();
            assert_eq!(
                probe.confined.load(Ordering::SeqCst),
                expected,
                "{source}: {text}"
            );
            assert_eq!(probe.host.load(Ordering::SeqCst), 0);
            if source == prune {
                assert!(
                    text.contains("this loop") && !text.contains("xargs"),
                    "{text}"
                );
            }
            assert!(gate.requests.is_empty(), "review must not mint permissions");
        }
    }

    #[tokio::test]
    async fn review_git_loop_rejects_declared_writes_without_queuing_a_normal_retry() {
        let _lock = env_lock().await;
        let _authority = crate::launch_authority::ScopedAuthority::new(false, false);
        let _engine = EnvVar::set("NEWT_SHELL_ENGINE", "brush");
        let probe = super::super::command_probe::Probe {
            io_only: true,
            ..Default::default()
        };
        let mut gate = Gate {
            allow: true,
            requests: vec![],
        };
        let mut pending = None;
        let target = if cfg!(windows) {
            r"C:\workspace"
        } else {
            "/workspace"
        };
        let text = execute_tool_with_collaborators(
            "run_command",
            &serde_json::json!({"command": WORKTREE_REPORT, "fs_write": [target]}),
            "/workspace",
            false,
            40,
            &Caveats::top(),
            &mut NoMcp,
            ToolCollaborators {
                command_probe: Some(&probe),
                permission_gate: Some(&mut gate),
                pending_rerun: Some(&mut pending),
                ..Default::default()
            },
            false,
            PromptDisposition::Act,
            None,
        )
        .await
        .unwrap()
        .unwrap();
        assert!(text.contains("declared filesystem authority"), "{text}");
        assert!(gate.requests.is_empty());
        assert!(
            pending.is_none(),
            "a normal retry would lose the inventory restrictions"
        );
    }

    #[test]
    fn native_descendants_cannot_borrow_a_direct_commits_broker() {
        for source in [
            "git commit -m direct; find . -exec git commit -m delegated \\;",
            "git commit -m direct; timeout 30 git commit -m delegated",
        ] {
            assert!(
                preflight(source, Path::new("."), &Caveats::top(), &mut None, true).is_err(),
                "a native descendant has no Brush spawn registration: {source}"
            );
        }
        assert!(
            preflight(
                "echo \"$(git commit -m direct)\"",
                Path::new("."),
                &Caveats::top(),
                &mut None,
                true,
            )
            .is_ok(),
            "actual nested Brush commands keep broker coverage"
        );
    }

    impl PermissionGate for Gate {
        fn confirm_git_read_loop(&mut self, source: &str, cwd: &str) -> bool {
            assert!(
                source == WORKTREE_INVENTORY
                    || source == PROBED_INVENTORY
                    || source == WORKTREE_REPORT
                    || source == COMPOUND_INVENTORY
                    || source == WORKTREE_SUMMARY
                    || source == FILTERED_INVENTORY
                    || source == r#"for repo in */; do git -C "$repo" worktree list; done"#
            );
            assert_eq!(cwd, "/workspace");
            self.allow
        }
        fn ask_dependency_fetch(
            &mut self,
            _prepared: &newt_policy::caveats::Caveats,
            _request: &newt_policy::permissions::PermissionRequest,
        ) -> newt_policy::permissions::PermissionDecision {
            newt_policy::permissions::PermissionDecision::Deny
        }
        fn ask(&mut self, requests: &[PermissionRequest]) -> PermissionDecision {
            self.requests.extend_from_slice(requests);
            if self.allow {
                PermissionDecision::Allow(Caveats::top())
            } else {
                PermissionDecision::Deny
            }
        }
        fn ask_question(
            &mut self,
            _question: &str,
        ) -> newt_policy::permissions::HumanQuestionOutcome {
            newt_policy::permissions::HumanQuestionOutcome::Unavailable
        }
    }

    fn git(cwd: &Path, args: &[&str]) -> String {
        let mut cmd = crate::git_hardening::hardened_git(cwd, args).unwrap();
        // Windows CI: temp fixture owned by a different principal than the git process.
        // Add safe.directory only for this test fixture's command, not in production.
        #[cfg(windows)]
        if let Ok(canonical) = cwd.canonicalize() {
            if let Some(dir) = canonical.to_str() {
                cmd.env("GIT_CONFIG_COUNT", "1")
                    .env("GIT_CONFIG_KEY_0", "safe.directory")
                    .env("GIT_CONFIG_VALUE_0", dir);
            }
        }
        let output = cmd.output().unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    }

    fn repository() -> tempfile::TempDir {
        let repo = tempfile::tempdir().unwrap();
        git(repo.path(), &["init", "-q", "-b", "main"]);
        std::fs::write(repo.path().join("tracked.txt"), "original\n").unwrap();
        git(repo.path(), &["add", "tracked.txt"]);
        git(
            repo.path(),
            &[
                "-c",
                "user.name=Native fixture",
                "-c",
                "user.email=native@example.invalid",
                "commit",
                "--no-gpg-sign",
                "-qm",
                "fixture",
            ],
        );
        for branch in ["master", "stable", "victim", "task"] {
            git(repo.path(), &["branch", branch]);
        }
        git(
            repo.path(),
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/stable",
            ],
        );
        git(repo.path(), &["checkout", "-q", "task"]);
        std::fs::write(repo.path().join("tracked.txt"), "saved work\n").unwrap();
        git(
            repo.path(),
            &[
                "-c",
                "user.name=Native fixture",
                "-c",
                "user.email=native@example.invalid",
                "stash",
                "push",
                "-qm",
                "saved work",
            ],
        );
        repo
    }

    async fn run(source: &str, repo: &Path, gate: Option<&mut dyn PermissionGate>) -> String {
        execute_tool_with_collaborators(
            "run_command",
            &serde_json::json!({"command": source}),
            &repo.to_string_lossy(),
            false,
            40,
            &Caveats::top(),
            &mut NoMcp,
            ToolCollaborators {
                permission_gate: gate,
                ..Default::default()
            },
            false,
            PromptDisposition::Act,
            None,
        )
        .await
        .unwrap()
        .unwrap()
    }

    /// Grounds permission refresh in Git's real index: a workspace grant
    /// approved during the turn must reach the confined child, while a later
    /// mutation without that grant must leave the index unchanged.
    #[tokio::test]
    async fn native_staging_uses_current_workspace_grants() {
        let _lock = env_lock().await;
        let _ocap = EnvVar::unset("NEWT_DISABLE_OCAP");
        let _full = EnvVar::unset("NEWT_FULL_ACCESS");
        let _engine = EnvVar::set("NEWT_SHELL_ENGINE", "safe-subset");
        let repo = repository();
        // Model a non-elevated user's repository, not an admin-owned CI fixture.
        #[cfg(windows)]
        crate::git_hardening::own_git_test_fixture(repo.path());
        let workspace = repo.path().canonicalize().unwrap();
        let workspace = workspace.to_string_lossy().into_owned();
        std::fs::write(repo.path().join("pending.txt"), "pending work\n").unwrap();
        let baseline = Caveats {
            fs_write: crate::Scope::none(),
            ..Caveats::top()
        };

        struct RecalledWorkspaceGrant {
            workspace: Option<String>,
            refreshes: usize,
            requests: Vec<PermissionRequest>,
        }
        impl PermissionGate for RecalledWorkspaceGrant {
            fn ask_dependency_fetch(
                &mut self,
                _prepared: &newt_policy::caveats::Caveats,
                _request: &newt_policy::permissions::PermissionRequest,
            ) -> newt_policy::permissions::PermissionDecision {
                newt_policy::permissions::PermissionDecision::Deny
            }
            fn refresh_caveats(&mut self, baseline: &Caveats) -> PermissionDecision {
                self.refreshes += 1;
                let mut current = baseline.clone();
                if let Some(workspace) = &self.workspace {
                    current.fs_write = crate::Scope::only([workspace.clone()]);
                }
                PermissionDecision::Allow(current)
            }
            fn ask(&mut self, requests: &[PermissionRequest]) -> PermissionDecision {
                self.requests.extend_from_slice(requests);
                PermissionDecision::Deny
            }
            fn ask_question(&mut self, _: &str) -> newt_policy::permissions::HumanQuestionOutcome {
                newt_policy::permissions::HumanQuestionOutcome::Unavailable
            }
        }

        for allowed in [true, false] {
            let mut gate = RecalledWorkspaceGrant {
                workspace: allowed.then(|| workspace.clone()),
                refreshes: 0,
                requests: vec![],
            };
            let command = if allowed {
                "git add -- pending.txt"
            } else {
                "git rm --cached -- pending.txt"
            };
            let out = execute_tool_with_collaborators(
                "run_command",
                &serde_json::json!({
                    "command": command,
                    "fs_write": [workspace],
                }),
                &workspace,
                false,
                40,
                &baseline,
                &mut NoMcp,
                ToolCollaborators {
                    permission_gate: Some(&mut gate),
                    ..Default::default()
                },
                false,
                PromptDisposition::Act,
                None,
            )
            .await
            .unwrap()
            .unwrap();
            let staged = git(repo.path(), &["diff", "--cached", "--name-only"]);
            assert_eq!(staged.trim(), "pending.txt", "{out}");
            assert!(!repo.path().join(".git/index.lock").exists(), "{out}");
            if allowed {
                assert!(
                    super::super::tool_result_ok(&out),
                    "confined git add must succeed: {out}"
                );
            }
            assert_eq!(gate.refreshes, 1, "allowed={allowed}: {out}");
            if allowed {
                assert!(gate.requests.is_empty(), "recalled grant must be reused");
            } else {
                assert!(out.contains("capability denied"), "{out}");
                assert_eq!(gate.requests.len(), 1);
                assert_eq!(gate.requests[0].kind, super::super::DenialKind::FsWrite);
                assert_eq!(gate.requests[0].target, workspace);
            }
        }
    }

    #[tokio::test]
    async fn denied_native_deletion_preserves_real_branches_and_stash() {
        let _lock = env_lock().await;
        let _ocap = EnvVar::unset("NEWT_DISABLE_OCAP");
        let _engine = EnvVar::set("NEWT_SHELL_ENGINE", "safe-subset");
        let repo = repository();
        let before = git(repo.path(), &["show-ref"]);
        let stash = git(repo.path(), &["stash", "list"]);
        for source in [
            "git branch -D victim",
            "git branch -d victim",
            "git stash drop 'stash@{0}'",
            "git stash clear",
        ] {
            let mut gate = Gate {
                allow: false,
                requests: vec![],
            };
            let out = run(source, repo.path(), Some(&mut gate)).await;
            assert!(out.starts_with("refused:"), "{source}: {out}");
            assert_eq!(gate.requests.len(), 1, "{source}: {out}");
            assert!(gate.requests[0].reason.contains("DESTROYS"));
            assert_eq!(git(repo.path(), &["show-ref"]), before, "{source}");
            assert_eq!(git(repo.path(), &["stash", "list"]), stash, "{source}");
        }
        let out = run("git branch -D victim", repo.path(), None).await;
        assert!(out.starts_with("refused:"), "{out}");
        assert_eq!(git(repo.path(), &["show-ref"]), before);
    }

    #[tokio::test]
    async fn protected_or_unresolved_native_ref_mutations_preserve_real_refs() {
        let _lock = env_lock().await;
        let _ocap = EnvVar::unset("NEWT_DISABLE_OCAP");
        let repo = repository();
        let before = git(repo.path(), &["show-ref"]);
        for source in [
            "git branch -D main",
            "git branch -D master",
            "git branch -D stable",
            "git update-ref -d refs/heads/main",
            "git symbolic-ref HEAD refs/heads/main",
            "git branch -f main HEAD",
            "git branch -M main",
            "git switch -C main HEAD",
            "git checkout -B main HEAD",
            "git checkout --force main",
            "git reflog delete 'HEAD@{0}'",
            "git branch -D \"$TARGET\"",
            "git stash \"$ACTION\"",
            "git branch --list -D victim",
        ] {
            let mut gate = Gate {
                allow: true,
                requests: vec![],
            };
            let out = run(source, repo.path(), Some(&mut gate)).await;
            assert!(out.starts_with("refused:"), "{source}: {out}");
            assert!(
                gate.requests.is_empty(),
                "unresolved policy must not be approvable: {source}"
            );
            assert_eq!(git(repo.path(), &["show-ref"]), before, "{source}");
            assert_eq!(
                git(repo.path(), &["symbolic-ref", "--short", "HEAD"]).trim(),
                "task"
            );
        }
    }

    #[tokio::test]
    async fn ordinary_native_branch_creation_switching_and_queries_keep_git_behavior() {
        let _lock = env_lock().await;
        let _ocap = EnvVar::unset("NEWT_DISABLE_OCAP");
        let _engine = EnvVar::set("NEWT_SHELL_ENGINE", "safe-subset");
        let repo = repository();
        git(
            repo.path(),
            &[
                "remote",
                "add",
                "origin",
                "https://example.invalid/native-fixture.git",
            ],
        );
        git(repo.path(), &["config", "native.fixture", "configured"]);
        let main_before = git(repo.path(), &["rev-parse", "refs/heads/main"]);
        let mut gate = Gate {
            allow: false,
            requests: vec![],
        };
        for source in [
            "git branch 'native-created' HEAD",
            "git switch native-created",
            "git switch -c native-switched",
            "git checkout -b native-checkout",
            "git checkout -bfeature-attached-checkout",
            "git switch -cfeature-attached-switch",
        ] {
            let out = run(source, repo.path(), Some(&mut gate)).await;
            assert!(!out.contains("refused:"), "{source}: {out}");
        }
        for branch in [
            "native-created",
            "native-switched",
            "native-checkout",
            "feature-attached-checkout",
            "feature-attached-switch",
        ] {
            assert_eq!(
                git(repo.path(), &["rev-parse", &format!("refs/heads/{branch}")]),
                main_before
            );
        }
        assert_eq!(
            git(repo.path(), &["symbolic-ref", "--short", "HEAD"]).trim(),
            "feature-attached-switch"
        );
        for (source, expected) in [
            (
                "git remote -v",
                "https://example.invalid/native-fixture.git",
            ),
            ("git config --get native.fixture", "configured"),
            ("git status --short --branch", "feature-attached-switch"),
            ("git reflog show -1 --format=%gs", "moving from"),
            ("git symbolic-ref --short HEAD", "feature-attached-switch"),
        ] {
            let out = run(source, repo.path(), Some(&mut gate)).await;
            assert!(out.contains(expected), "{source}: {out}");
            assert!(!out.contains("refused:"), "{source}: {out}");
        }
        assert!(
            gate.requests.is_empty(),
            "ordinary commands must not trigger destructive confirmation"
        );
        assert_eq!(
            git(repo.path(), &["rev-parse", "refs/heads/main"]),
            main_before
        );
    }

    #[tokio::test]
    async fn quoted_native_commit_preserves_head_and_staged_work() {
        let _lock = env_lock().await;
        let _ocap = EnvVar::unset("NEWT_DISABLE_OCAP");
        let repo = repository();
        std::fs::write(repo.path().join("pending.txt"), "pending work\n").unwrap();
        git(repo.path(), &["add", "pending.txt"]);
        let before = git(repo.path(), &["rev-parse", "HEAD"]);
        for source in [
            "git 'commit' --no-gpg-sign -m 'must not publish'",
            "'git' commit --no-gpg-sign -m 'must not publish'",
        ] {
            let out = run(source, repo.path(), None).await;
            assert!(out.contains("attribution"), "{source}: {out}");
            assert_eq!(git(repo.path(), &["rev-parse", "HEAD"]), before);
            assert_eq!(
                git(repo.path(), &["diff", "--cached", "--name-only"]).trim(),
                "pending.txt"
            );
        }
        // #3784. Redirections are not recovery arguments. The read-only
        // stopped patch, like an abort, needs no commit integration.
        for command in [
            "git rebase --show-current-patch 2>/dev/null",
            "git merge --abort 2>&1",
            "git rebase --abort 2>/dev/null",
        ] {
            assert!(
                preflight(command, repo.path(), &Caveats::top(), &mut None, false).is_ok(),
                "{command}"
            );
        }
        for verb in ["merge", "rebase", "cherry-pick", "revert"] {
            assert!(preflight(
                &format!("git '{verb}' HEAD"),
                repo.path(),
                &Caveats::top(),
                &mut None,
                false
            )
            .unwrap_err()
            .contains("attribution"));
            for flag in ["--abort", "--quit"] {
                assert!(preflight(
                    &format!("git '{verb}' '{flag}'"),
                    repo.path(),
                    &Caveats::top(),
                    &mut None,
                    false
                )
                .is_ok());
            }
        }
    }

    #[tokio::test]
    async fn approved_native_deletion_changes_only_requested_branch_or_stash() {
        let _lock = env_lock().await;
        let _ocap = EnvVar::unset("NEWT_DISABLE_OCAP");
        let _engine = EnvVar::set("NEWT_SHELL_ENGINE", "safe-subset");
        let repo = repository();
        let mut gate = Gate {
            allow: true,
            requests: vec![],
        };
        let out = run("git branch -D 'victim'", repo.path(), Some(&mut gate)).await;
        assert!(out.contains("Deleted branch victim"), "{out}");
        assert!(!git(repo.path(), &["branch", "--list", "victim"]).contains("victim"));
        assert_eq!(gate.requests.len(), 1);
        assert_eq!(gate.requests[0].target, "branch-delete");
        assert!(
            git(repo.path(), &["show-ref", "--verify", "refs/heads/main"])
                .contains("refs/heads/main")
        );
        let out = run("git stash drop 'stash@{0}'", repo.path(), Some(&mut gate)).await;
        assert!(out.contains("Dropped stash@{0}"), "{out}");
        assert!(git(repo.path(), &["stash", "list"]).is_empty());
        assert_eq!(gate.requests.len(), 2);
        assert_eq!(gate.requests[1].target, "stash-drop");
    }

    /// #3117: a model wraps its delete in `set -e`, `cd`, `-C`, an echo or a
    /// `2>&1`. That was refused as "not yet supported", and the model gave
    /// up. The operator now confirms once, shown the whole command.
    #[tokio::test]
    async fn a_wrapped_native_deletion_asks_once_showing_the_whole_command() {
        let _lock = env_lock().await;
        let _ocap = EnvVar::unset("NEWT_DISABLE_OCAP");
        let _engine = EnvVar::set("NEWT_SHELL_ENGINE", "safe-subset");
        let repo = repository();
        let witnessed = "set -e\necho \"=== deleting ===\"\ngit branch -D \\\n  victim \\\n  spare 2>&1\necho \"done.\"";
        let cd = format!(
            "cd {} && git branch -D victim spare 2>&1 && echo ok",
            repo.path().display()
        );
        // safe-subset refuses `set`, a builtin; the witnessed session ran
        // Brush. The prompt is this check's, so that shape asserts only it.
        for (source, runs) in [
            (witnessed, false),
            (&cd, true),
            ("git -C . branch -D victim spare", true),
        ] {
            git(repo.path(), &["branch", "-f", "victim"]);
            git(repo.path(), &["branch", "-f", "spare"]);
            let before = git(repo.path(), &["show-ref"]);
            let mut gate = Gate {
                allow: false,
                requests: vec![],
            };
            let out = run(source, repo.path(), Some(&mut gate)).await;
            assert!(out.starts_with("refused:"), "{source}: {out}");
            assert_eq!(gate.requests.len(), 1, "{source}: {out}");
            // A leading `cd` arrives as the cwd, which the prompt names.
            let shown = source.split_once(" && ").map_or(source, |(_, rest)| rest);
            let reason = &gate.requests[0].reason;
            assert!(
                reason.contains(if runs { shown } else { source }),
                "{reason}"
            );
            assert!(reason.contains("(run in "), "{reason}");
            assert_eq!(git(repo.path(), &["show-ref"]), before, "{source}");
            if !runs {
                continue;
            }
            gate.allow = true;
            let out = run(source, repo.path(), Some(&mut gate)).await;
            assert!(out.contains("Deleted branch spare"), "{source}: {out}");
            assert_eq!(gate.requests.len(), 2, "{source}: {out}");
            assert!(!git(repo.path(), &["branch", "--list", "victim"]).contains("victim"));
        }
    }

    /// #3117, found live: a real session may read only its workspace, and the
    /// protected-branch lookup spawned git, which needs unrestricted reads. So
    /// every delete was refused before the operator was asked; the tests above
    /// pass only because they run with `Caveats::top()`.
    #[test]
    fn a_delete_under_a_workspace_read_grant_reaches_the_operator() {
        let repo = repository();
        let root = repo.path().canonicalize().unwrap();
        let mut caveats = Caveats::top();
        caveats.fs_read = crate::Scope::only([root.to_string_lossy().into_owned()]);
        let mut gate = Gate {
            allow: false,
            requests: vec![],
        };
        let mut asked: Option<&mut dyn PermissionGate> = Some(&mut gate);
        let err = preflight("git branch -D victim", &root, &caveats, &mut asked, false);
        assert_eq!(
            err,
            Err("refused: the operator declined git branch-delete".into())
        );
        assert_eq!(gate.requests.len(), 1);
        // The remote default, read from origin/HEAD within the grant, stays
        // refused by name without asking.
        let mut asked: Option<&mut dyn PermissionGate> = Some(&mut gate);
        let err = preflight("git branch -D stable", &root, &caveats, &mut asked, false);
        assert!(err
            .unwrap_err()
            .contains("protected default branch 'stable'"));
        assert_eq!(gate.requests.len(), 1);
    }

    // Preflight only. These commands are never executed.
    #[test]
    fn active_worker_checkout_is_protected_before_git_confirmation() {
        let exe = std::env::current_exe().unwrap().canonicalize().unwrap();
        let checkout = exe.parent().unwrap();
        let parent = checkout.parent().unwrap();
        let directory = checkout.file_name().unwrap().to_str().unwrap();
        let mut gate = Gate {
            allow: true,
            requests: Vec::new(),
        };
        for source in [
            format!(
                "git -C . worktree remove '{}' && echo removed",
                checkout.display()
            ),
            format!("git worktree remove --force -- '{directory}'"),
            format!("git -C '{directory}' -C .. worktree remove -ff './{directory}'"),
            format!("git worktree remove '{directory}' --force"),
        ] {
            let mut ask: Option<&mut dyn PermissionGate> = Some(&mut gate);
            let result = preflight(&source, parent, &Caveats::top(), &mut ask, false);
            assert!(
                result.is_err_and(|e| e.contains("Newt executable")
                    && e.contains("restart Newt")
                    && crate::agentic::first_line(&e) == e),
                "{source}"
            );
            assert!(gate.requests.is_empty(), "{source}");
        }
        let other = format!("git worktree remove '{directory}-old'");
        let mut ask: Option<&mut dyn PermissionGate> = Some(&mut gate);
        assert_eq!(
            preflight(&other, parent, &Caveats::top(), &mut ask, false),
            Ok(())
        );
        assert_eq!(gate.requests.len(), 1);
        let reason = &gate.requests[0].reason;
        assert!(
            reason.contains("ignored files") && !reason.contains("stash"),
            "{reason}"
        );
    }

    /// #3145: the ops are named by their words, and a dry run or a soft reset is not one.
    #[test]
    fn other_work_destroying_ops_are_named_by_their_words() {
        let words = |args: &[&str]| args.iter().map(ToString::to_string).collect::<Vec<_>>();
        for (verb, args, op) in [
            ("worktree", &["remove", "../old"][..], "worktree-remove"),
            (
                "worktree",
                &["remove", "--force", "../old"][..],
                "worktree-remove",
            ),
            ("worktree", &["prune"][..], "worktree-prune"),
            ("worktree", &["prune", "--verbose"][..], "worktree-prune"),
            ("reset", &["--hard"][..], "reset-hard"),
            ("reset", &["--hard", "HEAD~1"][..], "reset-hard"),
            ("clean", &["-fd"][..], "clean"),
            ("clean", &["--force", "-x"][..], "clean"),
        ] {
            assert_eq!(
                other_data_loss_op(verb, &words(args)),
                Some(op),
                "{verb} {args:?}"
            );
        }
        for (verb, args) in [
            ("worktree", &["list"][..]),
            ("worktree", &["add", "../new"][..]),
            ("worktree", &["prune", "--dry-run"][..]),
            ("worktree", &["prune", "-n"][..]),
            ("worktree", &[][..]),
            ("reset", &["--soft", "HEAD~1"][..]),
            ("reset", &["HEAD", "file"][..]),
            ("reset", &[][..]),
            ("clean", &["-n"][..]),
            ("clean", &["-nfd"][..]),
            ("clean", &["--dry-run"][..]),
            ("clean", &["-i"][..]),
            ("status", &[][..]),
        ] {
            assert_eq!(
                other_data_loss_op(verb, &words(args)),
                None,
                "{verb} {args:?}"
            );
        }
    }

    /// #3145, found live: a model removed twelve worktrees and the operator was never
    /// asked. Each of these now reaches the operator, once, and is refused when
    /// declined or when nobody can be asked; the harmless forms are not asked.
    #[test]
    fn work_destroying_ops_reach_the_operator() {
        let repo = repository();
        let root = repo.path().canonicalize().unwrap();
        for (source, op) in [
            ("git reset --hard", "reset-hard"),
            ("git clean -fd", "clean"),
            ("git worktree remove ../old", "worktree-remove"),
            ("git worktree prune", "worktree-prune"),
        ] {
            let mut gate = Gate {
                allow: false,
                requests: vec![],
            };
            let mut asked: Option<&mut dyn PermissionGate> = Some(&mut gate);
            let err = preflight(source, &root, &Caveats::top(), &mut asked, false);
            assert_eq!(
                err,
                Err(format!("refused: the operator declined git {op}")),
                "{source}"
            );
            assert_eq!(gate.requests.len(), 1, "{source}");
            assert_eq!(gate.requests[0].target, op, "{source}");
            assert!(gate.requests[0].reason.contains(source), "{source}");

            gate.allow = true;
            let mut asked: Option<&mut dyn PermissionGate> = Some(&mut gate);
            assert_eq!(
                preflight(source, &root, &Caveats::top(), &mut asked, false),
                Ok(()),
                "{source}"
            );

            let none = preflight(source, &root, &Caveats::top(), &mut None, false);
            assert!(
                none.unwrap_err()
                    .contains("needs an operator to confirm it"),
                "{source}"
            );
        }
        for source in [
            "git reset --soft HEAD~1",
            "git reset HEAD file",
            "git clean -n",
            "git worktree list",
            "git worktree prune --dry-run",
            "git status",
        ] {
            let mut gate = Gate {
                allow: false,
                requests: vec![],
            };
            let mut asked: Option<&mut dyn PermissionGate> = Some(&mut gate);
            assert_eq!(
                preflight(source, &root, &Caveats::top(), &mut asked, false),
                Ok(()),
                "{source}"
            );
            assert!(gate.requests.is_empty(), "{source} asked");
        }
        // In a loop or a substitution newt cannot show what runs: refused, with the retry.
        let err = preflight(
            "echo $(git reset --hard)",
            &root,
            &Caveats::top(),
            &mut None,
            false,
        );
        assert!(err
            .unwrap_err()
            .contains("cannot show the operator what it destroys"));
    }

    /// #3145: a prune prompt lists what the host's own dry run would drop, which the
    /// confined git cannot see in full.
    #[test]
    fn a_prune_prompt_lists_what_the_host_would_drop() {
        let repo = repository();
        let root = repo.path().canonicalize().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let gone = outside.path().join("gone");
        git(
            &root,
            &[
                "worktree",
                "add",
                "-q",
                gone.to_str().unwrap(),
                "-b",
                "gone-branch",
            ],
        );
        std::fs::remove_dir_all(&gone).unwrap();
        let mut gate = Gate {
            allow: false,
            requests: vec![],
        };
        let mut asked: Option<&mut dyn PermissionGate> = Some(&mut gate);
        let err = preflight(
            "git worktree prune",
            &root,
            &Caveats::top(),
            &mut asked,
            false,
        );
        assert_eq!(
            err,
            Err("refused: the operator declined git worktree-prune".into())
        );
        let reason = &gate.requests[0].reason;
        assert!(reason.contains("would drop"), "{reason}");
        assert!(reason.contains("worktrees/gone"), "{reason}");
    }

    /// #3146, found live: a fetch followed by a loop holding an `if` died at the fence
    /// with no network prompt, because the shell inspector cannot read an `if` and the
    /// command was read as having no git verb. The verb is now read from the bare words.
    #[test]
    fn a_git_verb_in_an_uninspectable_command_is_still_seen() {
        let live = "git fetch --prune origin 2>&1 | head -5; echo \"=== local branches ===\"; \
                    for b in $(git for-each-ref refs/heads); do merged=$(git log -1 $b); \
                    if [ -z \"$merged\" ]; then echo $b; fi; done";
        assert!(
            inspect_shell(live).is_err(),
            "the premise: the inspector cannot read it"
        );
        assert_eq!(
            git_verb_in(live, NETWORK_READ_VERBS).as_deref(),
            Some("fetch")
        );
        for (source, verb) in [
            ("git fetch; if [ -z \"$x\" ]; then echo a; fi", "fetch"),
            ("if [ -n \"$x\" ]; then git pull --ff-only; fi", "pull"),
            (
                "while read r; do git ls-remote $r; done < remotes; if true; then :; fi",
                "ls-remote",
            ),
            ("case $x in a) git clone u d;; esac", "clone"),
            ("(cd sub && git fetch origin)", "fetch"),
        ] {
            assert_eq!(
                git_verb_in(source, NETWORK_READ_VERBS).as_deref(),
                Some(verb),
                "{source}"
            );
        }
        for source in [
            "if true; then git status; fi",
            "if true; then echo \"git fetch\"; fi",
            "case x in a) git log --oneline;; esac",
            "if true; then python -c 'print(\"git fetch\")'; fi",
        ] {
            assert_eq!(git_verb_in(source, NETWORK_READ_VERBS), None, "{source}");
        }
        // The fallback's real reach, pinned so it cannot widen unnoticed. It runs on every
        // source the inspector refuses, an interpreter or a dispatcher included, and git
        // text counts wherever no quote touches the `git` or the verb: in a quoted
        // sentence, in an interpreter string, in a comment, in a here-document.
        for source in [
            "python3 -c \"print('then run git fetch origin')\"",
            "sh -c 'cd sub && git fetch origin'",
            "if true; then :; fi # later: git fetch origin",
            "if true; then cat <<EOF\nrun git fetch origin\nEOF\nfi",
        ] {
            assert!(inspect_shell(source).is_err(), "{source}");
            assert_eq!(
                git_verb_in(source, NETWORK_READ_VERBS).as_deref(),
                Some("fetch"),
                "{source}"
            );
        }
    }

    /// #3146: the triggers that key on `git_verb_in` now fire inside a construct the shell
    /// inspector cannot read. A push goes to the push broker, which refuses what is not a
    /// standalone push with a retry that works. A commit is named for refusal and gets NO
    /// broker: the broker covers only a commit the inspection shows to be the shell's own,
    /// and the third source is the `native_git_commit` proof's, where a broker bound on
    /// the bare words let `direct` land before the dispatcher's commit was refused.
    #[test]
    fn a_push_in_an_uninspectable_construct_reaches_its_broker_and_a_commit_is_refused() {
        for source in [
            "if [ -z \"$x\" ]; then git commit -m x; fi",
            "while true; do git commit -am wip; break; done",
            "git commit --allow-empty -m direct; find . -maxdepth 0 -exec timeout 30 git commit --allow-empty -m delegated \\;",
        ] {
            assert!(inspect_shell(source).is_err(), "{source}");
            assert!(commit_in_an_uninspectable_source(source), "{source}");
            assert!(!needs_commit_broker(source), "{source}");
            assert!(!needs_push_broker(source), "{source}");
        }
        // A commit the inspector can read keeps its broker and is not refused here.
        for source in ["git commit -m x", "git add -A && git commit -m x"] {
            assert!(needs_commit_broker(source), "{source}");
            assert!(!commit_in_an_uninspectable_source(source), "{source}");
        }
        for source in [
            "if [ -z \"$x\" ]; then git push origin HEAD; fi",
            "case $b in main) git push;; esac",
        ] {
            assert!(inspect_shell(source).is_err(), "{source}");
            assert!(needs_push_broker(source), "{source}");
            assert!(!needs_commit_broker(source), "{source}");
        }
        assert!(!needs_commit_broker("if true; then git status; fi"));
        assert!(!commit_in_an_uninspectable_source(
            "if true; then git status; fi"
        ));
        assert!(!needs_push_broker("if true; then git status; fi"));
    }

    /// #3146: the prompt itself, end to end: a declined network read refuses the whole
    /// command and nothing runs.
    #[test]
    fn a_network_read_inside_an_if_asks_the_operator() {
        let source = "if [ -z \"$x\" ]; then git fetch origin; fi";
        let mut gate = EgressGate {
            allow: false,
            ..Default::default()
        };
        let refusal = approve(source, crate::Scope::none(), Some(&mut gate)).unwrap_err();
        // Not the cause wording (#3148 reworded it): that it was refused, that the verb was
        // found inside the `if`, and that nothing ran.
        assert!(refusal.starts_with("denied:"), "{refusal}");
        assert!(refusal.contains("`git fetch`"), "{refusal}");
        assert!(refusal.contains("No command ran"), "{refusal}");
        assert_eq!(gate.seen.len(), 1, "asked once");
    }

    /// #3145: the tripwire sees the new ops behind a dispatcher, as it does a delete.
    #[test]
    fn other_work_destroying_ops_behind_a_dispatcher_are_seen() {
        for source in [
            "git worktree list | xargs -n1 git worktree remove",
            "xargs git reset --hard",
            "env GIT_TRACE=0 /usr/bin/git clean -fd",
            "nice git worktree prune",
        ] {
            assert!(hides_git_delete(source), "{source}");
        }
        for source in [
            "xargs git worktree list",
            "env git reset --soft",
            "nice git clean -n",
            "git worktree prune --dry-run | xargs echo",
        ] {
            assert!(!hides_git_delete(source), "{source}");
        }
    }

    /// Pure: the tripwire reads bare words, so it sees through a dispatcher,
    /// not a read beside one or quoted interpreter text.
    #[test]
    fn a_delete_behind_a_dispatcher_is_seen() {
        for source in [
            "git branch --merged | grep -v main | xargs git branch -d",
            "xargs -n1 git -C repo branch --delete",
            "git branch -D \\\n  victim | nohup cat",
            "env GIT_TRACE=0 /usr/bin/git stash drop",
            "nice git branch -vD victim",
        ] {
            assert!(hides_git_delete(source), "{source}");
        }
        for source in [
            "git branch | xargs echo",
            "xargs git branch --list",
            "sh -c 'git stash list'",
            "sh -c 'git branch -D victim'",
            "python -c 'print(\"git branch -D example\")'",
            "env git log --oneline -d",
            "echo branch -D",
        ] {
            assert!(!hides_git_delete(source), "{source}");
        }
    }

    /// #3117: operands newt cannot show stay refused, and the refusal names
    /// the retry that works instead of calling deletion unsupported.
    #[tokio::test]
    async fn a_deletion_newt_cannot_name_is_refused_with_the_retry() {
        let _lock = env_lock().await;
        let _ocap = EnvVar::unset("NEWT_DISABLE_OCAP");
        let repo = repository();
        let before = git(repo.path(), &["show-ref"]);
        for source in [
            "for b in victim; do git branch -D \"$b\"; done",
            "echo \"$(git branch -D victim)\"",
            "timeout 30 git branch -D victim",
            "git branch --merged | xargs git branch -d",
            "env GIT_TRACE=0 git stash clear",
            "find . -maxdepth 0 -exec git branch -D victim \\;",
        ] {
            let mut gate = Gate {
                allow: true,
                requests: vec![],
            };
            let out = run(source, repo.path(), Some(&mut gate)).await;
            assert!(out.starts_with("refused:"), "{source}: {out}");
            assert!(out.contains("`git branch -D"), "{source}: {out}");
            assert!(!out.contains("not yet supported"), "{source}: {out}");
            assert!(gate.requests.is_empty(), "{source}");
            assert_eq!(git(repo.path(), &["show-ref"]), before, "{source}");
        }
    }
}

/// issue-1188: real git + real tempdir repos + a real kernel fence, per the
/// workspace's real-resource testing tier. Grounds the broker's plan, the
/// confined copy, the dial (traced at a local smart-HTTP endpoint from the
/// broker's own request) and every F6 sink against the actual processes.
#[cfg(all(test, unix))]
mod governed_push_tests {
    /// #3370: asking for the longest time the tool offers must not shorten
    /// the pre-push hook. In a live run the model passed 300; three pushes in
    /// a row were refused with "configured command deadline expired", while
    /// the same push with no `timeout_secs` had succeeded.
    #[test]
    fn a_request_at_the_cap_gets_the_build_budget() {
        use crate::agentic::tools::shell::{build_wall, LIFECYCLE_BUILD_TIMEOUT};
        let budget = crate::RunCommandBudget::default();
        let asked_for_the_most = build_wall(Some(crate::RunCommandBudget::MAX_SECS), budget);
        assert!(
            asked_for_the_most < LIFECYCLE_BUILD_TIMEOUT,
            "the fixture must be the case that shortened the hook"
        );
        assert_eq!(
            super::pre_push_wall(asked_for_the_most),
            LIFECYCLE_BUILD_TIMEOUT
        );
        assert_eq!(
            super::pre_push_wall(build_wall(None, budget)),
            LIFECYCLE_BUILD_TIMEOUT
        );
    }

    /// The first version of that fix gave every push the build budget, and
    /// the real-tier contract "an explicit per-call hang guard still owns the
    /// broker and hook descendants" went red on main: a hook that slept 30 s
    /// under `timeout_secs: 1` was no longer ended. A guard below the cap is
    /// kept exactly.
    #[test]
    fn an_explicit_hang_guard_below_the_cap_is_kept() {
        use crate::agentic::tools::shell::build_wall;
        let budget = crate::RunCommandBudget::default();
        for secs in [1, 30, crate::RunCommandBudget::MAX_SECS - 1] {
            let guard = build_wall(Some(secs), budget);
            assert_eq!(guard, std::time::Duration::from_secs(secs));
            assert_eq!(super::pre_push_wall(guard), guard, "{secs} s");
        }
    }

    use super::super::git_words::{needs_pr_create_broker, needs_push_broker};
    use super::*;
    use newt_policy::caveats::Scope;
    use std::io::{Read as _, Write as _};
    use std::net::{TcpListener, TcpStream};
    use std::os::unix::fs::PermissionsExt;
    use std::sync::{Arc, Mutex};

    fn execute_governed_push(
        source: &str,
        cwd: &Path,
        caveats: &Caveats,
        gate: &mut Option<&mut dyn PermissionGate>,
        observed: Option<&std::sync::OnceLock<crate::git_staging::Outcome>>,
    ) -> String {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(super::execute_governed_push(
                source,
                cwd,
                caveats,
                gate,
                observed,
                None,
                std::time::Duration::from_secs(crate::RunCommandBudget::DEFAULT_SECS),
            ))
            .0
    }

    /// A write root nothing in these fixtures lives under, so every trust
    /// check sees real (not model-writable) paths.
    const NO_WRITE_ROOT: &str = "/nonexistent/newt-2641-write-root";
    /// An unregistered, non-URL secret the fake helper prints on stderr.
    const CANARY: &str = "NEWT-2641-CANARY-4f9e1c";

    /// Fixture reads, a non-writable staging source, and the approved host.
    fn read_only(roots: &[&Path]) -> Caveats {
        Caveats {
            fs_write: Scope::only([NO_WRITE_ROOT.to_string()]),
            net: Scope::only(["github.com".to_string()]),
            ..super::super::git_fixture::read_caveats(roots)
        }
    }

    fn with_net(roots: &[&Path], net: Scope<String>) -> Caveats {
        Caveats {
            net,
            ..read_only(roots)
        }
    }

    /// Tests that reach the confined steps need a kernel fence; elsewhere
    /// the broker refuses (`Unavailable::NoConfinement`) and they skip.
    fn fence() -> bool {
        let ok = crate::confined_exec::kernel_fs_fence_available();
        if !ok {
            eprintln!("skip: no kernel fs fence on this host");
        }
        ok
    }

    use crate::test_guard::owner_only_tempdir as tempdir;

    fn git(cwd: &Path, args: &[&str]) -> String {
        let output = crate::git_hardening::hardened_git(cwd, args)
            .unwrap()
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn commit(cwd: &Path, file: &str, text: &str) -> String {
        std::fs::write(cwd.join(file), text).unwrap();
        git(cwd, &["add", file]);
        git(
            cwd,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.invalid",
                "commit",
                "-qm",
                text,
            ],
        );
        git(cwd, &["rev-parse", "HEAD"])
    }

    /// Process env for one broker test (process-env lock held): a private
    /// HOME, `PATH` = a fake-gh dir + `/usr/bin:/bin`, `NEWT_CONFIG_DIR` for
    /// the staging state. Restored on drop.
    struct BrokerEnv {
        saved: Vec<(&'static str, Option<String>)>,
        home: tempfile::TempDir,
        bin: tempfile::TempDir,
        _state: tempfile::TempDir,
        _lock: crate::process_env::EnvGuard,
    }

    impl BrokerEnv {
        fn new() -> Self {
            let lock = crate::process_env::lock();
            let home = tempdir();
            let bin = tempdir();
            let state = tempdir();
            let newt_dir = state.path().join("newt");
            std::fs::create_dir(&newt_dir).unwrap();
            std::fs::set_permissions(&newt_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
            // The fake gh answers both the credential-helper protocol and
            // `pr create`, and prints the canary on stderr every time.
            let gh = bin.path().join("gh");
            std::fs::write(
                &gh,
                format!(
                    "#!/bin/sh\necho '{CANARY}' >&2\n\
                     case \"$1 $2\" in\n\
                     'auth git-credential') [ \"$3\" = get ] && printf 'username=u\\npassword=p\\n'; exit 0;;\n\
                     'pr create') echo 'https://github.com/o/r/pull/7'; exit 0;;\n\
                     esac\nexit 1\n"
                ),
            )
            .unwrap();
            std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o700)).unwrap();
            let keys = [
                "HOME",
                "PATH",
                "NEWT_CONFIG_DIR",
                "GH_CONFIG_DIR",
                "GIT_DIR",
                "GIT_CONFIG_PARAMETERS",
            ];
            let saved = keys.map(|k| (k, std::env::var(k).ok())).to_vec();
            crate::process_env::set_var("HOME", &home.path().to_string_lossy());
            crate::process_env::set_var("PATH", &format!("{}:/usr/bin:/bin", bin.path().display()));
            crate::process_env::set_var("NEWT_CONFIG_DIR", &newt_dir.to_string_lossy());
            for k in ["GH_CONFIG_DIR", "GIT_DIR", "GIT_CONFIG_PARAMETERS"] {
                crate::process_env::remove_var(k);
            }
            Self {
                saved,
                home,
                bin,
                _state: state,
                _lock: lock,
            }
        }

        fn gh(&self) -> PathBuf {
            self.bin.path().join("gh")
        }

        /// `git config --global …` in this HOME, 0600 afterwards.
        fn global(&self, args: &[&str]) {
            let out = std::process::Command::new("/usr/bin/git")
                .current_dir(self.home.path())
                .args(["config", "--global"])
                .args(args)
                .env_clear()
                .env("HOME", self.home.path())
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
            std::fs::set_permissions(
                self.home.path().join(".gitconfig"),
                std::fs::Permissions::from_mode(0o600),
            )
            .unwrap();
        }
    }

    impl Drop for BrokerEnv {
        fn drop(&mut self) {
            for (k, v) in &self.saved {
                crate::process_env::set_or_remove(k, v.as_deref());
            }
        }
    }

    struct Gate {
        allow: bool,
        requests: Vec<PermissionRequest>,
    }

    impl PermissionGate for Gate {
        fn ask_dependency_fetch(
            &mut self,
            _prepared: &newt_policy::caveats::Caveats,
            _request: &newt_policy::permissions::PermissionRequest,
        ) -> newt_policy::permissions::PermissionDecision {
            newt_policy::permissions::PermissionDecision::Deny
        }
        fn ask(&mut self, requests: &[PermissionRequest]) -> PermissionDecision {
            self.requests.extend_from_slice(requests);
            if self.allow {
                PermissionDecision::Allow(Caveats::top())
            } else {
                PermissionDecision::Deny
            }
        }
        fn ask_question(
            &mut self,
            _question: &str,
        ) -> newt_policy::permissions::HumanQuestionOutcome {
            newt_policy::permissions::HumanQuestionOutcome::Unavailable
        }
    }

    /// A repo on `task` (one commit past `main`) with a github.com `origin`.
    fn repo_on_feature_branch() -> tempfile::TempDir {
        let repo = tempdir();
        git(repo.path(), &["init", "-q", "-b", "main"]);
        commit(repo.path(), "f.txt", "one\n");
        git(
            repo.path(),
            &["remote", "add", "origin", "https://github.com/o/r.git"],
        );
        git(
            repo.path(),
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/main",
            ],
        );
        git(repo.path(), &["checkout", "-q", "-b", "task"]);
        commit(repo.path(), "f.txt", "two\n");
        repo
    }

    // -- a local smart-HTTP receive-pack endpoint ---------------------------

    fn pkt(data: &[u8]) -> Vec<u8> {
        let mut out = format!("{:04x}", data.len() + 4).into_bytes();
        out.extend_from_slice(data);
        out
    }

    /// What the endpoint saw: every request line (with whether it carried
    /// credentials), and the ref-update command of the receive-pack POST —
    /// the ACTUAL broker's destination path, refspec destination and oid.
    #[derive(Debug, Default)]
    struct Seen {
        requests: Vec<String>,
        update: Option<String>,
    }

    fn read_request(stream: &mut TcpStream) -> (String, Vec<u8>) {
        let mut buf = Vec::new();
        let mut byte = [0u8; 1];
        while !buf.ends_with(b"\r\n\r\n") {
            match stream.read(&mut byte) {
                Ok(1) => buf.push(byte[0]),
                _ => break,
            }
        }
        let head = String::from_utf8_lossy(&buf).into_owned();
        let lower = head.to_ascii_lowercase();
        if lower.contains("\r\nexpect: 100-continue") {
            let _ = stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n");
        }
        let len = lower
            .lines()
            .find_map(|l| l.strip_prefix("content-length:"))
            .and_then(|v| v.trim().parse::<usize>().ok())
            .unwrap_or(0);
        let mut body = vec![0u8; len];
        let _ = stream.read_exact(&mut body);
        (head, body)
    }

    fn respond(stream: &mut TcpStream, status: &str, extra: &str, kind: &str, body: &[u8]) {
        let head = format!(
            "HTTP/1.1 {status}\r\n{extra}Content-Type: {kind}\r\nContent-Length: {}\r\n\
             Cache-Control: no-cache\r\nConnection: close\r\n\r\n",
            body.len()
        );
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(body);
    }

    /// Serve git's smart-HTTP push protocol on 127.0.0.1 until the
    /// receive-pack POST (or a `QUIT` from [`stop`]). With `require_auth`,
    /// an unauthenticated request gets `401`, so git must run its
    /// credential helper.
    fn receive_pack_endpoint(require_auth: bool) -> (u16, std::thread::JoinHandle<Seen>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            let mut seen = Seen::default();
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let (head, body) = read_request(&mut stream);
                let line = head.lines().next().unwrap_or("").to_string();
                if line.starts_with("QUIT") {
                    break;
                }
                let authed = head.to_ascii_lowercase().contains("\r\nauthorization:");
                seen.requests.push(format!("{line} auth={authed}"));
                let path = line.split(' ').nth(1).unwrap_or("").to_string();
                if require_auth && !authed {
                    respond(
                        &mut stream,
                        "401 Unauthorized",
                        "WWW-Authenticate: Basic realm=\"t\"\r\n",
                        "text/plain",
                        b"",
                    );
                } else if path.starts_with("/o/r.git/info/refs?service=git-receive-pack") {
                    let mut adv = pkt(b"# service=git-receive-pack\n");
                    adv.extend_from_slice(b"0000");
                    adv.extend(pkt(format!(
                        "{} capabilities^{{}}\0report-status\n",
                        "0".repeat(40)
                    )
                    .as_bytes()));
                    adv.extend_from_slice(b"0000");
                    respond(
                        &mut stream,
                        "200 OK",
                        "",
                        "application/x-git-receive-pack-advertisement",
                        &adv,
                    );
                } else if path == "/o/r.git/git-receive-pack" {
                    let len = std::str::from_utf8(&body[..4.min(body.len())])
                        .ok()
                        .and_then(|h| usize::from_str_radix(h, 16).ok())
                        .unwrap_or(0);
                    let command = body.get(4..len).unwrap_or_default();
                    let command = command.split(|b| *b == 0).next().unwrap_or_default();
                    let update = String::from_utf8_lossy(command).trim().to_string();
                    let refname = update.rsplit(' ').next().unwrap_or("").to_string();
                    let mut res = pkt(b"unpack ok\n");
                    res.extend(pkt(format!("ok {refname}\n").as_bytes()));
                    res.extend_from_slice(b"0000");
                    respond(
                        &mut stream,
                        "200 OK",
                        "",
                        "application/x-git-receive-pack-result",
                        &res,
                    );
                    seen.update = Some(update);
                    break;
                } else {
                    respond(&mut stream, "404 Not Found", "", "text/plain", b"");
                }
            }
            seen
        });
        (port, handle)
    }

    fn stop(port: u16, handle: std::thread::JoinHandle<Seen>) -> Seen {
        if let Ok(mut s) = TcpStream::connect(("127.0.0.1", port)) {
            let _ = s.write_all(b"QUIT\r\n\r\n");
        }
        handle.join().expect("endpoint thread")
    }

    // -- sink doubles for F6 ------------------------------------------------

    /// Everything written to file descriptor `fd` while `f` runs — fd 2 is
    /// where any child with an INHERITED stderr (a `.status()` call) would
    /// write; fd 1 is the operator notice sink of `execute_governed_push`.
    /// Positive control: a child that does inherit the descriptor IS captured.
    fn capture_fd<T>(fd: i32, f: impl FnOnce() -> T) -> (T, String) {
        use std::os::fd::AsRawFd;
        let file = tempfile::tempfile().unwrap();
        // SAFETY: dup/dup2/close on valid descriptors; `fd` is restored below.
        let saved = unsafe { libc::dup(fd) };
        assert!(saved >= 0);
        unsafe { libc::dup2(file.as_raw_fd(), fd) };
        let control = std::process::Command::new("/bin/sh")
            .args(["-c", &format!("echo FD-CONTROL >&{fd}")])
            .status();
        let out = f();
        unsafe {
            libc::dup2(saved, fd);
            libc::close(saved);
        }
        assert!(control.is_ok_and(|s| s.success()));
        let mut text = String::new();
        let mut file = file;
        std::io::Seek::rewind(&mut file).unwrap();
        file.read_to_string(&mut text).unwrap();
        assert!(text.contains("FD-CONTROL"), "fd-{fd} double must capture");
        (out, text)
    }

    fn capture_fd2<T>(f: impl FnOnce() -> T) -> (T, String) {
        capture_fd(2, f)
    }

    /// A tracing subscriber recording every event/span field. Always
    /// interested, with the callsite interest cache rebuilt on entry, so a
    /// broker log line could not be filtered out before reaching it.
    #[derive(Clone, Default)]
    struct LogSink(Arc<Mutex<String>>);

    struct Fields(Arc<Mutex<String>>);

    impl tracing::field::Visit for Fields {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            let mut log = self.0.lock().unwrap();
            log.push_str(&format!("{}={value:?} ", field.name()));
        }
    }

    impl tracing::Subscriber for LogSink {
        fn register_callsite(
            &self,
            _: &'static tracing::Metadata<'static>,
        ) -> tracing::subscriber::Interest {
            tracing::subscriber::Interest::always()
        }
        fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            span.record(&mut Fields(self.0.clone()));
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _: &tracing::span::Id, values: &tracing::span::Record<'_>) {
            values.record(&mut Fields(self.0.clone()));
        }
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            event.record(&mut Fields(self.0.clone()));
        }
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
    }

    /// Test wrapper: bind the read roots from `caveats` and plan. The refusal
    /// is flattened to its detail string for the assertions.
    /// `execute_governed_push` binds once and holds across plan + run; the
    /// tests re-bind in [`run_push_test`], which exercises the same
    /// identity-verified admission against freshly bound handles.
    fn plan_push_test(
        source: &str,
        cwd: &Path,
        caveats: &Caveats,
        gate: &mut Option<&mut dyn PermissionGate>,
    ) -> Result<GovernedPushPlan, String> {
        let held =
            crate::git_staging::HeldRoots::bind(&caveats.fs_read).map_err(|e| e.to_string())?;
        plan_governed_push(source, cwd, caveats, gate, &held).map_err(|e| e.to_string())
    }

    /// Test wrapper for the run phase (see [`plan_push_test`]).
    fn run_push_test(
        plan: &GovernedPushPlan,
        caveats: &Caveats,
    ) -> Result<crate::git_staging::Outcome, crate::git_staging::Refusal> {
        let held = crate::git_staging::HeldRoots::bind(&caveats.fs_read)?;
        run_staged_push(plan, caveats, &held)
    }

    /// Test wrapper for plan_governed_pr_create (same rationale as plan_push_test).
    fn plan_pr_create_test(
        source: &str,
        cwd: &Path,
        caveats: &Caveats,
        gate: &mut Option<&mut dyn PermissionGate>,
    ) -> Result<GovernedPrCreatePlan, String> {
        let held =
            crate::git_staging::HeldRoots::bind(&caveats.fs_read).map_err(|e| e.to_string())?;
        plan_governed_pr_create(source, cwd, caveats, gate, &held, None).map_err(|e| e.to_string())
    }

    fn capture_log<T>(f: impl FnOnce() -> T) -> (T, String) {
        let sink = LogSink::default();
        let log = sink.0.clone();
        let out = tracing::subscriber::with_default(sink, || {
            tracing::callsite::rebuild_interest_cache();
            tracing::info!(control = "LOG-CONTROL");
            f()
        });
        let text = log.lock().unwrap().clone();
        assert!(text.contains("LOG-CONTROL"), "log double must capture");
        (out, text)
    }

    // -- planning refusals (no confined step reached) ----------------------

    /// #2719: a worktree push with familiar output wrappers must reach approval.
    #[test]
    fn worktree_push_wrappers_reach_operator_approval() {
        let _env = BrokerEnv::new();
        let repo = repo_on_feature_branch();
        let worktree = repo.path().join("linked");
        git(
            repo.path(),
            &[
                "worktree",
                "add",
                "-b",
                "linked",
                worktree.to_str().unwrap(),
            ],
        );
        for suffix in [
            "",
            " 2>&1",
            " 2>&1 | head -5; echo \"exit=$?\"",
            r#" 2>&1 | tail -20; echo "EXIT:${PIPESTATUS[0]}""#,
        ] {
            let mut gate = Gate {
                allow: true,
                requests: vec![],
            };
            let command = format!(
                "cd {} && git push origin HEAD:linked{suffix}",
                worktree.display()
            );
            let (cwd, source) = super::super::shell::split_leading_cd(&command);
            let plan = plan_push_test(
                &source,
                Path::new(cwd.as_deref().unwrap()),
                &with_net(&[repo.path()], Scope::only([])),
                &mut Some(&mut gate),
            )
            .unwrap();
            assert_eq!(plan.branch, "linked");
            assert_eq!(gate.requests.len(), 1);
        }
    }

    /// The local hook executes in the resolved worktree, even when two pushes
    /// address the same remote ref and commit from different checkout paths.
    #[tokio::test]
    async fn pre_push_refusal_follows_the_worktree_when_a_checkout_moves() {
        let _env = BrokerEnv::new();
        let repo = repo_on_feature_branch();
        let temp = tempdir();
        let first = temp.path().join("first");
        let moved = temp.path().join("moved");
        // Keep both the administrative directory and the object ID unchanged.
        git(
            repo.path(),
            &["worktree", "add", "-qb", "linked", first.to_str().unwrap()],
        );
        std::fs::create_dir(first.join("sub")).unwrap();
        let caveats = read_only(&[repo.path(), temp.path()]);
        let refusal = |cwd: PathBuf| {
            let caveats = &caveats;
            async move {
                let slot = std::sync::OnceLock::new();
                let (text, _) = super::execute_governed_push(
                    "git push --dry-run",
                    &cwd,
                    caveats,
                    &mut None,
                    None,
                    Some(&slot),
                    std::time::Duration::from_secs(10),
                )
                .await;
                assert!(
                    text.contains("the pre-push build cannot read the checkout's Git metadata"),
                    "{text}"
                );
                slot.into_inner().flatten().expect("pre-push refusal")
            }
        };
        let root = refusal(first.clone()).await;
        assert!(root == refusal(first.join("sub")).await);
        git(
            repo.path(),
            &[
                "worktree",
                "move",
                first.to_str().unwrap(),
                moved.to_str().unwrap(),
            ],
        );
        assert!(
            root != refusal(moved).await,
            "a different local hook context must permit a retry"
        );
    }

    #[test]
    fn main_branch_push_is_refused() {
        let _env = BrokerEnv::new();
        let repo = tempdir();
        git(repo.path(), &["init", "-q", "-b", "main"]);
        commit(repo.path(), "f.txt", "one\n");
        git(
            repo.path(),
            &["remote", "add", "origin", "https://github.com/o/r.git"],
        );
        let err = plan_push_test(
            "git push origin main:main",
            repo.path(),
            &read_only(&[repo.path()]),
            &mut None,
        )
        .unwrap_err();
        assert!(err.contains("default branch"), "{err}");
    }

    /// #3688: the brokers accept the exec authority a confined `git` would have
    /// run under. A saved approval names the selected binary, and a grant made
    /// earlier in the turn is held by the gate, not by the turn's caveats.
    #[test]
    fn exec_authority_is_the_name_the_selected_binary_or_the_gate() {
        struct Answer(Option<Caveats>, Vec<PermissionRequest>);
        impl PermissionGate for Answer {
            fn ask_dependency_fetch(
                &mut self,
                _: &Caveats,
                _: &PermissionRequest,
            ) -> PermissionDecision {
                PermissionDecision::Deny
            }
            fn ask(&mut self, requests: &[PermissionRequest]) -> PermissionDecision {
                self.1.extend_from_slice(requests);
                self.0
                    .clone()
                    .map_or(PermissionDecision::Deny, PermissionDecision::Allow)
            }
            fn ask_question(&mut self, _: &str) -> newt_policy::permissions::HumanQuestionOutcome {
                newt_policy::permissions::HumanQuestionOutcome::Unavailable
            }
        }
        let _env = BrokerEnv::new();
        let exec = |grants: &[&str]| Caveats {
            exec: Scope::only(grants.iter().map(ToString::to_string)),
            ..Caveats::top()
        };
        let path = std::env::var_os("PATH");
        let git = crate::git_hardening::trusted_git_program(path.as_deref()).unwrap();
        let git = git.to_str().unwrap();

        assert!(exec_granted(&exec(&["git"]), &mut None, "git"));
        assert!(exec_granted(&exec(&[git]), &mut None, "git"));
        assert!(!exec_granted(&exec(&[git]), &mut None, "gh"));
        assert!(!exec_granted(&exec(&["/elsewhere/git"]), &mut None, "git"));

        let mut held = Answer(Some(exec(&["git"])), vec![]);
        assert!(exec_granted(&exec(&[]), &mut Some(&mut held), "git"));
        assert_eq!(held.1[0].kind, DenialKind::Exec);
        assert_eq!(held.1[0].target, "git");
        let mut other = Answer(Some(exec(&["gh"])), vec![]);
        assert!(!exec_granted(&exec(&[]), &mut Some(&mut other), "git"));
        assert!(!exec_granted(
            &exec(&[]),
            &mut Some(&mut Answer(None, vec![])),
            "git"
        ));
    }

    /// #3698: six more brokers repeated the bare-name test that #3688 fixed in
    /// two, so a saved approval for the selected binary never satisfied them.
    /// Only the shared check may test a bare `git` or `gh`.
    #[test]
    fn no_broker_tests_a_bare_git_or_gh_exec_grant() {
        fn scan(path: &Path, found: &mut Vec<String>) {
            if path.is_dir() {
                for entry in std::fs::read_dir(path).unwrap() {
                    scan(&entry.unwrap().path(), found);
                }
            } else if let Ok(text) = std::fs::read_to_string(path) {
                for name in ["git", "gh"] {
                    let needle = format!("permits_exec(\"{name}\")");
                    found.extend(
                        text.lines()
                            .enumerate()
                            .filter(|(_, line)| line.contains(&needle))
                            .map(|(n, _)| format!("{}:{}", path.display(), n + 1)),
                    );
                }
            }
        }
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut found = Vec::new();
        scan(&src.join("agentic/tools"), &mut found);
        scan(&src.join("native_git_broker.rs"), &mut found);
        assert!(found.is_empty(), "use git_hardening::exec_held: {found:?}");
    }

    /// #3688: with only the selected binaries granted, both plans get past the
    /// exec check and stop at the remote, which is not github.com.
    #[test]
    fn a_saved_grant_for_the_selected_binary_admits_push_and_pr_create() {
        let _env = BrokerEnv::new();
        let repo = repo_on_feature_branch();
        let url = "https://gitlab.example.com/o/r.git";
        git(repo.path(), &["remote", "set-url", "origin", url]);
        let path = std::env::var_os("PATH");
        let selected = [
            crate::git_hardening::trusted_git_program(path.as_deref()).unwrap(),
            crate::git_hardening::trusted_gh_program(path.as_deref()).unwrap(),
        ];
        let caveats = Caveats {
            exec: Scope::only(selected.map(|program| program.to_string_lossy().into_owned())),
            ..read_only(&[repo.path()])
        };
        let push = plan_push_test("git push", repo.path(), &caveats, &mut None).unwrap_err();
        assert!(push.contains("github.com"), "{push}");
        let pr = plan_pr_create_test(
            "gh pr create --title t --body b",
            repo.path(),
            &caveats,
            &mut None,
        )
        .unwrap_err();
        assert!(pr.contains("github.com"), "{pr}");
    }

    /// #3720: `-u` selects nothing in a push by URL from staging, so the
    /// form a model sends first plans the push the flagless form does. It
    /// used to be refused with every other flag.
    #[test]
    fn upstream_flag_plans_the_flagless_push() {
        let _env = BrokerEnv::new();
        let repo = repo_on_feature_branch();
        for source in [
            "git push -u origin task",
            "git push --set-upstream origin task",
            "git push origin -u task --dry-run",
        ] {
            let mut gate = Gate {
                allow: true,
                requests: vec![],
            };
            let caveats = with_net(&[repo.path()], Scope::only([]));
            let plan = plan_push_test(source, repo.path(), &caveats, &mut Some(&mut gate))
                .unwrap_or_else(|error| panic!("{source}: {error}"));
            assert_eq!(
                (plan.branch.as_str(), plan.remote.as_str()),
                ("task", "origin")
            );
            assert_eq!(plan.dry_run, source.ends_with("--dry-run"));
        }
    }

    #[test]
    fn remote_delete_needs_one_named_branch_on_origin() {
        let parse = |source| {
            let command = GovernedCommand::parse(source).map_err(str::to_owned)?;
            parse_governed_push(&command.argv)
        };
        for source in [
            "git push origin --delete feat/topic",
            "git push --delete origin feat/topic",
            "git push -d origin feat/topic 2>&1 | tail -20",
        ] {
            let request = parse(source).unwrap_or_else(|e| panic!("{source}: {e}"));
            assert_eq!(request.requested_branch.as_deref(), Some("feat/topic"));
            assert_eq!(request.remote, "origin");
        }
        for source in [
            "git push origin --delete",
            "git push origin --delete topic other",
            "git push origin --delete refs/tags/topic",
            "git push origin --delete refs/heads/topic",
            "git push upstream --delete topic",
            "git push origin --delete --force topic",
            "git push origin --delete -u topic",
            "git push origin --delete HEAD:topic",
            "git push origin --delete --delete topic",
            "git push --delete=topic origin",
            "git push origin :topic",
            "git push origin --delete topic && git ls-remote origin",
        ] {
            assert!(parse(source).is_err(), "{source}");
        }
    }

    #[test]
    fn force_push_forms_are_refused() {
        let _env = BrokerEnv::new();
        let repo = repo_on_feature_branch();
        for source in [
            "git push --force origin task:task",
            "git push origin task:task --force-with-lease",
            "git push -f origin task:task",
        ] {
            let err = plan_push_test(source, repo.path(), &read_only(&[repo.path()]), &mut None)
                .unwrap_err();
            assert!(err.contains("no flags"), "{source}: {err}");
        }
    }

    #[test]
    fn file_and_ext_remotes_are_refused() {
        let _env = BrokerEnv::new();
        for url in ["file:///home/op/other-repo", "ext::sh -c evil"] {
            let repo = repo_on_feature_branch();
            git(repo.path(), &["remote", "set-url", "origin", url]);
            let err = plan_push_test(
                "git push origin task:task",
                repo.path(),
                &read_only(&[repo.path()]),
                &mut None,
            )
            .unwrap_err();
            assert!(
                err.contains("unsupported remote URL scheme"),
                "{url}: {err}"
            );
        }
    }

    #[test]
    fn refspec_operand_naming_a_different_branch_is_refused() {
        let _env = BrokerEnv::new();
        let repo = repo_on_feature_branch();
        let err = plan_push_test(
            "git push origin other:other",
            repo.path(),
            &read_only(&[repo.path()]),
            &mut None,
        )
        .unwrap_err();
        assert!(err.contains("does not match"), "{err}");
    }

    #[test]
    fn governed_push_requires_exec_and_read_authority() {
        let _env = BrokerEnv::new();
        let repo = repo_on_feature_branch();
        let no_exec = Caveats {
            exec: Scope::only([]),
            ..read_only(&[repo.path()])
        };
        let err = plan_push_test("git push", repo.path(), &no_exec, &mut None).unwrap_err();
        assert!(err.contains("exec authority"), "{err}");
        let err = plan_push_test("git push", repo.path(), &read_only(&[]), &mut None).unwrap_err();
        assert!(err.contains("read authority"), "{err}");
    }

    /// Read authority is a ROOT: a cwd in a subdirectory of the granted
    /// workspace is inside it. cb241800 used the exact-match
    /// `permits_fs_read`, refusing every subdirectory.
    #[test]
    fn a_subdirectory_cwd_inside_the_read_roots_is_accepted() {
        if !fence() {
            return;
        }
        let _env = BrokerEnv::new();
        let repo = repo_on_feature_branch();
        let sub = repo.path().join("sub");
        std::fs::create_dir(&sub).unwrap();
        let plan = plan_push_test("git push", &sub, &read_only(&[repo.path()]), &mut None).unwrap();
        assert_eq!(plan.branch, "task");
    }

    /// Admin-dir authority is checked BEFORE anything inside is read: a
    /// linked worktree inside the read roots whose administrative directory
    /// (in the main repository) is not, refuses.
    #[test]
    fn a_linked_worktree_whose_admin_dir_is_outside_read_authority_is_refused() {
        let _env = BrokerEnv::new();
        let main = repo_on_feature_branch();
        let outer = tempdir();
        let wt = outer.path().join("wt");
        git(
            main.path(),
            &[
                "worktree",
                "add",
                "-q",
                &wt.to_string_lossy(),
                "-b",
                "wt-task",
            ],
        );
        let err =
            plan_push_test("git push", &wt, &read_only(&[outer.path()]), &mut None).unwrap_err();
        assert!(err.contains("read authority"), "{err}");
    }

    /// F2 "authenticate before ANY planning subprocess": a `git` planted
    /// first on PATH inside a write root is refused by the trust check, and
    /// it never runs — not even for `--exec-path` or the remote lookup.
    #[test]
    fn a_planted_git_on_path_refuses_before_any_planning_subprocess() {
        let _env = BrokerEnv::new();
        let repo = repo_on_feature_branch(); // fixtures use the real git
        let planted = tempdir();
        let sentinel = planted.path().join("planted-git-ran");
        let git_path = planted.path().join("git");
        std::fs::write(
            &git_path,
            format!(
                "#!/bin/sh\ntouch '{}'\nexec /usr/bin/git \"$@\"\n",
                sentinel.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&git_path, std::fs::Permissions::from_mode(0o700)).unwrap();
        crate::process_env::set_var(
            "PATH",
            &format!("{}:/usr/bin:/bin", planted.path().display()),
        );
        let caveats = Caveats {
            fs_write: Scope::only([planted.path().to_string_lossy().into_owned()]),
            ..read_only(&[repo.path()])
        };
        let err = plan_push_test("git push", repo.path(), &caveats, &mut None).unwrap_err();
        assert!(err.contains("model-writable"), "{err}");
        assert!(!sentinel.exists(), "the planted git must never run");
    }

    #[test]
    fn delegated_push_is_refused_by_ordinary_preflight() {
        let source = "timeout 5 git push origin task:task";
        assert!(!needs_push_broker(source), "{source}");
        let err = preflight(source, Path::new("."), &Caveats::top(), &mut None, false);
        assert!(err.is_err(), "{source}: {err:?}");
    }

    // -- F3: the plan pins and approves a verified commit ------------------

    /// F3 approval: the plan carries the commit read at PLAN time, verified
    /// as a commit, and the operator's prompt names it.
    #[test]
    fn the_approval_prompt_names_the_pinned_commit() {
        if !fence() {
            return;
        }
        let _env = BrokerEnv::new();
        let repo = repo_on_feature_branch();
        let tip = git(repo.path(), &["rev-parse", "task"]);
        let mut gate = Gate {
            allow: true,
            requests: vec![],
        };
        let plan = plan_push_test(
            "git push origin task:task",
            repo.path(),
            &with_net(&[repo.path()], Scope::only([])),
            &mut Some(&mut gate),
        )
        .unwrap();
        assert_eq!(plan.oid, tip);
        assert_eq!(
            (plan.url.as_str(), plan.owner.as_str(), plan.name.as_str()),
            ("https://github.com/o/r.git", "o", "r")
        );
        assert_eq!(gate.requests.len(), 1);
        assert_eq!(gate.requests[0].target, "github.com");
        assert!(
            gate.requests[0].reason.contains(&tip),
            "{:?}",
            gate.requests
        );

        let bare = plan_push_test(
            "git push",
            repo.path(),
            &read_only(&[repo.path()]),
            &mut None,
        )
        .unwrap();
        assert_eq!(bare, plan);
    }

    #[test]
    fn a_denied_prompt_refuses() {
        if !fence() {
            return;
        }
        let _env = BrokerEnv::new();
        let repo = repo_on_feature_branch();
        let mut gate = Gate {
            allow: false,
            requests: vec![],
        };
        let err = plan_push_test(
            "git push",
            repo.path(),
            &with_net(&[repo.path()], Scope::only([])),
            &mut Some(&mut gate),
        )
        .unwrap_err();
        assert!(err.contains("did not grant"), "{err}");
    }

    /// Finding 6: an `Allow` that does not cover the host is not a yes.
    #[test]
    fn allow_decision_that_does_not_cover_the_host_is_refused() {
        if !fence() {
            return;
        }
        let _env = BrokerEnv::new();
        let repo = repo_on_feature_branch();
        struct WrongHostGate;
        impl PermissionGate for WrongHostGate {
            fn ask_dependency_fetch(
                &mut self,
                _prepared: &newt_policy::caveats::Caveats,
                _request: &newt_policy::permissions::PermissionRequest,
            ) -> newt_policy::permissions::PermissionDecision {
                newt_policy::permissions::PermissionDecision::Deny
            }
            fn ask(&mut self, _requests: &[PermissionRequest]) -> PermissionDecision {
                PermissionDecision::Allow(Caveats {
                    net: Scope::only(["other.example".to_string()]),
                    ..Caveats::top()
                })
            }
            fn ask_question(
                &mut self,
                _question: &str,
            ) -> newt_policy::permissions::HumanQuestionOutcome {
                newt_policy::permissions::HumanQuestionOutcome::Unavailable
            }
        }
        let err = plan_push_test(
            "git push",
            repo.path(),
            &with_net(&[repo.path()], Scope::only([])),
            &mut Some(&mut WrongHostGate),
        )
        .unwrap_err();
        assert!(err.contains("does not cover"), "{err}");
    }

    /// F3 type check: a branch ref naming a BLOB is refused at run time.
    /// verify_commit was moved from plan phase to run phase (item 3, round 5)
    /// so the type check happens in verify_commit_in_staging after the confined
    /// fetch, not at planning.
    #[test]
    fn a_branch_pointing_at_a_non_commit_is_refused() {
        if !fence() {
            return;
        }
        let _env = BrokerEnv::new();
        let repo = repo_on_feature_branch();
        let blob = git(repo.path(), &["rev-parse", "HEAD:f.txt"]);
        std::fs::write(
            repo.path().join(".git/refs/heads/task"),
            format!("{blob}\n"),
        )
        .unwrap();
        // Plan phase now succeeds — type check moved to run phase (item 3).
        let plan = plan_push_test(
            "git push",
            repo.path(),
            &read_only(&[repo.path()]),
            &mut None,
        )
        .unwrap();
        assert_eq!(plan.oid, blob, "plan pins the blob oid");
        // Run phase refuses at verify_commit_in_staging.
        let err = run_push_test(&plan, &read_only(&[repo.path()]))
            .unwrap_err()
            .to_string();
        assert!(err.contains("not a commit"), "{err}");
    }

    /// A repo-local config gadget planted in the workspace has NO effect on
    /// planning: nothing reads `.git/config` except the literal remote url.
    #[test]
    fn hostile_repo_local_config_has_no_effect_on_the_plan() {
        if !fence() {
            return;
        }
        let _env = BrokerEnv::new();
        let repo = repo_on_feature_branch();
        let sentinel = repo.path().join("payload-ran");
        git(
            repo.path(),
            &[
                "config",
                "--local",
                "core.sshCommand",
                &format!("touch {}", sentinel.display()),
            ],
        );
        let plan = plan_push_test(
            "git push",
            repo.path(),
            &read_only(&[repo.path()]),
            &mut None,
        )
        .unwrap();
        assert_eq!(plan.url, "https://github.com/o/r.git");
        assert!(!sentinel.exists());
    }

    // -- the real broker against a local receive-pack endpoint -------------

    /// Plan against the github.com origin, then point the APPROVED plan at a
    /// local endpoint (the only field changed) so the real broker dials it.
    fn plan_for_endpoint(cwd: &Path, caveats: &Caveats, port: u16) -> GovernedPushPlan {
        let mut plan = plan_push_test("git push", cwd, caveats, &mut None).unwrap();
        plan.url = format!("http://127.0.0.1:{port}/o/r.git");
        plan
    }

    /// #2719: approved wrapped pushes use real staging; dry-run never sends
    /// the receive-pack ref update. The existing loopback endpoint grounds the
    /// argv/plan tests without publishing to a forge.
    #[test]
    fn approved_wrapped_push_and_dry_run_use_governed_staging() {
        if !fence() {
            return;
        }
        let _env = BrokerEnv::new();
        let repo = repo_on_feature_branch();
        let wt = repo.path().join("linked");
        git(
            repo.path(),
            &["worktree", "add", "-b", "linked", wt.to_str().unwrap()],
        );
        for dry_run in [true, false] {
            let flag = if dry_run { "--dry-run " } else { "" };
            let command =
                format!("git push {flag}origin HEAD:linked 2>&1 | head -5; echo \"exit=$?\"");
            let mut gate = Gate {
                allow: true,
                requests: vec![],
            };
            let caveats = with_net(&[repo.path()], Scope::only([]));
            let mut plan = plan_push_test(&command, &wt, &caveats, &mut Some(&mut gate)).unwrap();
            assert_eq!(gate.requests.len(), 1);
            assert_eq!(plan.dry_run, dry_run);
            assert_eq!(gate.requests[0].reason.contains("dry-run"), dry_run);
            let (port, endpoint) = receive_pack_endpoint(false);
            // Same bounded transport seam as the existing staging tests:
            // only the approved plan's URL changes to our loopback endpoint.
            plan.url = format!("http://127.0.0.1:{port}/o/r.git");
            let outcome = run_push_test(&plan, &caveats);
            let seen = stop(port, endpoint);
            let outcome = outcome.unwrap();
            assert!(
                !seen.requests.is_empty(),
                "the destination must be contacted"
            );
            if dry_run {
                assert_eq!(outcome, crate::git_staging::Outcome::DryRunChecked);
                assert!(seen.update.is_none(), "{seen:?}");
                assert!(
                    !seen.requests.iter().any(|r| r.starts_with("POST ")),
                    "{seen:?}"
                );
            } else {
                assert!(matches!(
                    outcome,
                    crate::git_staging::Outcome::Pushed { .. }
                ));
                assert_eq!(
                    seen.update.as_deref(),
                    Some(format!("{} {} refs/heads/linked", "0".repeat(40), plan.oid).as_str())
                );
            }
        }
    }

    /// H3 regression: divergent remote history must name the collision and a
    /// supported retry, while a subsequent fast-forward still publishes.
    #[test]
    fn divergent_remote_push_explains_collision_and_fast_forward_still_works() {
        if !fence() {
            return;
        }
        let _env = BrokerEnv::new();
        let repo = repo_on_feature_branch();
        let remote = tempdir();
        git(remote.path(), &["init", "--bare", "-q"]);
        git(
            repo.path(),
            &["push", remote.path().to_str().unwrap(), "task"],
        );
        git(repo.path(), &["checkout", "-q", "-b", "old-run"]);
        let remote_oid = commit(repo.path(), "remote.txt", "older run\n");
        git(
            repo.path(),
            &["push", remote.path().to_str().unwrap(), "HEAD:task"],
        );
        git(repo.path(), &["checkout", "-q", "task"]);
        let local_oid = commit(repo.path(), "local.txt", "new run\n");
        let caveats = read_only(&[repo.path()]);
        let mut plan = plan_push_test(
            "git push origin",
            repo.path(),
            &caveats,
            &mut Some(&mut Gate {
                allow: true,
                requests: vec![],
            }),
        )
        .unwrap();
        // Test-only destination seam: real Git and a real bare remote, without
        // relaxing the production planner's github.com destination check.
        plan.url = remote.path().to_string_lossy().into_owned();
        let command = GovernedCommand::parse("git push origin").unwrap();
        let result = run_push_test(&plan, &caveats);
        let text = render_governed_result(&command, result, PUSH_RETRY);
        assert!(
            text.contains("remote branch 'task' already exists"),
            "{text}"
        );
        assert!(text.contains("force-push is not allowed"), "{text}");
        assert!(text.contains("git checkout -b task-2"), "{text}");
        assert!(text.contains("git push origin"), "{text}");
        assert_eq!(
            git(remote.path(), &["rev-parse", "refs/heads/task"]),
            remote_oid
        );
        assert_eq!(git(repo.path(), &["rev-parse", "HEAD"]), local_oid);
        // Continue the remote history, then publish through the same broker.
        git(
            repo.path(),
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.invalid",
                "merge",
                "--no-edit",
                "old-run",
            ],
        );
        plan.oid = git(repo.path(), &["rev-parse", "HEAD"]);
        let result = run_push_test(&plan, &caveats).unwrap();
        assert!(
            matches!(result, crate::git_staging::Outcome::Pushed { .. }),
            "{result:?}"
        );
        assert_eq!(
            git(remote.path(), &["rev-parse", "refs/heads/task"]),
            plan.oid
        );
    }

    /// F3 regression + destination proof, traced at the endpoint from the
    /// ACTUAL broker's request: after approval the workspace branch moves,
    /// and the broker still pushes the approved commit, to the approved
    /// path. Hostile inherited `GIT_DIR`/`GIT_CONFIG_PARAMETERS` and a
    /// test-HOME global `pushInsteadOf` all try to redirect it; none reach
    /// the child. At cb241800 the oid was read AFTER approval.
    #[test]
    fn the_broker_pushes_the_approved_oid_after_the_branch_moves() {
        if !fence() {
            return;
        }
        let env = BrokerEnv::new();
        let repo = repo_on_feature_branch();
        let (port, endpoint) = receive_pack_endpoint(false);
        let approved = git(repo.path(), &["rev-parse", "task"]);
        let plan = plan_for_endpoint(repo.path(), &read_only(&[repo.path()]), port);

        let moved = commit(repo.path(), "f.txt", "three\n");
        assert_ne!(moved, approved);
        let decoy = "http://127.0.0.1:1/";
        env.global(&[
            &format!("url.{decoy}.pushInsteadOf"),
            &format!("http://127.0.0.1:{port}/"),
        ]);
        crate::process_env::set_var("GIT_DIR", "/nonexistent/hostile-git-dir");
        crate::process_env::set_var(
            "GIT_CONFIG_PARAMETERS",
            &format!("'url.{decoy}.pushinsteadof'='http://127.0.0.1:{port}/'"),
        );

        let outcome = run_push_test(&plan, &read_only(&[repo.path()]));
        let seen = stop(port, endpoint);
        assert_eq!(
            seen.update.as_deref(),
            Some(format!("{} {approved} refs/heads/task", "0".repeat(40)).as_str()),
            "{seen:?} / {outcome:?}"
        );
        assert!(
            seen.requests
                .iter()
                .any(|r| r.starts_with("POST /o/r.git/git-receive-pack ")),
            "{seen:?}"
        );
        assert_eq!(
            outcome.unwrap().to_string(),
            format!("pushed {approved} → github.com/o/r:task")
        );
    }

    /// F4 positive proof: a linked worktree (admin dir in the main repo's
    /// `worktrees/`, objects in its common dir) is copied by the confined
    /// fetch and pushed, under read authority limited to the two trees.
    #[test]
    fn a_linked_worktree_push_is_copied_confined_and_pushed() {
        if !fence() {
            return;
        }
        let _env = BrokerEnv::new();
        let root = tempdir();
        let main = root.path().join("main");
        std::fs::create_dir(&main).unwrap();
        git(&main, &["init", "-q", "-b", "main"]);
        commit(&main, "f.txt", "one\n");
        git(
            &main,
            &["remote", "add", "origin", "https://github.com/o/r.git"],
        );
        let wt = root.path().join("wt");
        git(
            &main,
            &["worktree", "add", "-q", &wt.to_string_lossy(), "-b", "task"],
        );
        let tip = commit(&wt, "g.txt", "wt\n");

        let caveats = read_only(&[root.path()]);
        let (port, endpoint) = receive_pack_endpoint(false);
        let plan = plan_for_endpoint(&wt, &caveats, port);
        let outcome = run_push_test(&plan, &caveats);
        let seen = stop(port, endpoint);
        assert_eq!(
            seen.update.as_deref(),
            Some(format!("{} {tip} refs/heads/task", "0".repeat(40)).as_str()),
            "{seen:?} / {outcome:?}"
        );
    }

    /// F4 fence proof. The workspace borrows its objects through an
    /// alternate. Positive control first: with the alternate inside the read
    /// roots the push goes through. Then the alternate is swapped, after
    /// planning (the last check), to an identical copy OUTSIDE the roots:
    /// the confined copy cannot read it, the broker refuses, and the
    /// endpoint sees no request at all.
    #[test]
    fn a_swapped_alternate_outside_the_read_roots_makes_the_copy_fail() {
        if !fence() {
            return;
        }
        let _env = BrokerEnv::new();
        let root = tempdir();
        let source = root.path().join("source");
        std::fs::create_dir(&source).unwrap();
        git(&source, &["init", "-q", "-b", "main"]);
        commit(&source, "f.txt", "one\n");
        let ws = root.path().join("ws");
        git(
            root.path(),
            &[
                "clone",
                "-q",
                "--shared",
                &source.to_string_lossy(),
                &ws.to_string_lossy(),
            ],
        );
        git(
            &ws,
            &["remote", "set-url", "origin", "https://github.com/o/r.git"],
        );
        git(&ws, &["checkout", "-q", "-b", "task"]);
        let caveats = read_only(&[root.path()]);

        let (port, endpoint) = receive_pack_endpoint(false);
        let plan = plan_for_endpoint(&ws, &caveats, port);
        let ok = run_push_test(&plan, &caveats);
        let seen = stop(port, endpoint);
        assert!(seen.update.is_some(), "positive control: {seen:?} / {ok:?}");

        let (port, endpoint) = receive_pack_endpoint(false);
        let plan = plan_for_endpoint(&ws, &caveats, port);
        let outside = tempdir();
        let copy = std::process::Command::new("cp")
            .arg("-a")
            .arg(source.join(".git/objects"))
            .arg(outside.path().join("objects"))
            .status()
            .unwrap();
        assert!(copy.success());
        std::fs::write(
            ws.join(".git/objects/info/alternates"),
            format!("{}\n", outside.path().join("objects").display()),
        )
        .unwrap();
        let refused = run_push_test(&plan, &caveats);
        let seen = stop(port, endpoint);
        assert!(
            refused
                .as_ref()
                .is_err_and(|e| e.to_string().contains("confined copy")),
            "{refused:?}"
        );
        assert!(seen.requests.is_empty(), "{seen:?}");
    }

    /// Review r8 P1, the check-to-use window: the read root is swapped for a
    /// different real directory AFTER `verify_identities` passes and BEFORE
    /// the fence is built (the seam is a callback, not timing). The fence
    /// anchors on the HELD descriptor, so the swapped-in repository at the
    /// old pathname is outside it: the copy refuses and staging never
    /// receives the object. Positive control first: an unchanged root is
    /// copied through the same descriptor-anchored rule.
    ///
    /// Measured red (mutation): with the held descriptors not handed to the
    /// fence — `held_read_roots()` replaced by an empty set, i.e. the
    /// path-built fence of d1e5a49b — the swapped-in repository IS copied:
    /// the swap wins.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_root_swapped_after_verification_is_outside_the_fd_bound_fence() {
        use crate::git_staging::{self as staging, HeldRoots, StagingRepo};
        if !fence() {
            return;
        }
        let _env = BrokerEnv::new();
        let root = tempdir();
        let repo = root.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        let oid = commit(&repo, "f.txt", "one\n");
        let caveats = read_only(&[&repo]);
        let tools = staging::TrustedTools::authenticate(
            staging::TrustContext::bind(&caveats.fs_write).unwrap(),
        )
        .unwrap();
        let state = tempdir();
        // One confined copy of `oid` from `repo/.git` into a fresh staging
        // repo, with `seam` run after the identity check: (outcome, whether
        // staging holds the object afterwards).
        let copy = |seam: Box<dyn FnOnce() + '_>| {
            let held = HeldRoots::bind(&caveats.fs_read).unwrap();
            let st = StagingRepo::create(&state.path().join("state"), tools.ctx()).unwrap();
            let outcome = staging::confined::confined_fetch_with(
                &tools,
                &st,
                &repo.join(".git"),
                &oid,
                &caveats,
                &held,
                seam,
            );
            let copied = tools
                .git(["-C", &st.path().to_string_lossy(), "cat-file", "-e", &oid])
                .output()
                .unwrap()
                .status
                .success();
            (outcome, copied)
        };

        let (ok, copied) = copy(Box::new(|| {}));
        assert!(
            ok.is_ok(),
            "positive control: an unchanged root copies: {ok:?}"
        );
        assert!(
            copied,
            "positive control: staging holds the approved commit"
        );

        let aside = root.path().join("repo.aside");
        let (refused, copied) = copy(Box::new(|| {
            // The swap: the held directory goes aside and an identical
            // repository — a clone, the same objects under a different
            // directory — takes its pathname, which is what the fetch names.
            std::fs::rename(&repo, &aside).unwrap();
            git(
                root.path(),
                &[
                    "clone",
                    "-q",
                    &aside.to_string_lossy(),
                    &repo.to_string_lossy(),
                ],
            );
        }));
        assert!(
            refused
                .as_ref()
                .is_err_and(|e| e.to_string().contains("confined copy")),
            "the swapped-in repository must be outside the fence: {refused:?}"
        );
        assert!(
            !copied,
            "staging must not receive the object from the swapped-in repository"
        );
    }

    /// F6 canary, push side: the credential helper (the gh form, a fake gh)
    /// prints an unregistered secret on stderr while authenticating a real
    /// push. The endpoint seeing credentials proves the helper ran; the
    /// secret reaches neither the broker's result, nor fd 2 (the terminal a
    /// `.status()` child would inherit), nor the log.
    #[test]
    fn a_helper_secret_on_stderr_never_leaves_the_push_broker() {
        if !fence() {
            return;
        }
        let env = BrokerEnv::new();
        let repo = repo_on_feature_branch();
        let (port, endpoint) = receive_pack_endpoint(true);
        // git matches a credential URL including its port.
        let key = format!("credential.http://127.0.0.1:{port}.helper");
        env.global(&[&key, ""]);
        env.global(&[
            "--add",
            &key,
            &format!("!{} auth git-credential", env.gh().display()),
        ]);
        let plan = plan_for_endpoint(repo.path(), &read_only(&[repo.path()]), port);
        let ((outcome, log), fd2) = capture_fd2(|| {
            capture_log(|| fixed_form(run_push_test(&plan, &read_only(&[repo.path()]))))
        });
        let seen = stop(port, endpoint);
        assert!(
            seen.requests.iter().any(|r| r.ends_with("auth=true")),
            "the helper must have run: {seen:?}"
        );
        assert!(outcome.starts_with("pushed "), "{outcome}");
        for (sink, text) in [("result", &outcome), ("fd2", &fd2), ("log", &log)] {
            assert!(!text.contains(CANARY), "canary leaked to {sink}: {text}");
        }
    }

    /// F6 at the broker boundary: a refusal whose detail carries operator
    /// configuration (here a hostile helper value embedding the canary) is
    /// normalised to the fixed form; the detail never reaches the model.
    #[test]
    fn a_refusal_detail_is_normalised_to_the_fixed_form() {
        if !fence() {
            return;
        }
        let env = BrokerEnv::new();
        env.global(&["credential.helper", &format!("!echo {CANARY}")]);
        let repo = repo_on_feature_branch();
        let result = execute_governed_push(
            "git push",
            repo.path(),
            &read_only(&[repo.path()]),
            &mut None,
            None,
        );
        assert!(
            result.starts_with("failed(refused_by_harness):"),
            "{result}"
        );
        assert!(!result.contains(CANARY));
    }

    // -- the real outer dispatch --------------------------------------------

    /// Run `command` through the REAL `run_command` dispatch with a
    /// capturing display writer; returns (model result, terminal text).
    fn dispatch_run_command(ws: &Path, command: &str, caveats: &Caveats) -> (String, String) {
        dispatch_run_command_with_gate(ws, command, caveats, None)
    }

    fn dispatch_run_command_with_gate(
        ws: &Path,
        command: &str,
        caveats: &Caveats,
        gate: Option<&mut dyn PermissionGate>,
    ) -> (String, String) {
        #[derive(Clone, Default)]
        struct Shared(Arc<Mutex<Vec<u8>>>);
        impl std::io::Write for Shared {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let _ocap = crate::process_env::lock();
        let _ocap_off =
            crate::agentic::tools::disable_ocap_tests::EnvVar::set("NEWT_DISABLE_OCAP", "0");
        let terminal = Shared::default();
        let mut display =
            crate::agentic::display::ToolDisplay::new(terminal.clone(), false, 100, 40, false);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let governed_pr = std::sync::OnceLock::new();
        let command_directory = std::sync::OnceLock::new();
        let execution = std::sync::OnceLock::new();
        let result = runtime
            .block_on(super::super::execute_tool_with_display_cancellable(
                &mut display,
                "run_command",
                &serde_json::json!({ "command": command }),
                &ws.to_string_lossy(),
                false,
                40,
                caveats,
                &mut crate::agentic::NoMcp,
                super::super::ToolCollaborators {
                    permission_gate: gate,
                    governed_pr: Some(&governed_pr),
                    command_directory: Some(&command_directory),
                    execution: Some(&execution),
                    ..Default::default()
                },
                false,
                crate::agentic::PromptDisposition::Act,
                None,
            ))
            .unwrap()
            .unwrap();
        // #2741: existing hermetic PR-create tests ground the typed receipt
        // in real dispatch, not in parsing its model-facing rendering.
        if needs_pr_create_broker(command) && result.starts_with("pr_created ") {
            assert_eq!(execution.get(), Some(&crate::ExecOutcome::Passed));
            assert!(
                matches!(governed_pr.get(), Some(crate::git_staging::Outcome::PrCreated { url })
                if result == format!("pr_created {url}"))
            );
            assert_eq!(command_directory.get().map(|p| p.as_path()), Some(ws));
        } else if needs_pr_create_broker(command) && result.contains("failed(refused_by_harness)") {
            assert_eq!(
                execution.get(),
                Some(&crate::ExecOutcome::Denied),
                "{result}"
            );
        } else if needs_push_broker(command) && result.starts_with("pushed ") {
            assert!(matches!(
                governed_pr.get(),
                Some(crate::git_staging::Outcome::Pushed { .. })
            ));
        } else if !needs_pr_create_broker(command) && !needs_push_broker(command) {
            assert!(governed_pr.get().is_none());
        }
        drop(display);
        let text = String::from_utf8_lossy(&terminal.0.lock().unwrap()).into_owned();
        (result, text)
    }

    fn refs(repo: &Path) -> String {
        git(repo, &["for-each-ref", "--format=%(refname) %(objectname)"])
    }

    /// Grounds `a_declined_network_read_with_empty_exec_never_discovers_helpers`:
    /// a real executable planted first on PATH must never run before denial,
    /// nor after consent when the authenticated-Git boundary rejects its write root.
    #[test]
    #[ignore = "real hostile PATH and filesystem; weekly/release real-resource tier"]
    fn a_hostile_path_git_never_runs_during_network_read_approval() {
        let env = BrokerEnv::new();
        let marker = env.bin.path().join("spawned");
        let planted = env.bin.path().join("git");
        std::fs::write(
            &planted,
            format!(
                "#!/bin/sh\n: > {}\n",
                newt_mcp_config::mcp::shell_quote_arg(&marker.to_string_lossy())
            ),
        )
        .unwrap();
        std::fs::set_permissions(&planted, std::fs::Permissions::from_mode(0o700)).unwrap();
        let caveats = Caveats {
            net: Scope::none(),
            exec: Scope::none(),
            fs_write: Scope::only([env.bin.path().to_string_lossy().into_owned()]),
            ..Caveats::top()
        };
        for allow in [false, true] {
            let mut gate = super::tests::EgressGate {
                allow,
                ..Default::default()
            };
            let result =
                approve_network_read("git ls-remote origin", &caveats, &mut Some(&mut gate));
            assert!(!marker.exists(), "hostile Git ran with allow={allow}");
            assert_eq!(gate.seen.len(), 1);
            if allow {
                assert_eq!(result.unwrap().unwrap().exec, Scope::none());
            } else {
                assert!(result.unwrap_err().contains("No command ran"));
            }
        }
    }

    /// Grounds `a_git_network_read_asks_for_one_commands_egress`: that mocked test
    /// was green while a live fetch still failed, because approving the network did
    /// not let Git run its own transport helper under a restricted exec scope. Here
    /// the real confined shell, with only `git` and `head` granted and no network,
    /// must reach a loopback HTTP remote once the operator approves, and must not
    /// dial at all when the operator declines.
    #[test]
    #[ignore = "real Git, sandbox and HTTP; weekly/release real-resource tier"]
    fn an_approved_network_read_dials_an_http_remote_from_the_confined_shell() {
        if !fence() {
            return;
        }
        let _env = BrokerEnv::new();
        let repo = repo_on_feature_branch();
        let caveats = Caveats {
            exec: Scope::only(["git".to_string(), "head".to_string()]),
            ..with_net(&[repo.path()], Scope::only([]))
        };
        for allow in [true, false] {
            let (port, endpoint) = receive_pack_endpoint(false);
            let command = format!("git ls-remote http://127.0.0.1:{port}/o/r.git 2>&1 | head -3");
            let (output, _) = dispatch_run_command_with_gate(
                repo.path(),
                &command,
                &caveats,
                Some(&mut super::tests::EgressGate {
                    allow,
                    ..Default::default()
                }),
            );
            let seen = stop(port, endpoint);
            let dialed = seen
                .requests
                .iter()
                .any(|line| line.contains("/o/r.git/info/refs?service=git-upload-pack"));
            assert_eq!(dialed, allow, "allow={allow}: {output} / {seen:?}");
            if !allow {
                // The refusal names the verb the command ran, `ls-remote` here.
                assert!(
                    output.contains("network access for this `git ls-remote` was not granted"),
                    "{output}"
                );
            }
        }
    }

    /// A compound command can mask a failed fetch with its last exit status.
    /// The fallback must still tell the agent how to reach the SSH-capable path.
    #[test]
    #[ignore = "real Git and confined shell; weekly/release real-resource tier"]
    fn compound_fetch_explains_how_to_use_host_authentication() {
        let _env = BrokerEnv::new();
        let repo = repo_on_feature_branch();
        let caveats = Caveats {
            fs_write: Scope::only([repo.path().to_string_lossy().into_owned()]),
            net: Scope::none(),
            ..Caveats::top()
        };
        let mut gate = super::tests::EgressGate {
            allow: true,
            ..Default::default()
        };
        let (out, _) = dispatch_run_command_with_gate(
            repo.path(),
            "git status --short && git fetch missing-remote --prune 2>&1; echo done",
            &caveats,
            Some(&mut gate),
        );
        assert_eq!(gate.seen.len(), 1);
        assert!(out.contains("done"), "{out}");
        assert!(out.contains("standalone `git fetch <remote>`"), "{out}");
    }

    /// Grounds `broker_trust_failure_then_declined_approval_never_spawns` at
    /// the real run_command boundary, with a writable Git first on PATH.
    #[test]
    #[ignore = "real Git and hostile PATH; weekly/release real-resource tier"]
    fn fetch_broker_hostile_path_fallback_never_spawns_after_decline() {
        assert!(fence(), "this grounding requires the native kernel fence");
        let env = BrokerEnv::new();
        let repo = repo_on_feature_branch();
        let planted = env.bin.path().join("git");
        let marker = env.bin.path().join("spawned");
        std::fs::write(
            &planted,
            format!(
                "#!/bin/sh\n: > {}\n",
                newt_mcp_config::mcp::shell_quote_arg(&marker.to_string_lossy())
            ),
        )
        .unwrap();
        std::fs::set_permissions(&planted, std::fs::Permissions::from_mode(0o700)).unwrap();
        let caveats = Caveats {
            net: Scope::none(),
            exec: Scope::only(["git".into()]),
            fs_write: Scope::only([
                repo.path().to_string_lossy().into_owned(),
                env.bin.path().to_string_lossy().into_owned(),
            ]),
            ..Caveats::top()
        };
        let mut gate = super::tests::EgressGate::default();
        let (output, _) = dispatch_run_command_with_gate(
            repo.path(),
            "git fetch origin",
            &caveats,
            Some(&mut gate),
        );
        assert!(
            output.contains("network access for this `git fetch` was not granted"),
            "{output}"
        );
        assert_eq!(gate.seen.len(), 1);
        assert!(!marker.exists(), "broker-refused Git ran in the fallback");
    }

    /// Grounds the deny-all policy guard with malicious repository URL config.
    /// The unfenced negative control reaches the loopback server, proving that
    /// the configured rewrite applies. Under an admitted deny-all fence on
    /// Linux or macOS, Git rejects the transport before reaching either target.
    /// Also grounds `seatbelt_deny_all_policy_requires_a_kernel_witness`.
    #[test]
    #[ignore = "real Git, HTTP and native fence; weekly/release real-resource tier"]
    fn fetch_broker_delivery_refuses_hostile_url_rewriting() {
        assert!(fence(), "this grounding requires the native kernel fence");
        let env = BrokerEnv::new();
        let repo = repo_on_feature_branch();
        let caveats = Caveats {
            fs_write: Scope::only([repo.path().to_string_lossy().into_owned()]),
            ..Caveats::top()
        };
        let tools = crate::git_staging::TrustedTools::authenticate(
            crate::git_staging::TrustContext::bind(&caveats.fs_write).unwrap(),
        )
        .unwrap();
        let staging =
            crate::git_staging::StagingRepo::create(&env._state.path().join("copy"), tools.ctx())
                .unwrap();
        let held = crate::git_staging::HeldRoots::bind(&caveats.fs_read).unwrap();
        let source = staging.path().to_str().unwrap();
        let workspace = repo.path().to_str().unwrap();
        let args = [
            "-C",
            workspace,
            "fetch",
            "--no-auto-maintenance",
            "--no-recurse-submodules",
            source,
            "+refs/heads/*:refs/remotes/origin/*",
        ];
        let (port, endpoint) = receive_pack_endpoint(false);
        let rewrite = format!("url.http://127.0.0.1:{port}/rewrite.insteadOf");
        git(repo.path(), &["config", &rewrite, source]);
        let before = refs(repo.path());
        let result = crate::git_staging::confined::confined_git(
            &tools,
            &staging,
            &args,
            Scope::only([format!("{workspace}/.git")]),
            &caveats,
            &held,
        );
        let seen = stop(port, endpoint);
        assert!(
            seen.requests.is_empty(),
            "delivery reached a rewritten host: {seen:?}"
        );
        let output = result.expect("the audited, unprivileged copy must be admitted");
        assert!(
            !output.success,
            "hostile source must not succeed: {output:?}"
        );
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("transport 'http' not allowed"),
            "Git must reject the rewritten transport: {output:?}"
        );
        assert_eq!(refs(repo.path()), before);

        // Negative control: the exact same repository rewrite has a witness.
        let (port, endpoint) = receive_pack_endpoint(false);
        git(repo.path(), &["config", "--unset", &rewrite]);
        git(
            repo.path(),
            &[
                "config",
                &format!("url.http://127.0.0.1:{port}/rewrite.insteadOf"),
                source,
            ],
        );
        let _ = tools
            .git(args)
            .current_dir(staging.path())
            .output()
            .unwrap();
        let seen = stop(port, endpoint);
        assert!(
            !seen.requests.is_empty(),
            "negative control did not exercise URL rewriting"
        );

        // A repository can also rewrite the source into an executable transport.
        // The file-only protocol floor must reject it even if local config opts in.
        git(
            repo.path(),
            &[
                "config",
                "--remove-section",
                &format!("url.http://127.0.0.1:{port}/rewrite"),
            ],
        );
        let marker = repo.path().join(".git/transport-ran");
        let helper = repo.path().join("transport");
        std::fs::write(
            &helper,
            format!(
                "#!/bin/sh\n: > {}\n",
                newt_mcp_config::mcp::shell_quote_arg(&marker.to_string_lossy())
            ),
        )
        .unwrap();
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700)).unwrap();
        git(repo.path(), &["config", "protocol.ext.allow", "always"]);
        git(
            repo.path(),
            &[
                "config",
                &format!("url.ext::{}.insteadOf", helper.display()),
                source,
            ],
        );
        let result = crate::git_staging::confined::confined_git(
            &tools,
            &staging,
            &args,
            Scope::only([format!("{workspace}/.git")]),
            &caveats,
            &held,
        );
        assert!(
            !marker.exists(),
            "repository-selected executable ran: {result:?}"
        );
        let output = result.expect("the audited, unprivileged copy must be admitted");
        assert!(
            !output.success,
            "executable transport succeeded: {output:?}"
        );
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("transport 'ext' not allowed"),
            "Git must reject the executable transport: {output:?}"
        );
        let _ = tools
            .git(args)
            .current_dir(staging.path())
            .output()
            .unwrap();
        assert!(
            marker.exists(),
            "negative control did not execute the rewritten transport"
        );
    }

    /// Grounds the partial-delivery reporting guard with an independently
    /// locked ref. Git can update `good` while refusing `locked`; the broker
    /// must report uncertainty instead of claiming a rollback it never made.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "real Git refs and native fence; weekly/release real-resource tier"]
    fn fetch_broker_delivery_reports_an_independent_ref_failure() {
        assert!(fence(), "this grounding requires the native kernel fence");
        let _env = BrokerEnv::new();
        let repo = repo_on_feature_branch();
        let remote = tempdir();
        git(remote.path(), &["init", "-q", "--bare", "-b", "main"]);
        let url = remote.path().to_str().unwrap();
        git(repo.path(), &["remote", "set-url", "origin", url]);
        git(
            repo.path(),
            &[
                "push",
                "-q",
                url,
                "HEAD:refs/heads/good",
                "HEAD:refs/heads/locked",
            ],
        );
        // Git 2.56 updates matching tracking refs even when push names a URL.
        // Remove that setup side effect so delivery must really update both refs.
        for name in ["good", "locked"] {
            git(
                repo.path(),
                &["update-ref", "-d", &format!("refs/remotes/origin/{name}")],
            );
        }
        assert!(!refs(repo.path()).contains("refs/remotes/origin/"));
        let refs_dir = repo.path().join(".git/refs/remotes/origin");
        std::fs::create_dir_all(&refs_dir).unwrap();
        std::fs::write(refs_dir.join("locked.lock"), "independent writer").unwrap();
        let caveats = Caveats {
            fs_write: Scope::only([repo.path().to_string_lossy().into_owned()]),
            ..with_net(&[repo.path()], Scope::only(["forge.example".to_string()]))
        };
        let result = fetch::execute_with("git fetch", repo.path(), &caveats, &mut None, |_| {
            Some("forge.example".into())
        })
        .unwrap()
        .answer();
        let after = refs(repo.path());
        assert!(
            after.contains("refs/remotes/origin/good"),
            "successful ref did not update: {result} / {after}"
        );
        assert!(
            !after.contains("refs/remotes/origin/locked"),
            "locked ref unexpectedly updated: {after}"
        );
        assert!(result.contains("may have changed"), "{result}");
        assert!(
            !result.contains("Nothing in the repository changed"),
            "{result}"
        );
    }

    /// #3148 real-repo twin of `a_local_remote_verdict_runs_in_the_fence_..`: a
    /// configured remote whose URL is a path on this machine resolves, through the
    /// production URL reader and host rule, to the local-remote verdict and no
    /// prompt, while a configured https remote is not waved through. Grounds the
    /// mocked dispatch test in real remote configuration.
    #[test]
    #[ignore = "real Git; weekly/release real-resource tier"]
    fn a_local_path_remote_is_fetched_in_the_fence_without_a_network_prompt_real_repo() {
        let _env = BrokerEnv::new();
        let repo = repo_on_feature_branch();
        let local = tempdir();
        git(local.path(), &["init", "-q", "--bare", "-b", "main"]);
        git(
            repo.path(),
            &["remote", "add", "upstream", local.path().to_str().unwrap()],
        );
        git(
            repo.path(),
            &["remote", "add", "forge", "https://forge.example/o/r.git"],
        );
        let caveats = Caveats {
            fs_write: Scope::only([repo.path().to_string_lossy().into_owned()]),
            ..with_net(&[repo.path()], Scope::none())
        };
        let verdict = |command: &str| {
            fetch::execute_with(command, repo.path(), &caveats, &mut None, |url| {
                crate::git_hardening::push_url_host(url).ok()
            })
        };
        assert_eq!(
            verdict("git fetch upstream"),
            Some(fetch::Brokered::LocalRemote)
        );
        // An adopted worktree cannot write the shared git directory. A dial needs
        // that; a local path does not, so it still reaches the verdict.
        let read_only = Caveats {
            fs_write: Scope::none(),
            ..caveats.clone()
        };
        assert_eq!(
            fetch::execute_with(
                "git fetch upstream",
                repo.path(),
                &read_only,
                &mut None,
                |url| { crate::git_hardening::push_url_host(url).ok() }
            ),
            Some(fetch::Brokered::LocalRemote),
            "a local path needs no write access to the git directory"
        );
        assert_eq!(
            verdict("git fetch forge").and_then(|v| match v {
                fetch::Brokered::LocalRemote => Some(()),
                fetch::Brokered::Answered(_) => None,
            }),
            None,
            "a network remote is brokered or prompted, never waved through"
        );
    }

    /// Grounds `fetch::tests`: those pin which commands the fetch broker takes;
    /// this runs one for real. The seed and deliver steps run in the kernel
    /// fence, the dial fetches a real repository, and the workspace ends up
    /// with the remote's new branch and its objects, and without the branch
    /// the remote deleted. A local repository stands in for the forge. On macOS
    /// this also grounds the admitted arm of the pure deny-all witness policy.
    #[test]
    #[ignore = "real Git and native fence; weekly/release real-resource tier"]
    fn a_brokered_fetch_brings_new_refs_and_objects_into_the_workspace() {
        assert!(fence(), "this grounding requires the native kernel fence");
        let _env = BrokerEnv::new();
        let repo = repo_on_feature_branch();
        let remote = tempdir();
        git(remote.path(), &["init", "-q", "--bare", "-b", "main"]);
        let remote_url = remote.path().to_str().unwrap();
        git(repo.path(), &["remote", "set-url", "origin", remote_url]);
        git(
            repo.path(),
            &[
                "push",
                "-q",
                remote_url,
                "HEAD:refs/heads/main",
                "HEAD:refs/heads/gone",
            ],
        );
        let caveats = Caveats {
            fs_write: Scope::only([repo.path().to_string_lossy().into_owned()]),
            ..with_net(&[repo.path()], Scope::only(["forge.example".to_string()]))
        };
        let fetch = |command: &str| {
            fetch::execute_with(command, repo.path(), &caveats, &mut None, |_| {
                Some("forge.example".to_string())
            })
            .expect("the broker handles this fetch")
            .answer()
        };

        let first = fetch("git fetch");
        let tracked = refs(repo.path());
        assert!(
            tracked.contains("refs/remotes/origin/gone"),
            "{first} / {tracked}"
        );

        // Elsewhere, someone adds a branch the workspace has no objects for
        // and deletes one it tracks.
        let other = tempdir();
        git(other.path(), &["clone", "-q", remote_url, "."]);
        let fresh = commit(other.path(), "new.txt", "new\n");
        git(
            other.path(),
            &["push", "-q", "origin", "HEAD:refs/heads/fresh"],
        );
        git(remote.path(), &["update-ref", "-d", "refs/heads/gone"]);

        let second = fetch("git fetch --prune 2>&1 | head -20");
        let tracked = refs(repo.path());
        assert!(
            tracked.contains(&format!("refs/remotes/origin/fresh {fresh}")),
            "{second} / {tracked}"
        );
        assert!(
            !tracked.contains("refs/remotes/origin/gone"),
            "{second} / {tracked}"
        );
        assert_eq!(git(repo.path(), &["cat-file", "-t", &fresh]), "commit");
        assert!(
            second.contains("fresh") && second.contains(remote_url),
            "{second}"
        );
        assert!(!second.contains("staging-"), "{second}");
        // #3109: a fetch that changes nothing still says so, and no step's
        // output carries the Xcode tool locator's complaints.
        let third = fetch("git fetch --prune");
        assert!(third.contains("already up to date"), "{third}");
        for result in [&first, &second, &third] {
            assert!(
                !result.contains("xcrun") && !result.contains("xcodebuild"),
                "{result}"
            );
        }
    }

    /// Grounds the fetch selection and approval guards: a real dispatch asks
    /// for the remote's HOST, and a decline runs no transfer.
    #[test]
    #[ignore = "real Git and dispatch; weekly/release real-resource tier"]
    fn a_declined_brokered_fetch_changes_nothing_and_names_the_host() {
        assert!(fence(), "this grounding requires the native kernel fence");
        let _env = BrokerEnv::new();
        let repo = repo_on_feature_branch();
        let caveats = Caveats {
            fs_write: Scope::only([repo.path().to_string_lossy().into_owned()]),
            ..with_net(&[repo.path()], Scope::only(["lms.example.com".to_string()]))
        };
        let before = refs(repo.path());
        let mut gate = Gate {
            allow: false,
            requests: vec![],
        };
        let (output, _) = dispatch_run_command_with_gate(
            repo.path(),
            "git fetch --prune",
            &caveats,
            Some(&mut gate),
        );
        assert!(
            output.contains("did not grant network access to 'github.com'"),
            "{output}"
        );
        assert_eq!(gate.requests.len(), 1, "{:?}", gate.requests);
        assert_eq!(gate.requests[0].target, "github.com");
        assert_eq!(refs(repo.path()), before);
    }

    /// #2719: the actual run_command path folds a worktree cd, intercepts
    /// wrappers, and reaches the operator. Denial prevents staging/dialing.
    #[test]
    fn wrapped_worktree_push_dispatch_reaches_gate_and_honors_denial() {
        if !fence() {
            return;
        }
        let _env = BrokerEnv::new();
        let repo = repo_on_feature_branch();
        let wt = repo.path().join("linked");
        git(
            repo.path(),
            &["worktree", "add", "-b", "linked", wt.to_str().unwrap()],
        );
        let before = refs(repo.path());
        for (push, expected) in [
            (
                r#"origin linked 2>&1 | tail -20; echo "EXIT:${PIPESTATUS[0]}""#,
                "EXIT:1",
            ),
            (
                r#"--dry-run origin HEAD:linked 2>&1 | head -5; echo "exit=$?""#,
                "exit=0",
            ),
        ] {
            let mut gate = Gate {
                allow: false,
                requests: vec![],
            };
            let command = format!("cd {} && git push {push}", wt.display());
            let (output, _) = dispatch_run_command_with_gate(
                repo.path(),
                &command,
                &with_net(&[repo.path()], Scope::only([])),
                Some(&mut gate),
            );
            assert_eq!(gate.requests.len(), 1, "{output}");
            assert!(
                output.contains("network permission was not granted"),
                "{output}"
            );
            assert!(output.contains("git push origin"), "{output}");
            assert!(output.contains(expected), "{output}");
            assert_eq!(refs(repo.path()), before);
        }
    }

    /// #2719: unsafe forms are refused with a safe explanation and retry.
    #[test]
    fn unsafe_push_forms_have_actionable_refusals() {
        let _env = BrokerEnv::new();
        let repo = repo_on_feature_branch();
        for command in [
            "git push --force",
            "git push > marker",
            "git push; touch marker",
            "git push origin HEAD:other",
            "git push origin HEAD:refs/heads/refs/heads/task",
        ] {
            let mut gate = Gate {
                allow: true,
                requests: vec![],
            };
            let output = execute_governed_push(
                command,
                repo.path(),
                &with_net(&[repo.path()], Scope::only([])),
                &mut Some(&mut gate),
                None,
            );
            assert!(gate.requests.is_empty(), "{command}");
            assert!(output.contains("Retry with run_command"), "{output}");
            assert!(!repo.path().join("marker").exists());
        }
    }

    /// Regression for #2700 through the real outer dispatch: `Scope::All`
    /// does not permit a local-path remote through the governed push broker.
    /// This repo is on `task`, not the default branch. Planning refuses the
    /// unsupported remote URL scheme, and neither repository's refs move.
    #[test]
    fn scope_all_push_to_a_local_path_is_refused_through_real_dispatch() {
        push_to_a_local_path_is_refused(false);
    }

    /// #2720: full filesystem and network authority cannot bypass destination policy.
    #[test]
    fn full_access_push_to_a_local_path_is_refused() {
        push_to_a_local_path_is_refused(true);
    }

    fn push_to_a_local_path_is_refused(full_access: bool) {
        if !fence() {
            return;
        }
        let _env = BrokerEnv::new();
        let repo = repo_on_feature_branch();
        let dest = tempdir();
        git(dest.path(), &["init", "-q", "--bare"]);
        git(
            repo.path(),
            &[
                "remote",
                "set-url",
                "origin",
                &dest.path().to_string_lossy(),
            ],
        );
        let (ws_before, dest_before) = (refs(repo.path()), refs(dest.path()));
        // Write authority over both trees: were the push to escape the
        // broker into the confined shell, it could really move `dest`.
        let caveats = if full_access {
            Caveats::top()
        } else {
            Caveats {
                net: Scope::All,
                fs_write: Scope::only(
                    [repo.path(), dest.path()].map(|p| p.to_string_lossy().into_owned()),
                ),
                ..read_only(&[repo.path()])
            }
        };
        let view = super::super::git_fixture::read_caveats(&[repo.path(), dest.path()]).fs_read;
        super::super::git_fixture::READ_VIEW.sync_scope(view, || {
            let error = plan_push_test(
                "git push origin task:task",
                repo.path(),
                &caveats,
                &mut None,
            )
            .unwrap_err();
            assert!(error.contains("unsupported remote URL scheme"), "{error}");
            let (result, _terminal) =
                dispatch_run_command(repo.path(), "git push origin task:task", &caveats);
            // No ref escaped the broker into either repository.
            assert_eq!(refs(repo.path()), ws_before);
            assert_eq!(refs(dest.path()), dest_before);
            assert!(result.contains("failed(refused_by_harness)"), "{result}");
        });
    }

    /// F6 canary, PR side, through the REAL outer dispatch: gh prints an
    /// unregistered secret on stderr while creating the PR. It reaches
    /// neither the model result, the terminal writer, fd 2, nor the log;
    /// the result is exactly the fixed form.
    #[test]
    fn a_gh_secret_on_stderr_never_leaves_pr_create_dispatch() {
        if !fence() {
            return;
        }
        let _env = BrokerEnv::new();
        let repo = repo_on_feature_branch();
        let (((result, terminal), log), fd2) = capture_fd2(|| {
            capture_log(|| {
                dispatch_run_command(
                    repo.path(),
                    "gh pr create --title t --body b",
                    &read_only(&[repo.path()]),
                )
            })
        });
        assert!(
            result.contains("pr_created https://github.com/o/r/pull/7"),
            "{result}"
        );
        for (sink, text) in [
            ("model result", &result),
            ("terminal", &terminal),
            ("fd2", &fd2),
            ("log", &log),
        ] {
            assert!(!text.contains(CANARY), "canary leaked to {sink}: {text}");
        }
    }

    include!("native_git/pr_create_tests.rs");
    include!("native_git/remote_delete_tests.rs");
    include!("native_git/gh_read_ground.rs");

    // -- gh pr create planning ----------------------------------------------

    #[test]
    fn granted_host_plans_the_exact_fixed_pr_create() {
        let _env = BrokerEnv::new();
        let repo = repo_on_feature_branch();
        let mut gate = Gate {
            allow: true,
            requests: vec![],
        };
        let plan = plan_pr_create_test(
            "gh pr create --title 't' --body 'b'",
            repo.path(),
            &with_net(&[repo.path()], Scope::only([])),
            &mut Some(&mut gate),
        )
        .unwrap();
        assert_eq!(
            (
                plan.repo.as_str(),
                plan.base.as_str(),
                plan.head.as_str(),
                plan.title.as_str(),
                plan.body.as_str()
            ),
            ("o/r", "main", "task", "t", "b")
        );
        assert_eq!(gate.requests[0].target, "github.com");
    }

    #[test]
    fn unsupported_pr_create_flags_are_refused() {
        let _env = BrokerEnv::new();
        let repo = repo_on_feature_branch();
        let err = plan_pr_create_test(
            "gh pr create --title t --body b --repo other/repo",
            repo.path(),
            &read_only(&[repo.path()]),
            &mut None,
        )
        .unwrap_err();
        assert!(err.contains("unsupported"), "{err}");
    }

    /// #3721: a remote the broker cannot push to is refused for that
    /// reason. The result used to blame tool ownership and read authority,
    /// because the refusal carried no reason safe to show.
    #[test]
    fn an_unsupported_remote_is_refused_for_what_it_is() {
        if !fence() {
            return;
        }
        let _env = BrokerEnv::new();
        for url in ["https://gitlab.example.com/o/r.git", "/srv/git/r.git"] {
            let repo = repo_on_feature_branch();
            git(repo.path(), &["remote", "set-url", "origin", url]);
            let caveats = read_only(&[repo.path()]);
            let output = execute_governed_push("git push", repo.path(), &caveats, &mut None, None);
            assert!(
                output.contains("only an https or ssh remote on github.com"),
                "{output}"
            );
            assert!(
                !output.contains("ownership") && !output.contains(url),
                "{output}"
            );
        }
    }

    #[test]
    fn non_github_remote_is_refused_for_pr_create() {
        let _env = BrokerEnv::new();
        let repo = repo_on_feature_branch();
        git(
            repo.path(),
            &[
                "remote",
                "set-url",
                "origin",
                "https://gitlab.example.com/o/r.git",
            ],
        );
        let err = plan_pr_create_test(
            "gh pr create --title t --body b",
            repo.path(),
            &read_only(&[repo.path()]),
            &mut None,
        )
        .unwrap_err();
        assert!(err.contains("github.com"), "{err}");
    }

    #[test]
    fn pr_create_plan_is_unaffected_by_a_hostile_repo_local_config() {
        let _env = BrokerEnv::new();
        let repo = repo_on_feature_branch();
        git(
            repo.path(),
            &[
                "config",
                "--local",
                "core.sshCommand",
                "ssh -oProxyCommand=evil",
            ],
        );
        let plan = plan_pr_create_test(
            "gh pr create --title t --body b",
            repo.path(),
            &read_only(&[repo.path()]),
            &mut None,
        )
        .unwrap();
        assert_eq!(plan.repo, "o/r");
    }

    #[test]
    fn pr_create_requires_exec_and_read_authority() {
        let _env = BrokerEnv::new();
        let repo = repo_on_feature_branch();
        let no_exec = Caveats {
            exec: Scope::only([]),
            ..read_only(&[repo.path()])
        };
        let err = plan_pr_create_test(
            "gh pr create --title t --body b",
            repo.path(),
            &no_exec,
            &mut None,
        )
        .unwrap_err();
        assert!(err.contains("exec authority"), "{err}");
        let err = plan_pr_create_test(
            "gh pr create --title t --body b",
            repo.path(),
            &read_only(&[]),
            &mut None,
        )
        .unwrap_err();
        assert!(err.contains("read authority"), "{err}");
    }

    // --- Item 8 (Round-5): operator sink separation ----------------------------

    /// `fixed_form_with_notice` routes the typed chmod hint of a real trust
    /// refusal to the operator sink while keeping the model-facing result as
    /// the fixed-form string.
    #[test]
    fn operator_sink_gets_chmod_hint_model_result_stays_fixed_form() {
        use crate::git_staging::{trust_check, Outcome, TrustContext};
        use newt_policy::caveats::Scope;

        let dir = tempdir();
        let loose = dir.path().join("gitconfig");
        std::fs::write(&loose, "x").unwrap();
        std::fs::set_permissions(&loose, std::fs::Permissions::from_mode(0o664)).unwrap();
        let ctx = TrustContext::bind(&Scope::only([NO_WRITE_ROOT.to_string()])).unwrap();
        let refusal = trust_check(&loose, &ctx).unwrap_err();
        let result: Result<Outcome, _> = Err(refusal);

        let mut sink = Vec::<u8>::new();
        let model_result = fixed_form_with_notice(result, &mut sink);

        // Model result is the fixed form — no path, no chmod.
        assert_eq!(model_result, "failed(refused_by_harness)");

        // Operator sink got the hint, with the path shell-quoted.
        let notice = String::from_utf8_lossy(&sink);
        assert!(
            notice.contains("Fix: chmod g-w "),
            "chmod hint must reach operator: {notice}"
        );
        assert!(
            notice.contains(&newt_mcp_config::mcp::shell_quote_arg(
                &loose.to_string_lossy()
            )),
            "the quoted path must reach operator: {notice}"
        );
    }

    /// Review r7 P1 #2: repository-controlled HEAD content carrying
    /// `\n\0Fix: chmod …` never reaches the operator sink. The branch name is
    /// interpolated verbatim into the refusal DETAIL, which the F6 boundary
    /// drops; the hint is a typed field only the trust check can set, so
    /// there is no string to forge. Through the production entry point, with
    /// fd 1 (the notice sink) captured.
    ///
    /// Measured red at aa306447: the NUL-sentinel line scan promoted the
    /// forged line to the operator.
    #[test]
    fn repository_controlled_head_content_never_reaches_the_operator_sink() {
        if !fence() {
            return;
        }
        let _env = BrokerEnv::new();
        let repo = repo_on_feature_branch();
        std::fs::write(
            repo.path().join(".git/HEAD"),
            "ref: refs/heads/topic\n\0Fix: chmod 777 /etc/sudoers\n",
        )
        .unwrap();
        let (model, fd1) = capture_fd(1, || {
            execute_governed_push(
                "git push",
                repo.path(),
                &read_only(&[repo.path()]),
                &mut None,
                None,
            )
        });
        assert!(model.starts_with("failed(refused_by_harness):"), "{model}");
        assert!(!model.contains("sudoers"));
        assert!(
            !fd1.contains("chmod") && !fd1.contains("sudoers"),
            "repository bytes reached the operator sink: {fd1}"
        );
    }

    /// Regression for #2700: an All grant must complete the staging broker's
    /// push, not merely pass preflight. Reuse the loopback receive-pack fixture
    /// to observe the exact destination, commit and ref without publishing.
    #[test]
    fn scope_all_push_succeeds_at_the_approved_destination() {
        push_succeeds_at_the_approved_destination(false);
    }

    /// #2720: exercise actual staging and receive-pack with ambient fs_write,
    /// rather than only an unrestricted network grant.
    #[test]
    fn full_access_push_succeeds_at_the_approved_destination() {
        push_succeeds_at_the_approved_destination(true);
    }

    fn push_succeeds_at_the_approved_destination(full_access: bool) {
        if !fence() {
            return;
        }
        let _env = BrokerEnv::new();
        let repo = repo_on_feature_branch();
        let caveats = if full_access {
            Caveats::top()
        } else {
            with_net(&[repo.path()], Scope::All)
        };
        let view = super::super::git_fixture::read_caveats(&[repo.path()]).fs_read;
        super::super::git_fixture::READ_VIEW.sync_scope(view, || {
            let approved = git(repo.path(), &["rev-parse", "task"]);
            let mut plan = plan_push_test("git push", repo.path(), &caveats, &mut None).unwrap();
            assert_eq!(plan.url, "https://github.com/o/r.git");
            // Same transport substitution as plan_for_endpoint: only the dial URL
            // changes; planning and the confined staging/push path are real.
            let (port, endpoint) = receive_pack_endpoint(false);
            plan.url = format!("http://127.0.0.1:{port}/o/r.git");
            let outcome = run_push_test(&plan, &caveats);
            let seen = stop(port, endpoint);
            assert_eq!(
                seen.update.as_deref(),
                Some(format!("{} {approved} refs/heads/task", "0".repeat(40)).as_str()),
                "{seen:?} / {outcome:?}"
            );
            assert!(
                seen.requests
                    .iter()
                    .any(|r| r.starts_with("POST /o/r.git/git-receive-pack ")),
                "{seen:?}"
            );
            assert_eq!(
                outcome.unwrap().to_string(),
                format!("pushed {approved} → github.com/o/r:task")
            );
        });
    }

    /// Regression for #2700: All must permit a successful PR-create through
    /// real dispatch. A fake gh records the actual destination and branch
    /// arguments; no live GitHub operation is performed.
    #[test]
    fn scope_all_pr_create_succeeds_at_the_approved_destination() {
        if !fence() {
            return;
        }
        let env = BrokerEnv::new();
        let repo = repo_on_feature_branch();
        let argv = env.home.path().join("pr-argv");
        std::fs::write(
            env.gh(),
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\n\
                 echo 'https://github.com/o/r/pull/7'\n",
                argv.display()
            ),
        )
        .unwrap();
        let (result, _) = dispatch_run_command(
            repo.path(),
            "gh pr create --title t --body b",
            &with_net(&[repo.path()], Scope::All),
        );
        assert!(
            result.contains("pr_created https://github.com/o/r/pull/7"),
            "{result}"
        );
        assert_eq!(
            std::fs::read_to_string(argv).unwrap(),
            "pr\ncreate\n--repo\ngithub.com/o/r\n--base\nmain\n--head\ntask\n--title\nt\n--body\nb\n"
        );
    }

    /// Negative control for #2700: removing the All preflight refusal must
    /// not let a restricted grant publish to an ungranted destination.
    #[test]
    fn restricted_net_still_refuses_push_and_pr_create() {
        let _env = BrokerEnv::new();
        let repo = repo_on_feature_branch();
        let caveats = with_net(&[repo.path()], Scope::only(["other.example".to_string()]));
        let push = plan_push_test("git push", repo.path(), &caveats, &mut None).unwrap_err();
        let pr = plan_pr_create_test(
            "gh pr create --title t --body b",
            repo.path(),
            &caveats,
            &mut None,
        )
        .unwrap_err();
        for error in [push, pr] {
            assert_eq!(
                error,
                "refused: no network authority for 'github.com' and no operator to ask"
            );
        }
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:33 EST | Date: 2026-12-25
