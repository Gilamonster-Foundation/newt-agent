//! Host-side gh reads. Shares PR-create's source-bound parser, gate, trusted
//! executables and private staging directory; never executes model shell text.
use super::super::git_words::{gh_verb, is_pr_create_verb};
use super::{
    ensure_net_granted, inspect_shell, is_gh, Caveats, GovernedCommand, Path, PermissionGate,
    ShellInspection,
};
use crate::git_staging as staging;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use tokio::time::Instant;

// Thirty seconds keeps a CI wait from hammering the same forge metadata.
const WATCH_INTERVAL: Duration = Duration::from_secs(30);
// Full CI takes 20–30 minutes; forty allows queue headroom while bounding the call.
/// Appended to a plain checks read that found pending checks.
pub(crate) const PENDING_HINT: &str =
    "Some checks are still pending. Add --watch to this command to wait for them in one call; do not poll.";
const WATCH_LIMIT: Duration = Duration::from_secs(40 * 60);

mod history;
pub(super) use history::push_context;

pub(in crate::agentic::tools) const UNAVAILABLE: &str = concat!(
    "refused: this gh verb is not available to this session. With the task worktree as cwd, ",
    "use standalone `gh pr list --head <branch> --state all` to check for existing PRs, ",
    "`gh pr create` to request a PR, `gh pr checks <n>` and `gh pr view <n>` to inspect a PR, ",
    "or `gh pr merge <n>` to request a governed squash merge of this session's PR. ",
    "To request issue publication, use standalone `gh issue create --title '<title>' --body '<body>'` ",
    "from the workspace root or its active task worktree."
);

pub(in crate::agentic::tools) fn refusal(source: &str) -> String {
    if GovernedCommand::parse(source).is_ok_and(|cmd| {
        let args = &cmd.argv;
        args.get(1).is_some_and(|a| a == "api")
            && args.iter().any(|a| a.contains("/issues/"))
            && args.iter().any(|a| a.starts_with("milestone="))
    }) {
        return format!(
            "refused: raw API calls are unavailable. {}",
            super::gh_issue::milestones::USAGE
        );
    }
    // Only offer deletion guidance for an actual branch-deletion request.
    // No API arguments are executed, forwarded, or reflected in the answer.
    if GovernedCommand::parse(source).is_ok_and(|command| {
        let args = &command.argv;
        args.get(1).is_some_and(|arg| arg == "api")
            && args
                .iter()
                .any(|arg| matches!(arg.as_str(), "DELETE" | "--method=DELETE" | "-XDELETE"))
            && args
                .iter()
                .any(|arg| arg.contains("/git/refs/heads/") || arg.contains("/git/ref/heads/"))
    }) {
        return format!(
            "refused: this gh verb is not available to this session. {}",
            super::remote_delete::USAGE
        );
    }
    UNAVAILABLE.into()
}

/// Known gh calls with no governed route, including calls delegated to a
/// shell child. This is routing guidance, not a new confinement boundary.
pub(in crate::agentic::tools) fn has_unsupported_gh(inspection: &ShellInspection) -> bool {
    inspection.commands.iter().any(|command| {
        (command.program.as_deref().is_some_and(is_gh)
            && !gh_verb(&command.argv).is_some_and(|(kind, verb)| {
                is_pr_create_verb(&kind, &verb) || read_verb(&kind, &verb)
            }))
            || command
                .descendant_execs
                .iter()
                .any(|child| is_gh(&child.program))
    }) || inspection.constructs.iter().any(|construct| {
        construct
            .inspection
            .as_deref()
            .is_some_and(has_unsupported_gh)
    })
}

pub(in crate::agentic::tools) struct ReadOutcome {
    pub stdout: String,
    pub code: Option<i32>,
}

fn read_verb(kind: &str, verb: &str) -> bool {
    matches!(
        (kind, verb),
        ("issue" | "pr", "view" | "list" | "status") | ("pr", "diff" | "checks")
    )
}

