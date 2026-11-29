//! `WorktreeHost` — the real [`MemberHost`] behind shepherd mode (#3370).
//!
//! One step gets one detached git worktree. One member is one `newt headless`
//! process in that worktree: a fresh context, its own backend resolution, and
//! a stop that is a kill. The host owns the deadline, computes the diff
//! itself, runs the acceptance commands in the confined build lane, and lands
//! an accepted step as a commit on a branch. This is the worker shape of
//! `hartsock/shea`, on newt's own headless entry point.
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
use newt_core::agentic::roster::Member;
use newt_core::agentic::shepherd::{CheckRun, MemberEnd, MemberHost, Seat, MEMBER_ACTIVITY_PREFIX};
use newt_core::attribution::{Attribution, CommitAttribution};
use newt_core::config::SeatModel;
use tokio::io::{AsyncBufReadExt, BufReader};

use crate::crew::{run_confined_build, worktree_id, WorktreeWorkspace};

/// How long one member may run before the host ends it.
pub const DEFAULT_DEADLINE: Duration = Duration::from_secs(45 * 60);
/// Non-activity stderr lines kept to explain a member that died.
const STDERR_TAIL: usize = 8;

pub struct WorktreeHost {
    /// The repository the plan runs against.
    dir: PathBuf,
    /// The binary a member runs: this one.
    newt: PathBuf,
    /// The session's `--config`, so a member resolves the same backends.
    config: Option<PathBuf>,
    deadline: Duration,
    default_check: Option<String>,
    open: Mutex<HashMap<String, WorktreeWorkspace>>,
}

