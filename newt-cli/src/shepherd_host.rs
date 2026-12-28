//! `WorktreeHost` — the real [`MemberHost`] behind shepherd mode (#3370).
//!
//! One step gets one detached git worktree. One member is one `newt headless`
//! process in that worktree: a fresh context and its own backend resolution.
//! The host owns the deadline of a member and of an acceptance command,
//! computes the change itself, runs the commands on the build lane the
//! session's own builds use, and lands an accepted step as a commit of the
//! exact tree that was judged. This is the worker shape of `hartsock/shea`, on
//! newt's own headless entry point.
//!
//! A stop is a request before it is a kill. The host closes the member's
//! stdin, which a member reads as "end now" and answers by cancelling its
//! turn; that is what ends the tool processes the member started, each of
//! which leads a process group no kill of the member would reach. A member
//! that has not exited within [`GRACE`] is killed with its process group.
//!
//! A member's authority is `headless lane ⊓ seat.caveats`: the seat's caveats
//! travel in a file the member lane meets itself with, so nothing here can
//! hand a member more than its shepherd holds.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use content_addressable::ContentAddressable as _;
use newt_core::agentic::roster::{Member, Roster};
use newt_core::agentic::shepherd::{
    Change, CheckRun, MemberEnd, MemberHost, MemberProgress, Seat, MEMBER_ACTIVITY_PREFIX,
};
use newt_core::attribution::{Attribution, CommitAttribution};
use newt_core::config::BackendOverride;
use newt_core::confined_exec::{build_tool_request, ConstrainedExecutor, ExecRefused, ExecRequest};
use newt_core::Scope;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, BufReader};

use crate::flock_workspace::{flock_normalize_commands, worktree_id, WorktreeWorkspace};
mod checkout;
mod context;
mod flock;
use checkout::plan_checkout;
pub use flock::FlockHost;
mod publication;

/// How long one member, or one acceptance command, may run before the host
/// ends it.
pub const DEFAULT_DEADLINE: Duration = Duration::from_secs(45 * 60);
/// How long a member that was asked to end has to exit before it is killed.
const GRACE: Duration = Duration::from_secs(10);
/// How long the host reads on for a member's last lines once it has exited.
/// They are all there at once unless something the member started still
/// holds the pipe open, and that is not waited for.
const LAST_WORDS: Duration = Duration::from_millis(250);
/// Non-activity stderr lines kept to explain a member that died.
const STDERR_TAIL: usize = 8;
/// How much of each of a command's output streams is kept: far more than the
/// tail a round reads, and a bound on what a command that prints without end
/// can cost this process.
const OUTPUT_KEPT: usize = 64 * 1024;

pub struct WorktreeHost {
    /// The repository the plan runs against.
    dir: PathBuf,
    /// The binary a member runs: this one. It inherits this process's
    /// environment, so it resolves the config this session did: a
    /// `--config` file is exported as `NEWT_CONFIG` before anything runs.
    newt: PathBuf,
    deadline: Duration,
    default_check: Option<String>,
    open: Mutex<HashMap<String, WorktreeWorkspace>>,
    /// The session's worktree for what a run landed, while it exists.
    task: Mutex<Option<PathBuf>>,
    checks: Mutex<publication::LandingChecks>,
    /// The runtime this host was built on, for durable sub-agents' tasks.
    runtime: Option<tokio::runtime::Handle>,
}

impl WorktreeHost {
    /// # Errors
    /// When this host cannot confine a member or run an acceptance command
    /// (no kernel fence: Landlock on Linux, Seatbelt on macOS), or the
    /// running binary's own path cannot be resolved. A session with no host
    /// is never offered members, so the first is a refusal up front and not
    /// a run that spends every attempt on a lane that refuses each command.
    pub fn new(dir: PathBuf) -> anyhow::Result<Self> {
        anyhow::ensure!(
            newt_core::confined_exec::kernel_fs_fence_available(),
            "shepherd members need the confined lane, which this host cannot run \
             (it needs Landlock on Linux or Seatbelt on macOS)"
        );
        Ok(Self {
            // The build lane admits toolchains against absolute paths with no
            // `..` in them, and every worktree path is built on this one.
            // Simplified, because git does not take the `\\?\` form Windows
            // canonicalizes to (`git worktree add` cannot create it).
            dir: dunce::simplified(&dir.canonicalize()?).to_path_buf(),
            newt: std::env::current_exe()?,
            deadline: DEFAULT_DEADLINE,
            default_check: None,
            open: Mutex::default(),
            task: Mutex::default(),
            checks: Mutex::default(),
            runtime: tokio::runtime::Handle::try_current().ok(),
        })
    }

    /// The acceptance command for a step that names none. Unset by default: a
    /// repository's whole gate is too slow to run per step, so a step without
    /// a command is judged by the reviewer and recorded as unverified.
    #[must_use]
    pub fn with_default_check(mut self, command: Option<String>) -> Self {
        self.default_check = command;
        self
    }

    #[must_use]
    pub fn with_deadline(mut self, deadline: Duration) -> Self {
        self.deadline = deadline;
        self
    }

    fn past_deadline(&self) -> String {
        format!(
            "ended by the host at its deadline of {} minute(s)",
            self.deadline.as_secs() / 60
        )
    }

    fn workspaces(&self) -> MutexGuard<'_, HashMap<String, WorktreeWorkspace>> {
        self.open.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn run_member(&self, seat: Seat<'_>, member: &mut Member) -> anyhow::Result<MemberEnd> {
        let files = MemberFiles::create(&self.dir, member.id())?;
        std::fs::write(
            &files.brief,
            format!("{}\n\n{}", seat.profile.prompt.trim(), seat.brief),
        )?;
        std::fs::write(&files.caveats, serde_json::to_vec(seat.caveats)?)?;
        if let Some(grant) = seat.build_grant {
            std::fs::write(&files.build_grant, grant.canonical_form()?)?;
            member.record(&format!("Build approval: {}", grant.content_id()?));
        }

        let route = seat.route;
        if let Some(model) = &route.model {
            member.set_model(model);
        }
        let mut command = tokio::process::Command::new(&self.newt);
        configure_member(&mut command, route, seat.destination);
        command.args(member_argv(
            Path::new(seat.workspace),
            &files,
            route,
            seat.profile.tools.as_deref(),
            seat.build_grant.is_some(),
            offers_verdict(seat.role),
        ));
        // #3409 2a: the member's loop repairs a failing check itself, before
        // the harness's next attempt. Set either way, so an operator's own
        // setting never reaches a red step, whose check is meant to fail.
        for (name, value) in newt_core::agentic::shepherd::member_verify_env(&seat) {
            match value {
                Some(value) => command.env(name, value),
                None => command.env_remove(name),
            };
        }
        if seat.recording.is_some() {
            command.arg("--member-context").stdout(Stdio::piped());
        }
        let mut child = command.spawn()?;
        let mut context = context::receive(child.stdout.take());
        let stderr = BufReader::new(child.stderr.take().expect("stderr is piped"));
        let mut process = Spawned {
            lifeline: child.stdin.take(),
            child,
            status: None,
        };
        let (ended_early, heard) = supervise(stderr, &mut process, member, self.deadline).await;
        let trace = std::fs::read_to_string(&files.trace).unwrap_or_default();
        if let Some(history) = seat.recording {
            context::collect(&mut context, history, seat.workspace, seat.role, &trace).await;
        }
        let status = process
            .status
            .map_or("no exit status".to_string(), |status| status.to_string());
        Ok(member_end(
            MemberEnd::from_trace(&trace),
            ended_early,
            &status,
            &heard,
        ))
    }
}