/// The same loose trigger / strict executor split as PR-create: unsupported
/// wrappers around a recognized read are refused, never silently stripped.
pub(in crate::agentic::tools) fn recognizes(source: &str) -> bool {
    fn contains(inspection: &ShellInspection) -> bool {
        inspection.commands.iter().any(|command| {
            command.program.as_deref().is_some_and(is_gh)
                && gh_verb(&command.argv).is_some_and(|(kind, verb)| read_verb(&kind, &verb))
        }) || inspection
            .constructs
            .iter()
            .any(|c| c.inspection.as_deref().is_some_and(contains))
    }
    inspect_shell(source).is_ok_and(|inspection| contains(&inspection))
}

// A repo spec cannot carry a URL, port, query, option or gh branch/URL selector.
fn repository(spec: &str) -> Result<(String, String), &'static str> {
    let parts: Vec<_> = spec.split('/').collect();
    let (host, owner, name) = match parts.as_slice() {
        [owner, name] => ("github.com", *owner, *name),
        [host, owner, name] => (*host, *owner, *name),
        _ => return Err("expected [host/]owner/repo"),
    };
    let host = newt_policy::caveats::parse_net_host(host).map_err(|_| "invalid forge host")?;
    // go-gh NormalizeHostname collapses GitHub subdomains and nested tenancy
    // names. Refuse aliases so approval and the argv name the SAME authority.
    // https://github.com/cli/go-gh/blob/trunk/pkg/auth/auth.go
    if host.ends_with(".github.com")
        || host.ends_with(".github.localhost")
        || host
            .strip_suffix(".ghe.com")
            .is_some_and(|tenant| tenant.contains('.'))
    {
        return Err("use the canonical forge hostname, not an API or subdomain alias");
    }
    let valid = |v: &str| {
        !v.is_empty()
            && !v.starts_with(['-', '.'])
            && v.bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c))
    };
    if !valid(owner) || !valid(name) {
        return Err("invalid repository owner or name");
    }
    Ok((host.clone(), format!("{host}/{owner}/{name}")))
}