impl WorktreeHost {
    /// # Errors
    /// When this host cannot confine a member or run an acceptance command
    /// (no kernel fence: Landlock on Linux, Seatbelt on macOS), or the
    /// running binary's own path cannot be resolved. A session with no host
    /// is never offered members, so the first is a refusal up front and not
    /// a run that spends every attempt on a lane that refuses each command.
    pub fn new(dir: PathBuf, config: Option<PathBuf>) -> anyhow::Result<Self> {
        anyhow::ensure!(
            newt_core::confined_exec::kernel_fs_fence_available(),
            "shepherd members need the confined lane, which this host cannot run \
             (it needs Landlock on Linux or Seatbelt on macOS)"
        );
        Ok(Self {
            dir,
            newt: std::env::current_exe()?,
            config,
            deadline: DEFAULT_DEADLINE,
            default_check: None,
            open: Mutex::default(),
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

        // What the session is running right now: `/backends` and `/model`
        // publish their choice through these two variables.
        let session = SeatModel::new(
            std::env::var("NEWT_PROVIDER").ok().as_deref(),
            std::env::var("NEWT_DGX_MODEL").ok().as_deref(),
        );
        let launch = Launch::of(
            &SeatModel::new(
                seat.profile.backend.as_deref(),
                seat.profile.model.as_deref(),
            ),
            &session,
        );
        if let Some(model) = &launch.model {
            member.set_model(model);
        }
        let mut command = tokio::process::Command::new(&self.newt);
        command
            .args(member_argv(
                self.config.as_deref(),
                Path::new(seat.workspace),
                &files,
                &launch,
            ))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        // The flags decide. The variables are kept in step with them so no
        // reader inside the member sees the session's model beside another
        // seat's backend.
        if let Some(backend) = &launch.backend {
            command.env("NEWT_PROVIDER", backend);
        }
        match &launch.model {
            Some(model) => command.env("NEWT_DGX_MODEL", model),
            None => command.env_remove("NEWT_DGX_MODEL"),
        };
        let mut child = command.spawn()?;
        let mut lines = BufReader::new(child.stderr.take().expect("stderr is piped")).lines();
        let mut tail: Vec<String> = Vec::new();
        let mut calls = 0u32;
        let deadline = tokio::time::sleep(self.deadline);
        tokio::pin!(deadline);
        let ended_early = loop {
            tokio::select! {
                line = lines.next_line() => match line {
                    Ok(Some(line)) => match line.strip_prefix(MEMBER_ACTIVITY_PREFIX) {
                        Some(tool) => {
                            calls += 1;
                            member.note(&format!("{tool} (call {calls})"));
                        }
                        None => {
                            if tail.len() == STDERR_TAIL {
                                tail.remove(0);
                            }
                            tail.push(line);
                        }
                    },
                    // stderr closed: the member is exiting.
                    _ => break None,
                },
                () = member.stopped() => break Some("stopped by the operator"),
                () = &mut deadline => break Some("ended by the host at its deadline"),
            }
        };
        if ended_early.is_some() {
            let _ = child.kill().await;
        }
        let status = child.wait().await?;
        let trace = std::fs::read_to_string(&files.trace).unwrap_or_default();
        Ok(member_end(
            MemberEnd::from_trace(&trace),
            ended_early,
            &status.to_string(),
            &tail,
        ))
    }
}

/// Run `plan` through shepherd members from a plain terminal: what
/// `newt plan <file> --execute --shepherd` does. Each member start and end
/// is one printed line; the run's trials are appended to the operator's
/// trial file.
pub async fn run_plan_shepherded(
    plan: &mut newt_core::plan::Plan,
    caveats: &newt_core::Caveats,
    cfg: &newt_core::Config,
    dir: PathBuf,
) -> anyhow::Result<newt_core::agentic::PlanRun> {
    use newt_core::agentic::roster::Roster;
    use newt_core::agentic::shepherd::{persist, run_members, trials_path, Roles, ShepherdRunner};
    let tui = cfg.tui.clone().unwrap_or_default();
    let host = WorktreeHost::new(dir, None)?.with_default_check(tui.shepherd_check);
    let roster = Roster::monotonic();
    let (roles, problems) = Roles::seated(cfg).map_err(anyhow::Error::msg)?;
    for problem in problems {
        eprintln!("shepherd role {problem}");
    }
    let mut runner = ShepherdRunner::new(
        std::sync::Arc::new(host),
        roles,
        std::sync::Arc::clone(&roster),
        // `--execute` is the operator's gesture, as it is for a crew.
        newt_core::agentic::Presence::Prompt,
    );
    if let Some(attempts) = tui.shepherd_attempts {
        runner = runner.with_attempts(attempts);
    }
    // The operator handed this command a plan file and asked for it to be
    // executed: the acceptance commands written in that file are theirs to
    // have run, as `--locked-verify` is. They are shown before anything runs.
    let checks: std::collections::BTreeMap<String, String> = plan
        .subtasks
        .iter()
        .filter_map(|subtask| Some((subtask.id.clone(), subtask.verify.clone()?)))
        .collect();
    if !checks.is_empty() {
        println!("acceptance commands this run executes, confined and without network:");
        for (step, command) in &checks {
            println!("  {step}: {command:?}");
        }
        runner = runner.with_approved_checks(checks);
    }
    // A plain terminal's interrupt is the signal itself: it reaches every
    // member process, so there is no flag to relay.
    let never = std::sync::atomic::AtomicBool::new(false);
    let run = run_members(plan, caveats, &runner, &roster, &never, &mut |said| {
        println!("  {}", said.line);
    })
    .await;
    if let Some(path) = trials_path() {
        if let Err(error) = persist(&runner.trials().0, &path) {
            eprintln!("shepherd: the run's trials were not saved: {error}");
        }
    }
    Ok(run)
}

/// The three files one member run exchanges with its host. They live in the
/// repository's self-ignored scratch, outside every worktree, so they never
/// appear in a step's diff. Removed when the run is over.
struct MemberFiles {
    brief: PathBuf,
    caveats: PathBuf,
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
            trace: dir.join(format!("{stem}.trace.jsonl")),
        })
    }
}