/// A member process as its host handles it. A seam, so the unit tier drives
/// [`supervise`] without spawning anything.
trait MemberProcess: Send {
    /// Resolves once the process has exited. It may be dropped and asked again.
    fn exited(&mut self) -> impl std::future::Future<Output = ()> + Send;
    /// Ask the process to end, by closing its lifeline.
    fn release(&mut self);
    /// Kill the process and its process group. Called only before
    /// [`exited`](Self::exited) has resolved, so the group's id is still the
    /// process's own and cannot have been given to anything else.
    fn kill(&mut self);
}

struct Spawned {
    child: tokio::process::Child,
    lifeline: Option<tokio::process::ChildStdin>,
    status: Option<std::process::ExitStatus>,
}

/// The backstop when a member's guard expires or the runtime is dropped:
/// a member that never recorded an exit status is killed — with its whole
/// process group — rather than left to orphan the tool groups it started.
impl Drop for Spawned {
    fn drop(&mut self) {
        if self.status.is_none() {
            self.kill();
        }
    }
}

impl MemberProcess for Spawned {
    async fn exited(&mut self) {
        if self.status.is_none() {
            self.status = self.child.wait().await.ok();
        }
    }

    fn release(&mut self) {
        self.lifeline = None;
    }

    fn kill(&mut self) {
        #[cfg(unix)]
        if let Some(group) = self.child.id() {
            newt_core::confined_exec::kill_process_group(group);
        }
        let _ = self.child.start_kill();
    }
}

/// What a member's stderr said: each tool call goes to its row as it starts,
/// what the member reports between tool calls moves its row, and the count of
/// calls and the last few other lines are kept to explain a member that died.
/// Every line is the member heard from.
#[derive(Default)]
struct Heard {
    calls: u32,
    tail: Vec<String>,
}

impl Heard {
    fn take(&mut self, line: String, member: &Member) {
        if let Some(tool) = line.strip_prefix(MEMBER_ACTIVITY_PREFIX) {
            self.calls += 1;
            member.note(&format!("{tool} (call {})", self.calls));
        } else if let Some(progress) = MemberProgress::parse(&line) {
            member.progress(
                progress.phase.activity(),
                progress.chars,
                progress.phase.crawl_label(),
                &progress.crawl,
            );
        } else {
            member.heard();
            if self.tail.len() == STDERR_TAIL {
                self.tail.remove(0);
            }
            self.tail.push(line);
        }
    }
}

/// Watch one member process until it has exited. Returns why the host ended
/// it, or `None` when it exited by itself, with what its stderr said.
///
/// The stop and the deadline stay armed until the process has exited, not
/// until its stderr closes: a member whose stderr closes early is still
/// bounded, and one that exits while something it started holds the pipe is
/// not held to the deadline. Ending is two steps on one wall: the lifeline is
/// closed, and a member still running [`GRACE`] later is killed.
async fn supervise(
    stderr: impl AsyncBufRead + Unpin + Send,
    process: &mut impl MemberProcess,
    member: &mut Member,
    deadline: Duration,
) -> (Option<&'static str>, Heard) {
    let mut lines = stderr.lines();
    let mut heard = Heard::default();
    let mut open = true;
    let mut ending = None;
    let wall = tokio::time::sleep(deadline);
    tokio::pin!(wall);
    loop {
        let asked = tokio::select! {
            line = next_line(&mut lines), if open => {
                match line {
                    Some(line) => heard.take(line, member),
                    None => open = false,
                }
                continue;
            }
            () = process.exited() => break,
            () = member.stopped(), if ending.is_none() => "stopped by the operator",
            () = &mut wall => "ended by the host at its deadline",
        };
        if ending.is_some() {
            // Asked, and still here a grace later.
            process.kill();
            process.exited().await;
            break;
        }
        ending = Some(asked);
        process.release();
        wall.as_mut().reset(tokio::time::Instant::now() + GRACE);
    }
    if open {
        let last_words = async {
            while let Some(line) = next_line(&mut lines).await {
                heard.take(line, member);
            }
        };
        let _ = tokio::time::timeout(LAST_WORDS, last_words).await;
    }
    (ending, heard)
}

/// The next line of a member's stderr, or `None` once it is closed. A line
/// that is not UTF-8 is skipped: it is still a line, and not the member
/// exiting.
async fn next_line(lines: &mut tokio::io::Lines<impl AsyncBufRead + Unpin>) -> Option<String> {
    loop {
        match lines.next_line().await {
            Ok(line) => return line,
            Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {}
            Err(_) => return None,
        }
    }
}

/// Keep the build lane's own directory out of a step's change. The lane sets
/// `CARGO_TARGET_DIR` to `<worktree>/target` for every command, whatever the
/// project's own target directory is, so in a repository with no ignore rule
/// for a root `target/` an acceptance command that built anything would
/// itself change the tree it had just been asked about. The directory gets
/// the same self-ignore the harness's scratch directory has. A `target` the
/// repository already has there is the repository's own and is left alone.
fn ignore_build_target(worktree: &Path) -> std::io::Result<()> {
    let target = worktree.join("target");
    if target.symlink_metadata().is_ok() {
        return Ok(());
    }
    std::fs::create_dir(&target)?;
    std::fs::write(target.join(".gitignore"), "*\n")
}