/// Rebuild a small allowlist of data-only flags. No browser, pager, template,
/// jq, child watch loop, URL selector, file input/output, extension or alias surface.
fn arguments(argv: &[String]) -> Result<(Vec<String>, Option<String>, bool), &'static str> {
    if argv.len() < 3 || !is_gh(&argv[0]) || !read_verb(&argv[1], &argv[2]) {
        return Err("unsupported gh read command");
    }
    let (kind, verb) = (argv[1].as_str(), argv[2].as_str());
    let mut result = vec![kind.into(), verb.into()];
    let (mut repo, mut number, mut watch, mut head) = (None, false, false, false);
    let mut i = 3;
    while i < argv.len() {
        let word = &argv[i];
        let (flag, inline) = word
            .split_once('=')
            .map_or((word.as_str(), None), |(f, v)| (f, Some(v)));
        let canonical = match (verb, flag) {
            (_, "--repo" | "-R") => "--repo",
            (_, "--json") if verb != "diff" => "--json",
            ("list", "--limit" | "-L") => "--limit",
            ("list", "--state" | "-s") => "--state",
            ("list", "--head" | "-H") if kind == "pr" && !head => {
                head = true;
                "--head"
            }
            ("view", "--comments" | "-c") => "--comments",
            ("diff", "--name-only") => "--name-only",
            ("diff", "--patch") => "--patch",
            ("checks", "--required") => "--required",
            ("checks", "--watch") if inline.is_none() && !watch => {
                watch = true;
                i += 1;
                continue;
            }
            // gh's own companion to `--watch`. The harness watch already
            // returns at the first failed check, so the flag is accepted and
            // dropped: refusing it made a model conclude that watching
            // itself was unsupported.
            ("checks", "--fail-fast") if inline.is_none() => {
                i += 1;
                continue;
            }
            ("status", "--conflict-status" | "-c") if kind == "pr" => "--conflict-status",
            _ if !word.starts_with('-')
                && inline.is_none()
                && matches!(verb, "view" | "diff" | "checks")
                && !number
                && word.parse::<u64>().is_ok_and(|n| n > 0) =>
            {
                number = true;
                result.push(word.clone());
                i += 1;
                continue;
            }
            _ => return Err("unsupported gh read argument"),
        };
        if matches!(
            canonical,
            "--repo" | "--json" | "--limit" | "--state" | "--head"
        ) {
            let value = match inline {
                Some(v) => v,
                None => {
                    i += 1;
                    argv.get(i)
                        .map(String::as_str)
                        .ok_or("missing gh read flag value")?
                }
            };
            if value.is_empty() || value.starts_with('-') {
                return Err("invalid gh read flag value");
            }
            match canonical {
                "--repo" => {
                    if repo.is_some() {
                        return Err("duplicate repository flag");
                    }
                    repository(value)?;
                    repo = Some(value.into());
                }
                "--limit" if !value.parse::<usize>().is_ok_and(|n| (1..=100).contains(&n)) => {
                    return Err("limit must be 1 through 100")
                }
                "--head" => staging::validate_branch_name(value)
                    .map_err(|_| "expected a literal branch name for --head")?,
                "--state"
                    if !matches!(value, "open" | "closed" | "all")
                        && !(kind == "pr" && value == "merged") =>
                {
                    return Err("invalid state")
                }
                "--json"
                    if !value
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || c == b',') =>
                {
                    return Err("invalid JSON fields")
                }
                _ => {}
            }
            if canonical != "--repo" {
                result.extend([canonical.into(), value.into()]);
            }
        } else {
            if inline.is_some() {
                return Err("unexpected gh read flag value");
            }
            result.push(canonical.into());
        }
        i += 1;
    }
    if matches!(verb, "view" | "diff" | "checks") && !number {
        return Err("a positive issue or pull request number is required");
    }
    // gh JSON output has no pending exit status; keep watch on the table path.
    if watch && result.iter().any(|arg| arg == "--json") {
        return Err("unsupported gh read argument");
    }
    Ok((result, repo, watch))
}

fn origin_repository(cwd: &Path, caveats: &Caveats) -> Result<String, staging::Refusal> {
    let held = staging::HeldRoots::bind(&caveats.fs_read)?;
    let (common, _) = staging::discover_git_dirs(cwd, &held)?;
    let url = staging::literal_remote_url(&common, "origin", &held)?;
    let (host, owner, name) = crate::git_hardening::forge_owner_repo(&url)
        .ok_or_else(|| "invalid remote repository".to_string())?;
    Ok(format!("{host}/{owner}/{name}"))
}