impl Drop for MemberFiles {
    fn drop(&mut self) {
        for path in [&self.brief, &self.caveats, &self.trace] {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// The backend and model a member process is told to use.
///
/// A member is a fresh `newt headless`, which takes its model from the
/// selected backend's own entry and does not read the session's `/model`
/// choice. So "the same model as the session" has to be said, not assumed:
/// live, a member of a session running one model asked the endpoint for the
/// backend's configured other one.
#[derive(Debug, Default, PartialEq, Eq)]
struct Launch {
    /// `--backend-name`, only when the seat names a backend of its own. The
    /// session's backend reaches the member through `NEWT_PROVIDER`.
    backend: Option<String>,
    /// `--backend-model`: the seat's model, else the session's when the seat
    /// is on the session's backend.
    model: Option<String>,
}

impl Launch {
    fn of(seat: &SeatModel, session: &SeatModel) -> Self {
        Self {
            backend: seat.backend.clone(),
            model: seat.over(session).model,
        }
    }
}

/// The argv of one member process. `--confined` is not optional: a member is
/// never the unconfined lane, whatever the session is.
fn member_argv(
    config: Option<&Path>,
    workspace: &Path,
    files: &MemberFiles,
    launch: &Launch,
) -> Vec<OsString> {
    let mut argv: Vec<OsString> = Vec::new();
    if let Some(config) = config {
        argv.extend(["--config".into(), config.into()]);
    }
    // An unknown name is a hard error in the member: it never falls back.
    if let Some(backend) = &launch.backend {
        argv.extend(["--backend-name".into(), backend.into()]);
    }
    if let Some(model) = &launch.model {
        argv.extend(["--backend-model".into(), model.into()]);
    }
    argv.extend([
        "headless".into(),
        "--confined".into(),
        "--member".into(),
        "--cwd".into(),
        workspace.into(),
        "--instruction-file".into(),
        (&files.brief).into(),
        "--member-caveats".into(),
        (&files.caveats).into(),
        "--events".into(),
        (&files.trace).into(),
    ]);
    argv
}

/// Decide a member's end from what its process left behind. A member the host
/// ended, or one that wrote no end record, did not finish: its end carries an
/// error naming why, never a guessed success.
fn member_end(
    recorded: Option<MemberEnd>,
    ended_early: Option<&str>,
    status: &str,
    stderr_tail: &[String],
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
                stderr_tail.join(" | ")
            )),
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
    let others: Vec<Attribution> = rest
        .iter()
        .map(|model| {
            Attribution::new(
                model.clone(),
                newt_core::build_info::harness_name(),
                newt_core::build_info::PACKAGE_VERSION,
                identity.email.clone(),
            )
            .with_build(newt_core::build_info::SOURCE_ID)
        })
        .collect();
    CommitAttribution::from_identity(first.clone(), identity)
        .finalize_message_with(subject, &others)
}

#[async_trait]
impl MemberHost for WorktreeHost {
    fn root(&self) -> String {
        self.dir.to_string_lossy().into_owned()
    }