/// One acceptance or format command as a request on the build lane the
/// session's own builds use: private build isolation where the platform has
/// it, the run's own scratch for HOME and TMPDIR, the operator's admitted
/// toolchains on PATH, the worktree as the only place it may write, and no
/// network. `worktree` must be absolute.
fn check_request(worktree: &Path, command: &str) -> Result<ExecRequest, ExecRefused> {
    let (program, args) = newt_core::agentic::build_check_argv(command);
    build_tool_request(worktree, worktree, program, args, &Scope::none())
        .with_operator_toolchains(&Scope::only([worktree.to_string_lossy().into_owned()]))
        .map(|request| request.keep_output_tail(OUTPUT_KEPT))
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
    use newt_core::agentic::roster::Roster;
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

/// The files one member run exchanges with its host. They live in the
/// repository's self-ignored scratch, outside every worktree, so they never
/// appear in a step's diff. Removed when the run is over.
struct MemberFiles {
    brief: PathBuf,
    caveats: PathBuf,
    build_grant: PathBuf,
    trace: PathBuf,
}

impl MemberFiles {
    fn create(repo: &Path, member: u64) -> std::io::Result<Self> {
        let dir = newt_core::scratch::ensure_scratch(repo)?.join("shepherd");
        std::fs::create_dir_all(&dir)?;
        let stem = format!("{}-m{member}", worktree_id());
        Ok(Self {
            brief: dir.join(format!("{stem}.brief.md")),
            caveats: dir.join(format!("{stem}.caveats.json")),
            build_grant: dir.join(format!("{stem}.build.cbor")),
            trace: dir.join(format!("{stem}.trace.jsonl")),
        })
    }
}

impl Drop for MemberFiles {
    fn drop(&mut self) {
        for path in [&self.brief, &self.caveats, &self.build_grant, &self.trace] {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// The argv of one member process. `--confined` is not optional: a member is
/// never the unconfined lane, whatever the session is.
/// Whether a seat's member is offered `submit_verdict`: a reviewer's only.
fn offers_verdict(role: &str) -> bool {
    role == "reviewer"
}

fn member_authority_args(argv: &mut Vec<OsString>, caveats: &Path, tools: Option<&[String]>) {
    argv.extend(["--member-caveats".into(), caveats.into()]);
    if let Some(tools) = tools {
        // A name containing the CLI delimiter cannot represent a single tool.
        let tools: Vec<_> = tools
            .iter()
            .map(String::as_str)
            .filter(|tool| !tool.contains(','))
            .collect();
        argv.extend(["--member-tools".into(), tools.join(",").into()]);
    }
}

/// Keep the lifeline, process group and resolved route identical for both member lifetimes.
fn configure_member(
    command: &mut tokio::process::Command,
    route: &BackendOverride,
    destination: Option<&str>,
) {
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    // Its own process group, so a kill reaches what it started in that
    // group, and a terminal's interrupt goes to the host, which stops its
    // members in order, and not to both at once.
    #[cfg(unix)]
    command.process_group(0);
    // The flags decide. The variables are kept in step with them so no
    // reader inside the member sees the session's model beside another
    // seat's backend.
    for (key, value) in [
        ("NEWT_PROVIDER", route.name.as_deref()),
        ("NEWT_DGX_MODEL", route.model.as_deref()),
        (
            newt_core::agentic::shepherd::MEMBER_DESTINATION_ENV,
            destination,
        ),
        // #3639: a member resolves its own private temp dir; it must never
        // inherit its parent's, so its fence cannot be widened by one.
        (newt_core::agentic::CHILD_TMPDIR_ENV, None),
    ] {
        match value {
            Some(value) => command.env(key, value),
            None => command.env_remove(key),
        };
    }
}

fn confined_member_argv(
    workspace: &Path,
    brief: &Path,
    trace: &Path,
    route: &BackendOverride,
) -> Vec<OsString> {
    // An unknown name is a hard error in the member: it never falls back.
    let mut argv: Vec<OsString> = crate::BackendArgs::route_argv(route)
        .into_iter()
        .map(OsString::from)
        .collect();
    argv.extend([
        "headless".into(),
        "--confined".into(),
        "--member".into(),
        "--cwd".into(),
        workspace.into(),
        "--instruction-file".into(),
        brief.into(),
        "--events".into(),
        trace.into(),
    ]);
    argv
}

fn member_argv(
    workspace: &Path,
    files: &MemberFiles,
    route: &BackendOverride,
    tools: Option<&[String]>,
    build_grant: bool,
    reviewer: bool,
) -> Vec<OsString> {
    let mut argv = confined_member_argv(workspace, &files.brief, &files.trace, route);
    // The role's tool list (#3384), when its file has one.
    if build_grant {
        argv.extend(["--member-build-grant".into(), (&files.build_grant).into()]);
    }
    member_authority_args(&mut argv, &files.caveats, tools);
    // Only a reviewer is offered `submit_verdict`.
    if reviewer {
        argv.push("--member-verdict".into());
    }
    argv
}

/// Decide a member's end from what its process left behind. A member the host
/// ended, or one that wrote no end record, did not finish: its end carries an
/// error naming why, never a guessed success. One that wrote no record keeps
/// the tool calls its host counted.
fn member_end(
    recorded: Option<MemberEnd>,
    ended_early: Option<&str>,
    status: &str,
    heard: &Heard,
) -> MemberEnd {
    match (recorded, ended_early) {
        (Some(end), None) => end,
        (recorded, Some(why)) => MemberEnd {
            error: Some(why.to_string()),
            ..recorded.unwrap_or_default()
        },
        (None, None) => MemberEnd {
            error: Some(format!(
                "the member process ended without a result ({status}): {}",
                heard.tail.join(" | ")
            )),
            tool_calls: heard.calls,
            ..MemberEnd::default()
        },
    }
}

/// The commit message of an accepted step: the step's subject, attributed to
/// the models that wrote it by the same finalizer every newt commit uses.
fn landing_message(
    subject: &str,
    models: &[String],
    identity: &newt_core::AgentIdentity,
) -> String {
    let Some((first, rest)) = models.split_first() else {
        return subject.to_string();
    };
    let mut landing = CommitAttribution::from_identity(first.clone(), identity);
    landing.harness_name.push_str(" flock");
    let others: Vec<_> = rest
        .iter()
        .map(|model| Attribution {
            model: model.clone(),
            ..landing.active_attribution()
        })
        .collect();
    landing.finalize_message_with(subject, &others)
}

#[async_trait]
impl MemberHost for WorktreeHost {
    fn flock_launcher(
        &self,
    ) -> Option<std::sync::Arc<dyn newt_core::agentic::flock::FlockLauncher>> {
        let host = FlockHost::new(self.dir.clone(), self.runtime.clone()?).ok()?;
        Some(std::sync::Arc::new(host))
    }

    fn root(&self) -> String {
        self.dir.to_string_lossy().into_owned()
    }

    fn for_plan(
        self: std::sync::Arc<Self>,
        cwd: &Path,
        plan: &newt_core::PlanSnapshot,
        prompt: &str,
        caveats: &newt_core::Caveats,
    ) -> Result<(std::sync::Arc<dyn MemberHost>, String), String> {
        let (repo, commit) = plan_checkout(
            &self.dir,
            cwd,
            plan.cwd.as_deref(),
            plan.base_ref.as_deref(),
            prompt,
            caveats,
        )?;
        if repo == self.dir {
            return Ok((self, commit));
        }
        let host = Self::new(repo)
            .map_err(|e| e.to_string())?
            .with_default_check(self.default_check.clone())
            .with_deadline(self.deadline);
        Ok((std::sync::Arc::new(host), commit))
    }

    fn check_files(
        &self,
        workspace: &str,
        files: &newt_core::agentic::shepherd::MemberWrites,
    ) -> Result<(), String> {
        for path in files.paths() {
            let file = Path::new(workspace).join(path);
            // Resolve under the new worktree only. The member binds each
            // physical grant again immediately before building its tool list.
            if !file.symlink_metadata().is_ok_and(|m| m.is_file())
                || !file.canonicalize().is_ok_and(|actual| actual == file)
            {
                return Err(format!(
                    "assigned path {path:?} must be an existing project file"
                ));
            }
        }
        Ok(())
    }

    fn open(&self, base_ref: &str) -> Result<String, String> {
        let workspace = WorktreeWorkspace::create(&self.dir, &worktree_id(), base_ref)
            .map_err(|error| error.to_string())?;
        ignore_build_target(workspace.path()).map_err(|error| error.to_string())?;
        let handle = workspace.path().to_string_lossy().into_owned();
        self.workspaces().insert(handle.clone(), workspace);
        Ok(handle)
    }

    fn move_items(
        &self,
        workspace: &str,
        mv: &newt_core::agentic::shepherd::mechanical::Move,
    ) -> Result<Option<String>, String> {
        newt_core::agentic::shepherd::mechanical::apply(Path::new(workspace), mv)
    }

    async fn run(&self, seat: Seat<'_>, member: &mut Member) -> MemberEnd {
        self.run_member(seat, member)
            .await
            .unwrap_or_else(|error| MemberEnd {
                error: Some(format!("the member could not be started: {error}")),
                ..MemberEnd::default()
            })
    }

    fn default_check(&self) -> Option<String> {
        self.default_check.clone()
    }

    fn formatters(&self, workspace: &str) -> Vec<String> {
        flock_normalize_commands(Path::new(workspace))
    }

    async fn check(&self, workspace: &str, command: &str, run: &Roster) -> CheckRun {
        let request = match check_request(Path::new(workspace), command) {
            Ok(request) => request.timeout(self.deadline),
            Err(refusal) => {
                return CheckRun {
                    exit: None,
                    output: format!("the command was refused before it ran: {refusal}"),
                }
            }
        };
        let ended = |why: String| CheckRun {
            exit: None,
            output: why,
        };
        // The executor kills the command at the deadline, and on a halt, and
        // then returns. It first reads the command's output to its end, and
        // something the command started that left its process group can
        // hold that open: the two walls below are for that case alone, so
        // that neither a stop nor the deadline waits on it.
        let stopped = async {
            run.halt().await;
            tokio::time::sleep(GRACE).await;
        };
        tokio::select! {
            out = ConstrainedExecutor::run_async_until(request, run.halt()) => match out {
                Ok(out) => {
                    let output = format!(
                        "{}{}",
                        String::from_utf8_lossy(&out.stdout),
                        String::from_utf8_lossy(&out.stderr)
                    );
                    if out.timed_out {
                        ended(format!("{output}\n{}", self.past_deadline()))
                    } else {
                        CheckRun {
                            exit: out.code,
                            output,
                        }
                    }
                }
                Err(refusal) => ended(format!("the command could not be run: {refusal}")),
            },
            () = stopped => ended("stopped by the operator".to_string()),
            () = tokio::time::sleep(self.deadline + GRACE) => ended(self.past_deadline()),
        }
    }

    fn checkout_tip_containing(&self, commit: &str) -> Option<String> {
        let head =
            crate::flock_workspace::git(&self.dir, &["rev-parse", "--verify", "HEAD^{commit}"])
                .ok()?;
        crate::flock_workspace::git(&self.dir, &["merge-base", "--is-ancestor", commit, &head])
            .ok()?;
        Some(head)
    }

    fn change(&self, workspace: &str) -> Result<Change, String> {
        let workspaces = self.workspaces();
        let workspace = workspaces
            .get(workspace)
            .ok_or("the step's worktree is gone")?;
        let (tree, diff) = workspace.snapshot().map_err(|error| error.to_string())?;
        let paths = workspace
            .changed_paths()
            .map_err(|error| error.to_string())?;
        Ok(Change { tree, diff, paths })
    }

    fn find(&self, workspace: &str, tree: &str, lines: &[String]) -> Vec<(String, usize, String)> {
        self.workspaces()
            .get(workspace)
            .map_or_else(Vec::new, |workspace| workspace.find_lines(tree, lines))
    }

    fn land(
        &self,
        workspace: &str,
        tree: &str,
        subject: &str,
        models: &[String],
    ) -> Result<(String, String), String> {
        let workspaces = self.workspaces();
        let workspace = workspaces
            .get(workspace)
            .ok_or("the step's worktree is gone")?;
        let identity = newt_core::AgentIdentity::resolve().unwrap_or_default();
        let (name, email) = identity.git_author();
        workspace
            .commit_tree(
                tree,
                &format!("shepherd/{}", worktree_id()),
                &name,
                &email,
                &landing_message(subject, models, &identity),
            )
            .map_err(|error| error.to_string())
    }

    fn remember_landing(
        &self,
        landed: &newt_core::agentic::shepherd::Landed,
        trial: &newt_core::agentic::shepherd::Trial,
    ) {
        self.checks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                (landed.commit.clone(), trial.tree.clone()),
                trial.checks.clone(),
            );
    }

    fn publication(&self, branch: &str) -> Option<newt_core::worktree_adoption::ShepherdDraft> {
        publication::draft(
            &self.dir,
            branch,
            &self.checks.lock().unwrap_or_else(PoisonError::into_inner),
        )
        .ok()
    }

    fn consolidate(&self, base_ref: &str, branches: &[String]) -> Result<(String, String), String> {
        let identity = newt_core::AgentIdentity::resolve().unwrap_or_default();
        let (name, email) = identity.git_author();
        WorktreeWorkspace::consolidate_branches(
            &self.dir,
            &format!("shepherd-{}", worktree_id()),
            base_ref,
            branches,
            &name,
            &email,
        )
        .map_err(|error| error.to_string())
    }

    fn task_worktree(
        &self,
        rev: &str,
        branch: Option<&str>,
    ) -> Result<(String, Option<String>), String> {
        let mut task = self.task.lock().unwrap_or_else(PoisonError::into_inner);
        // One at a time, unless the earlier one holds work: it is where the
        // session works after a run, so it is removed only if git agrees
        // (no `--force`) and is otherwise left where it is.
        let kept = task.take().and_then(|earlier| {
            let _ = crate::flock_workspace::git(&self.dir, &["worktree", "prune"]);
            let removed = !earlier.exists()
                || crate::flock_workspace::git(
                    &self.dir,
                    &["worktree", "remove", &earlier.to_string_lossy()],
                )
                .is_ok();
            (!removed).then(|| earlier.to_string_lossy().into_owned())
        });
        let made = WorktreeWorkspace::create_kept(&self.dir, &worktree_id(), rev, branch);
        let path = match (made, &kept) {
            (Ok(path), _) => path,
            (Err(error), Some(earlier)) => {
                // Keep tracking the one that is still there.
                *task = Some(PathBuf::from(earlier));
                return Err(format!(
                    "{error}; {}",
                    newt_core::agentic::shepherd::kept_earlier_note(earlier)
                ));
            }
            (Err(error), None) => return Err(error.to_string()),
        };
        *task = Some(path.clone());
        Ok((path.to_string_lossy().into_owned(), kept))
    }

    fn branch_at(&self, commit: &str) -> Option<String> {
        // A step lands on its own `shepherd/…` branch, and steps are a
        // chain, so the last one to land is the branch that holds them all.
        let branches = crate::flock_workspace::git(
            &self.dir,
            &[
                "for-each-ref",
                "--points-at",
                commit,
                "--format=%(refname:short)",
                "refs/heads/shepherd/",
            ],
        )
        .ok()?;
        branches.lines().next().map(str::to_string)
    }

    fn close(&self, workspace: &str, keep: bool) {
        if let Some(workspace) = self.workspaces().remove(workspace) {
            if keep {
                // A step that did not land keeps its worktree, so its partial
                // work can be rescued.
                workspace.keep();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use newt_core::TurnEndReason;

    fn files() -> MemberFiles {
        MemberFiles {
            brief: "/s/b.md".into(),
            caveats: "/s/c.json".into(),
            build_grant: "/s/build.cbor".into(),
            trace: "/s/t.jsonl".into(),
        }
    }

    fn argv(model: Option<&str>) -> Vec<String> {
        argv_of(&BackendOverride {
            model: model.map(str::to_string),
            ..BackendOverride::default()
        })
    }

    fn argv_of(route: &BackendOverride) -> Vec<String> {
        let files = files();
        let argv = member_argv(Path::new("/wt"), &files, route, None, false, false);
        // The paths are fixtures; nothing was created, so nothing is removed.
        std::mem::forget(files);
        argv.into_iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn a_member_is_always_the_confined_lane_with_its_caveats_met() {
        let argv = argv(None);
        assert_eq!(argv[0], "headless");
        for flag in ["--confined", "--member", "--member-caveats", "--events"] {
            assert!(argv.iter().any(|a| a == flag), "{flag} in {argv:?}");
        }
        assert!(!argv.iter().any(|a| a == "--unsafe-host-exec"));
        let cwd = argv.iter().position(|a| a == "--cwd").unwrap();
        assert_eq!(argv[cwd + 1], "/wt");
        assert!(!argv.iter().any(|a| a == "--member-build-grant"));
    }

    #[test]
    fn member_build_grant_travels_beside_caveats_only_when_present() {
        let files = files();
        let argv = member_argv(
            Path::new("/wt"),
            &files,
            &BackendOverride::default(),
            None,
            true,
            false,
        );
        std::mem::forget(files);
        let at = argv
            .iter()
            .position(|arg| arg == "--member-build-grant")
            .unwrap();
        assert_eq!(argv[at + 1], OsString::from("/s/build.cbor"));
        assert!(argv.iter().any(|arg| arg == "--member-caveats"));
    }

    /// Only a reviewer's member is offered `submit_verdict`: a coder never
    /// gets the flag that turns it on.
    #[test]
    fn only_a_reviewer_member_is_offered_the_verdict_tool() {
        let route = BackendOverride::default();
        let flagged = |role| {
            let files = files();
            let argv = member_argv(
                Path::new("/wt"),
                &files,
                &route,
                None,
                false,
                offers_verdict(role),
            );
            std::mem::forget(files);
            argv.iter().any(|a| a == "--member-verdict")
        };
        assert!(flagged("reviewer"));
        assert!(!flagged("coder"));
    }

    /// #3384: a role's tool list rides to the member as `--member-tools`; a
    /// role without one passes nothing, so its member sees the session's set.
    #[test]
    fn a_role_that_lists_tools_hands_them_to_its_member() {
        let route = BackendOverride::default();
        let argv = |tools: Option<&[String]>| -> Vec<String> {
            let files = files();
            let argv = member_argv(Path::new("/wt"), &files, &route, tools, false, false);
            std::mem::forget(files);
            argv.into_iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect()
        };
        let listed = ["read_file".to_string(), "grep".to_string()];
        let with = argv(Some(&listed));
        let at = with.iter().position(|a| a == "--member-tools").unwrap();
        assert_eq!(with[at + 1], "read_file,grep");
        assert!(!argv(None).iter().any(|a| a == "--member-tools"));
    }

    /// A member resolves the config this session did, from the environment
    /// it inherits: `--config FILE` would make it read FILE alone, without
    /// the operator's drop-ins the session merged.
    #[test]
    fn global_flags_precede_the_subcommand_and_name_no_config() {
        let argv = argv(Some("small-model"));
        let headless = argv.iter().position(|a| a == "headless").unwrap();
        assert_eq!(argv[..headless], ["--backend-model", "small-model"]);
        assert!(!argv.iter().any(|a| a == "--config"));
    }

    /// What a member is told before its subcommand: a seat's own backend
    /// and model as #3469 says them, or else the session's route in full,
    /// with its key named by the variable it is read from.
    #[test]
    fn a_member_is_told_its_route_before_the_subcommand() {
        let told = |route: &BackendOverride| {
            let argv = argv_of(route);
            let headless = argv.iter().position(|a| a == "headless").unwrap();
            argv[..headless].to_vec()
        };
        let session = BackendOverride {
            endpoint: Some("http://router:8080".into()),
            model: Some("adopted".into()),
            kind: Some(newt_core::config::BackendKind::Ollama),
            api: Some(newt_core::config::OpenAiApi::ChatCompletions),
            ..BackendOverride::default()
        };
        let own = BackendOverride {
            name: Some("hosted".into()),
            model: Some("big".into()),
            ..BackendOverride::default()
        };
        assert_eq!(
            told(&own),
            ["--backend-name", "hosted", "--backend-model", "big"]
        );
        assert_eq!(
            told(&session),
            [
                "--backend-endpoint",
                "http://router:8080",
                "--backend-model",
                "adopted",
                "--backend-kind",
                "ollama",
                "--backend-api",
                "chat_completions"
            ]
        );
        let keyed = BackendOverride {
            name: Some("hosted".into()),
            api_key_env: Some("HOSTED_KEY".into()),
            ..session
        };
        assert!(told(&keyed).ends_with(&["--backend-api-key-env".into(), "HOSTED_KEY".into()]));
    }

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

    /// A member process that exits when its lifeline closes, when it is
    /// killed, or never.
    #[derive(Default)]
    struct FakeProcess {
        /// It has already exited by itself.
        gone: bool,
        /// It exits when its lifeline closes.
        obeys: bool,
        released: bool,
        killed: bool,
    }

    impl MemberProcess for FakeProcess {
        async fn exited(&mut self) {
            if !(self.gone || self.killed || (self.released && self.obeys)) {
                std::future::pending::<()>().await;
            }
        }
        fn release(&mut self) {
            self.released = true;
        }
        fn kill(&mut self) {
            assert!(
                self.released,
                "a member is asked to end before it is killed"
            );
            self.killed = true;
        }
    }

    fn a_member() -> (std::sync::Arc<newt_core::agentic::roster::Roster>, Member) {
        let roster =
            newt_core::agentic::roster::Roster::new(std::sync::Arc::new(|| Duration::ZERO));
        let member = roster.start("coder", None, "a step");
        (roster, member)
    }

    const DEADLINE: Duration = Duration::from_secs(60);

    /// The deadline holds a member whose stderr has already closed, and
    /// ending one is a request before it is a kill.
    #[tokio::test(start_paused = true)]
    async fn a_member_past_its_deadline_is_asked_to_end_and_killed_only_if_it_stays() {
        for obeys in [true, false] {
            let (_roster, mut member) = a_member();
            let mut process = FakeProcess {
                obeys,
                ..FakeProcess::default()
            };
            let started = tokio::time::Instant::now();

            let (why, _) = supervise(tokio::io::empty(), &mut process, &mut member, DEADLINE).await;

            assert_eq!(why, Some("ended by the host at its deadline"));
            assert!(process.released);
            assert_eq!(process.killed, !obeys);
            let grace = if obeys { Duration::ZERO } else { GRACE };
            assert_eq!(started.elapsed(), DEADLINE + grace);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_stop_ends_a_member_the_same_way_and_at_once() {
        let (roster, mut member) = a_member();
        let mut process = FakeProcess {
            obeys: true,
            ..FakeProcess::default()
        };
        roster.stop(member.id());
        let started = tokio::time::Instant::now();

        let (why, _) = supervise(tokio::io::empty(), &mut process, &mut member, DEADLINE).await;

        assert_eq!(why, Some("stopped by the operator"));
        assert!(process.released && !process.killed);
        assert_eq!(started.elapsed(), Duration::ZERO);
    }

    /// A member that has exited is done, even while something it started
    /// still holds its stderr open, and what it wrote before is still read.
    #[tokio::test(start_paused = true)]
    async fn a_member_that_exited_is_not_held_by_whatever_still_holds_its_stderr() {
        use tokio::io::AsyncWriteExt;
        let (roster, mut member) = a_member();
        let (mut held_open, stderr) = tokio::io::duplex(1024);
        held_open
            .write_all(
                b"\xff\xfe not utf-8\nnewt-activity: read_file src/lib.rs\nerror: backend refused\n",
            )
            .await
            .unwrap();
        let mut process = FakeProcess {
            gone: true,
            ..FakeProcess::default()
        };
        let started = tokio::time::Instant::now();

        let (why, heard) =
            supervise(BufReader::new(stderr), &mut process, &mut member, DEADLINE).await;

        assert_eq!(why, None);
        assert!(
            started.elapsed() <= LAST_WORDS,
            "not the deadline: {:?}",
            started.elapsed()
        );
        assert_eq!(heard.tail, ["error: backend refused"]);
        assert_eq!(heard.calls, 1);
        assert_eq!(roster.rows()[0].activity, "read_file src/lib.rs (call 1)");
        assert!(!process.released && !process.killed);
        flock::finish(member, why, None, &heard);
        assert_eq!(
            roster.rows()[0].outcome,
            "no exit status: error: backend refused"
        );
        drop(held_open);
    }

    #[test]
    fn a_stopped_durable_member_ends_as_stopped_not_failed() {
        let (roster, member) = a_member();
        flock::finish(
            member,
            Some("stopped by the operator"),
            None,
            &Heard::default(),
        );
        let row = &roster.rows()[0];
        assert_eq!(row.outcome, "stopped");
        assert_eq!(row.state, newt_core::agentic::roster::MemberState::Stopped);
    }

    #[cfg(unix)]
    #[test]
    fn a_durable_member_that_exits_by_itself_reports_its_exit_status() {
        use std::os::unix::process::ExitStatusExt;
        let (roster, member) = a_member();
        let status = std::process::ExitStatus::from_raw(9);
        flock::finish(member, None, Some(status), &Heard::default());
        assert!(
            roster.rows()[0].outcome.contains("signal: 9"),
            "{}",
            roster.rows()[0].outcome
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_durable_member_killed_after_an_old_warning_names_the_kill_not_the_warning() {
        use std::os::unix::process::ExitStatusExt;
        let (roster, member) = a_member();
        let heard = Heard {
            tail: vec!["warning: deprecated flag".to_string()],
            ..Heard::default()
        };
        flock::finish(
            member,
            None,
            Some(std::process::ExitStatus::from_raw(9)),
            &heard,
        );
        let outcome = &roster.rows()[0].outcome;
        assert!(!outcome.contains("warning"), "{outcome}");
        assert!(outcome.contains("signal: 9"), "{outcome}");
    }

    #[cfg(unix)]
    #[test]
    fn a_durable_members_failure_line_is_bounded() {
        use std::os::unix::process::ExitStatusExt;
        let (roster, member) = a_member();
        let heard = Heard {
            tail: vec!["e".repeat(20_000)],
            ..Heard::default()
        };
        flock::finish(
            member,
            None,
            Some(std::process::ExitStatus::from_raw(1 << 8)),
            &heard,
        );
        assert!(
            roster.rows()[0].outcome.chars().count() <= 300,
            "outcome is {} chars",
            roster.rows()[0].outcome.chars().count()
        );
        for event in roster.drain_events() {
            assert!(
                event.line(roster.now()).chars().count() <= 400,
                "event line too long: {}",
                event.line(roster.now())
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_durable_members_exit_line_is_redacted_and_falls_back_when_silent() {
        use std::os::unix::process::ExitStatusExt;
        // Exit 1 with a diagnostic line: the endpoint is redacted.
        let (roster, member) = a_member();
        let heard = Heard {
            tail: vec!["error: http://10.0.0.1:8080/v1 refused".to_string()],
            ..Heard::default()
        };
        flock::finish(
            member,
            None,
            Some(std::process::ExitStatus::from_raw(1 << 8)),
            &heard,
        );
        assert_eq!(
            roster.rows()[0].outcome,
            "exit status: 1: error: [endpoint omitted] refused"
        );

        // No status, nothing heard: a plain fallback.
        let (roster, member) = a_member();
        flock::finish(member, None, None, &Heard::default());
        assert_eq!(
            roster.rows()[0].outcome,
            "no exit status: the process exited"
        );

        // No status, only blank lines: the same fallback.
        let (roster, member) = a_member();
        let heard = Heard {
            tail: vec!["  ".to_string()],
            ..Heard::default()
        };
        flock::finish(member, None, None, &heard);
        assert_eq!(
            roster.rows()[0].outcome,
            "no exit status: the process exited"
        );
    }

    /// Between tool calls a member reports what it is doing. The report moves
    /// its row and what the view shows arriving; it is neither a tool call
    /// nor one of the lines kept to explain a member that died. Every line
    /// counts as the member heard from.
    #[tokio::test(start_paused = true)]
    async fn what_a_member_reports_between_tool_calls_moves_its_row_and_nothing_else() {
        use newt_core::agentic::shepherd::MemberPhase;
        use tokio::io::AsyncWriteExt;
        let (roster, mut member) = a_member();
        let report = |phase, crawl: &str| {
            MemberProgress {
                phase,
                chars: 42,
                crawl: crawl.to_string(),
            }
            .line()
        };
        let (mut stderr, read) = tokio::io::duplex(4096);
        let written = format!(
            "newt-activity: run_command\n{}\nwarning: a line of its own\n{}\n",
            report(MemberPhase::Output, "Compiling newt-core"),
            report(MemberPhase::Writing, "I will now move"),
        );
        stderr.write_all(written.as_bytes()).await.unwrap();
        drop(stderr);
        let mut process = FakeProcess {
            gone: true,
            ..FakeProcess::default()
        };

        let (_, heard) = supervise(BufReader::new(read), &mut process, &mut member, DEADLINE).await;

        assert_eq!(heard.tail, ["warning: a line of its own"]);
        let row = &roster.rows()[0];
        assert_eq!(row.activity, "the model is writing");
        assert_eq!(row.chars, 42);
        assert_eq!(row.beats(), 4);
        assert_eq!(roster.log(member.id()), ["run_command (call 1)"]);
        assert_eq!(
            roster.crawl(member.id()),
            Some((
                "the model's reply, as it arrives".to_string(),
                vec!["I will now move".to_string()]
            ))
        );
    }

    /// The acceptance command's request is the build lane's: one that takes
    /// the operator's toolchains (only that lane's requests do), writes
    /// nothing outside the worktree it runs in, and has no network.
    #[test]
    fn an_acceptance_command_runs_on_the_build_lane_and_writes_only_its_worktree() {
        let worktree = std::env::temp_dir().join("newt-shepherd-check-request");
        let request = check_request(&worktree, "cargo test").unwrap();
        let caveats = request.caveats();
        assert_eq!(caveats.net, Scope::none());
        let Scope::Only(writes) = &caveats.fs_write else {
            panic!("a bounded write scope");
        };
        // Where the lane itself looks: the variable, else `~/.cargo`.
        let cargo_home = std::env::var_os("CARGO_HOME")
            .map(std::path::PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| Path::new(&home).join(".cargo")))
            .or_else(|| {
                std::env::var_os("USERPROFILE").map(|home| Path::new(&home).join(".cargo"))
            });
        assert!(cargo_home.is_some(), "a Cargo home to check against");
        for root in writes {
            let root = Path::new(root);
            assert!(
                !cargo_home
                    .as_deref()
                    .is_some_and(|home| home.starts_with(root)),
                "the Cargo home is not a write root: {root:?}"
            );
            assert!(
                !Path::new(env!("CARGO_MANIFEST_DIR")).starts_with(root),
                "nor is anything above this checkout: {root:?}"
            );
        }
        assert!(
            writes.iter().any(|root| Path::new(root) == worktree),
            "{writes:?}"
        );
    }

    /// Codex review of #3487: the paths a change touches come from git, so
    /// a rename shows both paths and no diff setting hides one: not
    /// `diff.noprefix`, not a quoted name, not a binary file.
    #[test]
    fn a_changes_paths_come_from_git_whatever_the_diff_settings() {
        let repo = tempfile::tempdir().unwrap();
        let git = |dir: &Path, args: &[&str]| crate::flock_workspace::git(dir, args).unwrap();
        for args in [
            vec!["init", "-q"],
            vec!["config", "user.email", "t@t"],
            vec!["config", "user.name", "t"],
            vec!["config", "diff.noprefix", "true"],
            vec!["config", "diff.renames", "true"],
        ] {
            git(repo.path(), &args);
        }
        std::fs::create_dir_all(repo.path().join("tests")).unwrap();
        std::fs::write(
            repo.path().join("tests/feature_test.rs"),
            "#[test]\nfn t() {}\n",
        )
        .unwrap();
        std::fs::write(repo.path().join("tests/é b.bin"), [0u8, 1, 2]).unwrap();
        git(repo.path(), &["add", "-A"]);
        git(repo.path(), &["commit", "-qm", "init"]);
        let step = WorktreeWorkspace::create(repo.path(), "t1", "HEAD").unwrap();
        std::fs::create_dir_all(step.path().join("fixtures")).unwrap();
        std::fs::rename(
            step.path().join("tests/feature_test.rs"),
            step.path().join("fixtures/feature.rs"),
        )
        .unwrap();
        std::fs::write(step.path().join("tests/é b.bin"), [3u8, 4]).unwrap();
        // A leading space belongs to the name: ` tests` is not `tests`.
        // Windows does not keep such a name, so it is checked elsewhere.
        let spaced = cfg!(unix);
        if spaced {
            std::fs::create_dir_all(step.path().join(" tests")).unwrap();
            std::fs::write(step.path().join(" tests/code.rs"), "fn f() {}\n").unwrap();
        }
        step.snapshot().unwrap();
        let mut paths = step.changed_paths().unwrap();
        paths.sort();
        let mut want = vec![
            "fixtures/feature.rs",
            "tests/feature_test.rs",
            "tests/é b.bin",
        ];
        if spaced {
            want.insert(0, " tests/code.rs");
        }
        assert_eq!(paths, want);
    }

    /// Real git and a real directory: whether a file reaches a change is
    /// git's ignore resolution. It grounds what the mocked round takes for
    /// granted, that a command which only builds leaves the change as it was.
    #[test]
    fn what_a_command_builds_into_the_lanes_target_is_not_part_of_the_change() {
        let repo = tempfile::tempdir().unwrap();
        let git = |dir: &Path, args: &[&str]| crate::flock_workspace::git(dir, args).unwrap();
        for args in [
            vec!["init", "-q"],
            vec!["config", "user.email", "t@t"],
            vec!["config", "user.name", "t"],
        ] {
            git(repo.path(), &args);
        }
        // No ignore rule for `target/` anywhere in this repository.
        std::fs::write(repo.path().join("lib.rs"), "pub fn f() {}\n").unwrap();
        git(repo.path(), &["add", "-A"]);
        git(repo.path(), &["commit", "-qm", "init"]);
        let step = WorktreeWorkspace::create(repo.path(), "t1", "HEAD").unwrap();
        ignore_build_target(step.path()).unwrap();
        std::fs::write(step.path().join("lib.rs"), "pub fn g() {}\n").unwrap();
        let (before, _) = step.snapshot().unwrap();

        let built = step.path().join("target/debug");
        std::fs::create_dir_all(&built).unwrap();
        std::fs::write(built.join("libdemo.rlib"), "an artifact").unwrap();

        let (after, diff) = step.snapshot().unwrap();
        assert_eq!(after, before);
        assert!(!diff.contains("target"), "{diff}");
        // Asked again, it leaves what is there as it is.
        ignore_build_target(step.path()).unwrap();
        assert_eq!(
            std::fs::read_to_string(step.path().join("target/.gitignore")).unwrap(),
            "*\n"
        );
    }

    #[test]
    fn a_finished_member_is_reported_as_it_recorded_itself() {
        let recorded = MemberEnd {
            model: "m".into(),
            end: Some(TurnEndReason::Completed),
            reply: "Looks right.".into(),
            verdict_calls: Some(newt_core::agentic::shepherd::verdict_call::Record {
                submitted: vec![
                    newt_core::agentic::shepherd::verdict_call::Submitted::Verdict {
                        verdict: newt_core::agentic::shepherd::VerdictKind::Complete,
                        reason: "done".to_string(),
                    },
                ],
            }),
            ..MemberEnd::default()
        };
        let end = member_end(
            Some(recorded.clone()),
            None,
            "exit status: 0",
            &Heard::default(),
        );
        assert_eq!(end, recorded);
    }

    #[test]
    fn a_member_the_host_ended_is_never_reported_as_finished() {
        for why in [
            "stopped by the operator",
            "ended by the host at its deadline",
        ] {
            let end = member_end(None, Some(why), "signal: 9", &Heard::default());
            assert_eq!(end.error.as_deref(), Some(why));
            assert_eq!(end.end, None);
            // Nor as a seat that could not start: the host's reason is no refusal.
            assert!(!end.never_started(), "{why}");
        }
        // Even if it wrote an end record in the same instant.
        let raced = MemberEnd {
            end: Some(TurnEndReason::Completed),
            ..MemberEnd::default()
        };
        let end = member_end(
            Some(raced),
            Some("stopped by the operator"),
            "signal: 9",
            &Heard::default(),
        );
        assert!(end.error.is_some());
    }

    #[test]
    fn a_member_that_died_names_its_status_and_last_words() {
        let heard = Heard {
            calls: 0,
            tail: vec!["error: backend refused".to_string()],
        };
        let end = member_end(None, None, "exit status: 1", &heard);
        assert!(!end.never_started());
        let error = end.error.unwrap();
        assert!(error.contains("exit status: 1"), "{error}");
        assert!(error.contains("backend refused"), "{error}");
        // #3370: last lines that carry a refusal mean the seat could not start,
        // unless the member had called a tool.
        let refused = Heard {
            calls: 0,
            tail: vec!["error: inference endpoint 404 Not Found: no such model".to_string()],
        };
        assert!(member_end(None, None, "exit status: 1", &refused).never_started());
        let busy = Heard {
            calls: 2,
            ..refused
        };
        let end = member_end(None, None, "exit status: 1", &busy);
        assert_eq!(end.tool_calls, 2);
        assert!(!end.never_started());
    }

    /// #3833: every model that contributed to an accepted step needs the
    /// member qualifier. A custom address must keep the full harness name.
    #[test]
    fn flock_landings_identify_the_member_context_for_each_contributor() {
        let mut identity = newt_core::AgentIdentity::default();
        let models = [
            "first".to_string(),
            "second".to_string(),
            "first".to_string(),
        ];
        let message = landing_message("Apply step", &models, &identity);
        for model in ["first", "second"] {
            assert_eq!(
                message
                    .matches(&format!("Co-authored-by: {model} (flock v"))
                    .count(),
                1,
                "{message}"
            );
        }
        identity.email = "member@example.org".into();
        let custom = landing_message("Apply step", &models, &identity);
        assert_eq!(custom.matches("(newt-agent flock v").count(), 2, "{custom}");
        assert_eq!(custom.matches("<member@example.org>").count(), 2);
    }

    #[test]
    fn a_landed_step_credits_each_model_once_through_the_shared_finalizer() {
        let identity = newt_core::AgentIdentity::default();
        let message = landing_message(
            "Extract cap_exit.rs",
            &["model-a".to_string(), "model-b".to_string()],
            &identity,
        );
        assert!(message.starts_with("Extract cap_exit.rs\n"));
        assert_eq!(message.matches("Co-authored-by: model-a ").count(), 1);
        assert_eq!(message.matches("Co-authored-by: model-b ").count(), 1);
        assert_eq!(landing_message("subject", &[], &identity), "subject");
    }

    /// #3370, review: the earlier task worktree is where the session works
    /// after a run, so a later run removes it only when git agrees. Real
    /// repository, like the Git worktree tests.
    #[test]
    fn a_later_run_replaces_a_clean_worktree_but_keeps_one_with_changes() {
        let repo = tempfile::tempdir().unwrap();
        // As `WorktreeHost::new` makes it. Unsimplified, this test failed on
        // Windows from the day it merged: `git worktree add --detach
        // \\?\C:\...` ends "fatal: could not create leading directories".
        let dir = dunce::simplified(&repo.path().canonicalize().unwrap()).to_path_buf();
        for args in [
            vec!["init", "-q"],
            vec!["config", "user.email", "t@t"],
            vec!["config", "user.name", "t"],
            vec!["config", "core.autocrlf", "false"],
        ] {
            crate::flock_workspace::git(&dir, &args).unwrap();
        }
        std::fs::write(dir.join("a.txt"), "a\n").unwrap();
        crate::flock_workspace::git(&dir, &["add", "-A"]).unwrap();
        crate::flock_workspace::git(&dir, &["commit", "-qm", "init"]).unwrap();
        let host = WorktreeHost {
            dir: dir.clone(),
            newt: PathBuf::new(),
            deadline: DEFAULT_DEADLINE,
            default_check: None,
            open: Mutex::default(),
            task: Mutex::default(),
            checks: Mutex::default(),
            runtime: None,
        };

        let (first, kept) = host.task_worktree("HEAD", None).unwrap();
        assert_eq!(kept, None);
        // Clean: replaced, and gone.
        let (second, kept) = host.task_worktree("HEAD", None).unwrap();
        assert_eq!(kept, None);
        assert!(!Path::new(&first).exists(), "a clean one is removed");

        // Work in it: the next run leaves it where it is and says so.
        std::fs::write(Path::new(&second).join("fix.txt"), "uncommitted\n").unwrap();
        let (third, kept) = host.task_worktree("HEAD", None).unwrap();
        assert_eq!(kept.as_deref(), Some(second.as_str()));
        assert!(Path::new(&second).join("fix.txt").is_file());
        assert!(Path::new(&third).is_dir());
        assert_ne!(second, third);
    }

    /// #3569: a member that never recorded an exit status — the guard
    /// expired or the runtime was dropped — is killed with its whole process
    /// group when `Spawned` drops, so the tool processes it started cannot
    /// outlive it. Real process: the drop must reach a `sleep` the member
    /// left in its own group.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "real processes; weekly and release, single-threaded"]
    fn dropping_a_spawned_member_kills_its_whole_group() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let dir = tempfile::tempdir().unwrap();
        let pidfile = dir.path().join("pidfile");
        // The `sleep` outlasts the hang guard below, so it cannot end on its
        // own and pass the test without the group kill.
        let sleep = 2 * newt_core::test_guard::HANG_GUARD.as_secs();
        let child = tokio::process::Command::new("sh")
            .arg("-c")
            .arg(format!("sleep {sleep} & echo $! > \"$PIDFILE\"; wait"))
            .process_group(0)
            .kill_on_drop(true)
            .env("PIDFILE", &pidfile)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let spawned = Spawned {
            child,
            lifeline: None,
            status: None,
        };
        // The pidfile is the `sleep`'s pid; it shares the leader's group.
        // Event wait, not a fixed poll: the pidfile only appears once `sh`
        // has forked the `sleep`, and the hang guard bounds the wait.
        let pid = {
            let deadline = std::time::Instant::now() + newt_core::test_guard::HANG_GUARD;
            loop {
                if let Ok(text) = std::fs::read_to_string(&pidfile) {
                    if let Ok(pid) = text.trim().parse::<i32>() {
                        break pid;
                    }
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "the sleep did not write its pid within the hang guard"
                );
                std::thread::yield_now();
            }
        };
        drop(spawned);
        // The process is gone (a zombie counts) when its `/proc` status file
        // is missing or reports `State:\tZ`. `kill(pid, 0)` would still succeed
        // on a zombie, and the killed `sleep` stays a zombie until something
        // reaps it, so probing liveness that way lies.
        let alive = |pid: i32| {
            std::fs::read_to_string(format!("/proc/{pid}/status"))
                .map(|status| !status.contains("State:\tZ"))
                .unwrap_or(false)
        };
        let deadline = std::time::Instant::now() + newt_core::test_guard::HANG_GUARD;
        while alive(pid) {
            assert!(
                std::time::Instant::now() < deadline,
                "the sleep {pid} outlived the hang guard; the group kill did not reach it"
            );
            std::thread::yield_now();
        }
    }

    /// The environment a durable member is offered names its route and its
    /// destination, or clears all three: a member whose route carries no
    /// name must not inherit `NEWT_PROVIDER` from its parent.
    #[test]
    fn configure_member_sets_or_removes_route_and_destination_env() {
        let env_of = |route: &BackendOverride, destination: Option<&str>| {
            let mut command = tokio::process::Command::new("true");
            super::configure_member(&mut command, route, destination);
            let mut envs = std::collections::BTreeMap::new();
            for (key, value) in command.as_std().get_envs() {
                envs.insert(
                    key.to_string_lossy().into_owned(),
                    value.map(|v| v.to_string_lossy().into_owned()),
                );
            }
            envs
        };
        let keys = [
            "NEWT_PROVIDER",
            "NEWT_DGX_MODEL",
            newt_core::agentic::shepherd::MEMBER_DESTINATION_ENV,
        ];
        let set = env_of(
            &BackendOverride {
                name: Some("a".into()),
                model: Some("m".into()),
                ..Default::default()
            },
            Some("d"),
        );
        for (key, expected) in keys.iter().zip([
            Some("a".to_string()),
            Some("m".to_string()),
            Some("d".to_string()),
        ]) {
            assert_eq!(
                set.get(*key),
                Some(&expected),
                "{key} must carry {expected:?}"
            );
        }
        let removed = env_of(&BackendOverride::default(), None);
        for key in keys {
            assert_eq!(
                removed.get(key),
                Some(&None),
                "{key} must be removed, not inherited"
            );
        }
        // #3639: a member resolves its own temp dir; it must never inherit its
        // parent's, so the parent's value cannot widen the member's fence.
        assert_eq!(
            removed.get("NEWT_CHILD_TMPDIR"),
            Some(&None),
            "NEWT_CHILD_TMPDIR must be removed, not inherited"
        );
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 19:56 EST | Date: 2026-12-25