pub(in crate::agentic::tools) async fn execute(
    source: &str,
    cwd: &Path,
    caveats: &Caveats,
    gate: &mut Option<&mut dyn PermissionGate>,
    read_progress: Option<&OnceLock<Option<content_addressable::RawContentId>>>,
    interrupted_output: Option<&Mutex<Option<String>>>,
    #[cfg(test)] probe: Option<&super::super::command_probe::Probe>,
) -> (String, crate::ExecOutcome) {
    use crate::ExecOutcome::{Denied, Failed, Passed};
    let command = match GovernedCommand::parse(source) {
        Ok(command) => command,
        Err(reason) => return (format!("refused: {reason}"), Denied),
    };
    let mut note = None;
    let run = async {
        let (mut argv, repo, watch) = arguments(&command.argv).map_err(str::to_owned)?;
        if !newt_policy::caveats::permits_path(&caveats.fs_read, &cwd.to_string_lossy())
            || !super::exec_granted(caveats, gate, "gh")
        {
            return Err("gh execution and workspace read authority are required".into());
        }
        let resolve = || {
            origin_repository(cwd, caveats)
                .map_err(|_| "cannot resolve an authorized origin repository".to_string())
        };
        #[cfg(test)]
        let resolve = || probe.map_or_else(resolve, |p| Ok(p.remote.clone()));
        let repo = repo.map_or_else(resolve, Ok)?;
        let (host, repo) = repository(&repo).map_err(str::to_owned)?;
        let mut approved = vec![host.clone()];
        ensure_net_granted(caveats, gate, &host, "read forge metadata")?;
        if cloud_host(&host) {
            let api = format!("api.{host}");
            ensure_net_granted(caveats, gate, &api, "read forge metadata")?;
            approved.push(api);
        }
        argv.extend(["--repo".into(), repo]);
        // FIRST executable discovery/spawn is after every network decision.
        let read = || async {
            #[cfg(test)]
            if let Some(probe) = probe {
                return probe.run(&host, &argv).await;
            }
            run_staged_read(&argv, &host, &approved, caveats).await
        };
        if !watch {
            let mut outcome = read().await;
            // A model polls by instinct, and identical pending tables are no
            // progress: say what waits instead.
            if let Ok(read) = &mut outcome {
                if read.code == Some(8)
                    && !read.stdout.trim().is_empty()
                    && argv.iter().any(|word| word == "checks")
                {
                    read.stdout = format!("{}\n{PENDING_HINT}\n", read.stdout.trim_end());
                }
            }
            return outcome;
        }
        let start = Instant::now();
        let deadline = start + WATCH_LIMIT;
        let mut first = None;
        let mut last = None;
        let mut completed = false;
        while Instant::now() < deadline {
            let Ok(outcome) = tokio::time::timeout_at(deadline, read()).await else {
                break;
            };
            let outcome = outcome?;
            first.get_or_insert_with(|| (outcome.stdout.clone(), outcome.code));
            if let Some(slot) = interrupted_output {
                *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(render(&command, &outcome));
            }
            // gh returns 8 for pending/queued checks, 1 for a failed check
            // (even alongside pending checks), and 0 when all are done.
            completed = outcome.code != Some(8);
            last = Some(outcome);
            if completed {
                break;
            }
            tokio::time::sleep_until((Instant::now() + WATCH_INTERVAL).min(deadline)).await;
        }
        if let Some(slot) = read_progress {
            let evidence = last
                .as_ref()
                .filter(|last| {
                    !last.stdout.is_empty()
                        && (completed
                            || first.as_ref().is_some_and(|(text, code)| {
                                text != &last.stdout || code != &last.code
                            }))
                })
                .map(|last| {
                    content_addressable::RawContentId::from_content(last.stdout.as_bytes())
                });
            let _ = slot.set(evidence);
        }
        note = Some(format!(
            "Waited {}s{}",
            start.elapsed().as_secs(),
            if completed {
                "."
            } else if last.is_some() {
                "; some checks are still pending. Run the same command again to keep waiting."
            } else {
                "; no check results received. Run the same command again to keep waiting."
            }
        ));
        Ok(last.unwrap_or(ReadOutcome {
            stdout: String::new(),
            code: Some(8),
        }))
    };
    match run.await {
        Ok(outcome) => {
            let mut rendered = render(&command, &outcome);
            if let Some(note) = note {
                rendered.push('\n');
                rendered.push_str(&note);
            }
            (
                rendered,
                if outcome.code == Some(0) {
                    Passed
                } else {
                    Failed
                },
            )
        }
        Err(reason) => (
            super::super::output_budget::cap_model_output(
                &command.render(
                    format!(
                        "refused: {}",
                        reason.strip_prefix("refused: ").unwrap_or(&reason)
                    ),
                    false,
                ),
                4096,
            ),
            Denied,
        ),
    }
}

fn render(command: &GovernedCommand, outcome: &ReadOutcome) -> String {
    let stdout = if outcome.stdout.is_empty() && outcome.code != Some(0) {
        "refused: gh read returned no output".into()
    } else {
        outcome.stdout.clone()
    };
    let mut rendered = super::super::output_budget::cap_model_output(
        &command.render_status(
            stdout.trim_end_matches('\n').into(),
            outcome.code.unwrap_or(1),
        ),
        4064,
    );
    match outcome.code {
        Some(0) => {}
        Some(code) => rendered.push_str(&format!("\n(exit {code})")),
        None => rendered.push_str("\n(terminated without an exit code)"),
    }
    rendered
}