    fn open(&self, base_ref: &str) -> Result<String, String> {
        let workspace =
            WorktreeWorkspace::create(&self.dir, &worktree_id(), base_ref, "true".to_string())
                .map_err(|error| error.to_string())?;
        let handle = workspace.path().to_string_lossy().into_owned();
        self.workspaces().insert(handle.clone(), workspace);
        Ok(handle)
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

    async fn check(&self, workspace: &str, command: &str) -> CheckRun {
        let (worktree, base, command) = (
            PathBuf::from(workspace),
            self.dir.clone(),
            command.to_string(),
        );
        // A build can run for minutes; keep it off the async threads.
        let run =
            tokio::task::spawn_blocking(move || run_confined_build(&worktree, &base, &command))
                .await;
        match run {
            Ok(Ok((_, exit, output))) => CheckRun { exit, output },
            Ok(Err(refusal)) => CheckRun {
                exit: None,
                output: format!("the command was refused before it ran: {refusal}"),
            },
            Err(join) => CheckRun {
                exit: None,
                output: format!("the command's runner failed: {join}"),
            },
        }
    }

    fn diff(&self, workspace: &str) -> String {
        self.workspaces()
            .get(workspace)
            .map(WorktreeWorkspace::diff)
            .unwrap_or_default()
    }

    fn land(
        &self,
        workspace: &str,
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
            .commit_to_branch(
                &format!("shepherd/{}", worktree_id()),
                &name,
                &email,
                &landing_message(subject, models, &identity),
            )
            .map_err(|error| error.to_string())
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

    fn close(&self, workspace: &str, keep: bool) {
        if let Some(workspace) = self.workspaces().remove(workspace) {
            if keep {
                // A step that did not land keeps its worktree, so its partial
                // work can be rescued. Skipping `Drop` is what keeps it.
                std::mem::forget(workspace);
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
            trace: "/s/t.jsonl".into(),
        }
    }

    fn argv(config: Option<&str>, model: Option<&str>) -> Vec<String> {
        argv_of(
            config,
            &Launch {
                backend: None,
                model: model.map(str::to_string),
            },
        )
    }

    fn argv_of(config: Option<&str>, launch: &Launch) -> Vec<String> {
        let files = files();
        let argv = member_argv(config.map(Path::new), Path::new("/wt"), &files, launch);
        // The paths are fixtures; nothing was created, so nothing is removed.
        std::mem::forget(files);
        argv.into_iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn a_member_is_always_the_confined_lane_with_its_caveats_met() {
        let argv = argv(None, None);
        assert_eq!(argv[0], "headless");
        for flag in ["--confined", "--member", "--member-caveats", "--events"] {
            assert!(argv.iter().any(|a| a == flag), "{flag} in {argv:?}");
        }
        assert!(!argv.iter().any(|a| a == "--unsafe-host-exec"));
        let cwd = argv.iter().position(|a| a == "--cwd").unwrap();
        assert_eq!(argv[cwd + 1], "/wt");
    }

    #[test]
    fn global_flags_precede_the_subcommand() {
        let argv = argv(Some("/cfg.toml"), Some("small-model"));
        let headless = argv.iter().position(|a| a == "headless").unwrap();
        assert_eq!(
            argv[..headless],
            ["--config", "/cfg.toml", "--backend-model", "small-model"]
        );
    }

    /// What a member is launched with, for every combination of what its seat
    /// names and what the session is running. The row to watch is a seat on
    /// its own backend with no model: it must not inherit the session's.
    #[test]
    fn a_seat_runs_on_its_own_backend_and_model_and_otherwise_on_the_sessions() {
        let seat = |backend, model| SeatModel::new(backend, model);
        let session = seat(Some("dgx"), Some("nemotron"));
        let launch = |own: SeatModel| Launch::of(&own, &session);
        let told = |backend: Option<&str>, model: Option<&str>| Launch {
            backend: backend.map(str::to_string),
            model: model.map(str::to_string),
        };
        // Nothing of its own: the session's backend (inherited) and model (said).
        assert_eq!(launch(seat(None, None)), told(None, Some("nemotron")));
        // Its own model on the session's backend.
        assert_eq!(launch(seat(None, Some("qwen"))), told(None, Some("qwen")));
        // Its own backend: that backend's default model, never the session's.
        assert_eq!(
            launch(seat(Some("hosted"), None)),
            told(Some("hosted"), None)
        );
        assert_eq!(
            launch(seat(Some("hosted"), Some("big"))),
            told(Some("hosted"), Some("big"))
        );
        // A session with no model override says nothing about the model.
        assert_eq!(
            Launch::of(&seat(None, None), &seat(Some("dgx"), None)),
            told(None, None)
        );

        let argv = argv_of(None, &told(Some("hosted"), Some("big")));
        let headless = argv.iter().position(|a| a == "headless").unwrap();
        assert_eq!(
            argv[..headless],
            ["--backend-name", "hosted", "--backend-model", "big"]
        );
    }

    #[test]
    fn a_finished_member_is_reported_as_it_recorded_itself() {
        let recorded = MemberEnd {
            model: "m".into(),
            end: Some(TurnEndReason::Completed),
            reply: "VERDICT: complete".into(),
            ..MemberEnd::default()
        };
        let end = member_end(Some(recorded.clone()), None, "exit status: 0", &[]);
        assert_eq!(end, recorded);
    }

    #[test]
    fn a_member_the_host_ended_is_never_reported_as_finished() {
        for why in [
            "stopped by the operator",
            "ended by the host at its deadline",
        ] {
            let end = member_end(None, Some(why), "signal: 9", &[]);
            assert_eq!(end.error.as_deref(), Some(why));
            assert_eq!(end.end, None);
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
            &[],
        );
        assert!(end.error.is_some());
    }

    #[test]
    fn a_member_that_died_names_its_status_and_last_words() {
        let tail = ["error: backend refused".to_string()];
        let end = member_end(None, None, "exit status: 1", &tail);
        let error = end.error.unwrap();
        assert!(error.contains("exit status: 1"), "{error}");
        assert!(error.contains("backend refused"), "{error}");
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
}