/// Name the failed preparation step; the cause stays out of model-visible
/// text (it can quote a path or operator configuration).
#[cfg(unix)]
fn step<T, E>(name: &str, result: Result<T, E>) -> Result<T, String> {
    result.map_err(|_| format!("host gh read unavailable: {name} failed"))
}

#[cfg(unix)]
async fn run_staged_read(
    argv: &[String],
    host: &str,
    approved: &[String],
    caveats: &Caveats,
) -> Result<ReadOutcome, String> {
    use std::os::unix::fs::PermissionsExt;
    let (_short, staging, child) = {
        step(
            "availability preflight",
            staging::preflight_availability(caveats),
        )?;
        let ctx = step(
            "write-root binding",
            staging::TrustContext::bind(&caveats.fs_write),
        )?;
        let tools = step(
            "trusted executable authentication",
            staging::TrustedTools::authenticate(ctx),
        )?;
        // A short owner-only parent keeps the socket below macOS's 104-byte limit.
        // StagingRepo still authenticates it against the bound model-write roots.
        let short = step(
            "staging parent",
            tempfile::Builder::new()
                .prefix("ngh-")
                .permissions(std::fs::Permissions::from_mode(0o700))
                .tempdir_in("/tmp"),
        )?;
        let staging = step(
            "staging directory",
            staging::StagingRepo::create(&short.path().join("s"), tools.ctx()),
        )?;
        let mut child = step("trusted gh", tools.gh(argv))?;
        pin_environment(&mut child, staging.path(), host);
        if let Some(token) = step(
            "credential read",
            host_token(&tools, host, staging.path()).await,
        )? {
            child.env(
                if cloud_host(host) {
                    "GH_TOKEN"
                } else {
                    "GH_ENTERPRISE_TOKEN"
                },
                token,
            );
        }
        (short, staging, child)
    };
    super::gh_http::with_approved_http(staging.path(), approved, async {
        let output = tokio::process::Command::from(child)
            .kill_on_drop(true)
            .output()
            .await
            .map_err(|_| "could not start host gh read".to_string())?;
        Ok(ReadOutcome {
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            code: output.status.code(),
        })
    })
    .await
}

/// The fixed host-side credential read shared with issue publication. No
/// model arguments, shell, or raw diagnostics cross this boundary.
pub(super) async fn github_token(tools: &staging::TrustedTools, cwd: &Path) -> Option<String> {
    let argv = ["auth", "token", "--hostname=github.com"]
        .map(String::from)
        .to_vec();
    let bytes = super::gh_merge::bounded_gh(tools, cwd, argv).await.ok()?;
    let token = std::str::from_utf8(&bytes).ok()?.trim();
    (!token.is_empty() && token.bytes().all(|c| c.is_ascii_graphic())).then(|| token.to_owned())
}

/// The selected host's login in gh's `hosts.yml`, read under HOST authority:
/// the file is trust-checked, then opened beneath a handle on its own
/// directory alone. The session's `fs_read` is neither consulted nor widened,
/// so the model's file tools never gain access to the credential. Only the
/// selected host's token is returned, never configuration or aliases.
#[cfg(unix)]
async fn host_token(
    tools: &staging::TrustedTools,
    host: &str,
    cwd: &Path,
) -> Result<Option<String>, String> {
    let Some(dir) = staging::trusted_gh_config_dir(tools.ctx()).map_err(|e| e.to_string())? else {
        return Ok(None);
    };
    let file = dir.join("hosts.yml");
    if !file.exists() {
        return Ok(None);
    }
    staging::trust_check(&file, tools.ctx()).map_err(|e| e.to_string())?;
    let held = staging::HeldRoots::bind(&crate::Scope::only([dir.to_string_lossy().into_owned()]))
        .map_err(|e| e.to_string())?;
    let text = held
        .read_to_string(&dir, Path::new("hosts.yml"))
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    let config: serde_yaml::Value =
        serde_yaml::from_str(&text).map_err(|_| "invalid gh credentials".to_string())?;
    let Some(login) = config.get(host) else {
        return Ok(None);
    };
    if let Some(token) = login.get("oauth_token").and_then(serde_yaml::Value::as_str) {
        return Ok(Some(token.to_owned()));
    }
    // A keyring-backed login records only the active account in hosts.yml.
    // Keep the actual read inside its private HOME and HTTP socket even here.
    if host == "github.com"
        && login
            .get("user")
            .and_then(serde_yaml::Value::as_str)
            .is_some_and(|u| !u.is_empty())
    {
        return github_token(tools, cwd)
            .await
            .map(Some)
            .ok_or_else(|| "trusted gh cannot read the active login".into());
    }
    Ok(None)
}

#[cfg(not(unix))]
async fn run_staged_read(
    _: &[String],
    _: &str,
    _: &[String],
    _: &Caveats,
) -> Result<ReadOutcome, String> {
    Err("host gh reads require the Unix socket request boundary on this platform".into())
}

// gh's public/cloud instances have an api.<host> endpoint; GHES uses the
// same host. https://github.com/cli/cli/blob/trunk/internal/ghinstance/host.go
fn cloud_host(host: &str) -> bool {
    host == "github.com" || host == "github.localhost" || host.ends_with(".ghe.com")
}

// Pure command construction; TrustedTools already supplies env_clear and the
// authenticated PATH. Never forward ambient tokens or repository selectors.
#[cfg(any(unix, test))]
fn pin_environment(child: &mut std::process::Command, dir: &Path, host: &str) {
    child
        .current_dir(dir)
        .env("HOME", dir)
        .env("GH_CONFIG_DIR", dir)
        .env("GH_HOST", host)
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_TELEMETRY", "0")
        .env("DO_NOT_TRACK", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env("GH_NO_EXTENSION_UPDATE_NOTIFIER", "1")
        .env("GH_PAGER", "cat");
    for key in [
        "GH_REPO",
        "GH_TOKEN",
        "GITHUB_TOKEN",
        "GH_ENTERPRISE_TOKEN",
        "GITHUB_ENTERPRISE_TOKEN",
        "SSH_AUTH_SOCK",
    ] {
        child.env_remove(key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    /// #3395: one sentence for every failure hid which step failed.
    #[cfg(unix)]
    #[test]
    fn preparation_refusal_names_the_step_without_the_cause() {
        let refusal = step::<(), _>("credential read", Err("/home/u/.config/gh: token abc"));
        assert_eq!(
            refusal.unwrap_err(),
            "host gh read unavailable: credential read failed"
        );
    }

    #[test]
    fn gh_read_child_pinning_overrides_ambient_selectors_and_credentials() {
        // Command construction is pure: this executable is never resolved or run.
        let mut child = std::process::Command::new("never-executed");
        for key in [
            "GH_HOST",
            "GH_CONFIG_DIR",
            "HOME",
            "GH_TOKEN",
            "GH_ENTERPRISE_TOKEN",
            "GH_REPO",
        ] {
            child.env(key, "untrusted");
        }
        pin_environment(&mut child, Path::new("/private-staging"), "github.com");
        let env: std::collections::BTreeMap<_, _> = child.get_envs().collect();
        assert_eq!(
            env[std::ffi::OsStr::new("GH_HOST")],
            Some(std::ffi::OsStr::new("github.com"))
        );
        for key in ["HOME", "GH_CONFIG_DIR"] {
            assert_eq!(
                env[std::ffi::OsStr::new(key)],
                Some(std::ffi::OsStr::new("/private-staging"))
            );
        }
        for key in ["GH_TOKEN", "GH_ENTERPRISE_TOKEN", "GH_REPO"] {
            assert_eq!(env[std::ffi::OsStr::new(key)], None);
        }
    }
}
