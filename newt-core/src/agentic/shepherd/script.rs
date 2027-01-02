//! The shepherd's step workflow as a script (#3409): the host starts the
//! bundled `implement.py` as a confined child and answers its requests, one
//! JSON object per line. The script keeps the attempt loop; the host keeps
//! briefs, authority, gates, the trial record and what the planner is told.

/// Selects the runner: `script` runs the workflow script; unset, empty or
/// `rust` runs [`ShepherdRunner::round`](super::ShepherdRunner).
pub const RUNNER_ENV: &str = "NEWT_SHEPHERD_RUNNER";

/// The workflow script the host runs.
pub(super) const IMPLEMENT: &str = include_str!("implement.py");

/// Whether a [`RUNNER_ENV`] value names the script runner. Any value but
/// these is refused rather than read as off.
pub(super) fn runner_named(value: &str) -> Result<bool, String> {
    match value {
        "" | "rust" => Ok(false),
        "script" => Ok(true),
        other => Err(format!(
            "{RUNNER_ENV}={other:?} is not a shepherd runner: use `script`, or unset it"
        )),
    }
}

use serde_json::{json, Value};

use super::{
    copied, end_label, findings_of, mechanical, member_run, Caveats, Change, Check, Landed,
    MemberEnd, MemberRun, Setup, ShepherdRunner, Step, Verdict, VerdictKind, ASK_VERDICT,
    RETURN_CAP,
};

/// Everything the host holds for the step the script works on. The script
/// names its workspace and its attempt; every change, check result, member
/// end and brief it is answered from is the host's own.
pub(super) struct Round<'s> {
    step: &'s Step<'s>,
    session: &'s Caveats,
    investigation: bool,
    opened: Option<(String, Setup)>,
    attempt: u32,
    brief: String,
    moved_to: Option<String>,
    members: Vec<MemberRun>,
    checks: Vec<Check>,
    excerpts: Vec<(usize, String)>,
    change: Change,
    copies: Vec<copied::Copied>,
    findings: Option<String>,
    review_brief: Option<String>,
    /// 1 once the gates before the commands passed, 2 once those after did.
    gated: u8,
    /// What the reviewer of the change the host last returned decided.
    review: Option<Verdict>,
    /// The reviewer was asked again for its verdict on this attempt.
    asked_again: bool,
    /// What the first review wrote when it made no `submit_verdict` call.
    first_review: Option<String>,
    landed: Option<Landed>,
}

impl<'s> Round<'s> {
    fn approved(&self) -> bool {
        self.review
            .as_ref()
            .is_some_and(|verdict| verdict.kind == VerdictKind::Complete)
    }

    pub(super) fn new(step: &'s Step<'s>, session: &'s Caveats, investigation: bool) -> Self {
        Self {
            step,
            session,
            investigation,
            opened: None,
            attempt: 0,
            brief: String::new(),
            moved_to: None,
            members: Vec::new(),
            checks: Vec::new(),
            excerpts: Vec::new(),
            change: Change::default(),
            copies: Vec::new(),
            findings: None,
            review_brief: None,
            gated: 0,
            review: None,
            asked_again: false,
            first_review: None,
            landed: None,
        }
    }
}

/// What the host does with one request: answer it, or end the step.
pub(super) enum Served {
    Reply(Value),
    Ended(Result<String, String>),
}

impl ShepherdRunner {
    /// One step, run by the workflow script.
    pub(super) async fn scripted(
        &self,
        step: &Step<'_>,
        session: &Caveats,
    ) -> Result<String, String> {
        if let Some(refused) = self.refused(step) {
            return Err(refused);
        }
        let mut round = Round::new(step, session, self.investigation(step, session));
        let mut child = match Child::spawn(IMPLEMENT) {
            Ok(child) => child,
            Err(why) => return Err(self.script_failed(&round, &why)),
        };
        let start = json!({
            "base": step.base,
            "attempts": self.attempts,
            "investigation": round.investigation,
        });
        if let Err(why) = child.send(&start).await {
            return Err(self.script_failed(&round, &why));
        }
        loop {
            let Some(line) = child.line().await else {
                let stderr = child.stderr().await;
                let why = format!(
                    "the workflow script ended before the step did{}",
                    if stderr.trim().is_empty() {
                        String::new()
                    } else {
                        format!(":\n{}", stderr.trim())
                    }
                );
                return Err(self.script_failed(&round, &why));
            };
            let served = match serde_json::from_str::<Value>(&line) {
                Ok(request) => self.serve(&mut round, &request).await,
                Err(error) => Served::Ended(Err(self.script_failed(
                    &round,
                    &format!("the workflow script sent a line that is not JSON: {error}"),
                ))),
            };
            match served {
                Served::Reply(reply) => {
                    if let Err(why) = child.send(&reply).await {
                        return Err(self.script_failed(&round, &why));
                    }
                }
                Served::Ended(ended) => return ended,
            }
        }
    }

    /// A script that broke off or broke the protocol stops its step, and its
    /// workspace is kept.
    pub(super) fn script_failed(&self, round: &Round<'_>, why: &str) -> String {
        if let Some((workspace, _)) = &round.opened {
            // An attempt the script broke off is still journaled, from what
            // the host holds: its checks, and its reviewer's word if any.
            if round.attempt > 0 {
                let said = round.review.as_ref().map_or(String::new(), |review| {
                    format!("\nThe reviewer said {:?}: {}", review.kind, review.reasons)
                });
                let blocked = Verdict::new(VerdictKind::Blocked, format!("{why}{said}"));
                if let Ok((Some(Err(last)), _)) = self.journal_attempt(round, workspace, blocked) {
                    return last;
                }
            }
            self.host.close(workspace, true);
        }
        let why = super::clip(why, super::REASONS_CAP);
        self.stop_step(round.step.id, &why);
        format!(
            "step: {}\n{why}",
            super::clip(&super::subject_of(round.step.task), 160)
        )
    }

    fn fail(&self, round: &Round<'_>, why: String) -> Served {
        Served::Ended(Err(self.script_failed(round, &why)))
    }

    pub(super) async fn serve(&self, round: &mut Round<'_>, request: &Value) -> Served {
        let text = |key: &str| request.get(key).and_then(Value::as_str);
        let op = text("op").unwrap_or_default();
        if op == "open" {
            if round.opened.is_some() || text("base") != Some(round.step.base) {
                return self.fail(
                    round,
                    "the workflow script opened a second or a different base".into(),
                );
            }
            let (workspace, setup) =
                match self.open_step(round.step, round.session, round.investigation) {
                    Ok(opened) => opened,
                    Err(error) => return Served::Ended(Err(error)),
                };
            let reply = json!({"ws": workspace, "commands": setup.commands});
            round.opened = Some((workspace, setup));
            return Served::Reply(reply);
        }
        let Some((workspace, _)) = round
            .opened
            .as_ref()
            .filter(|(ws, _)| text("ws") == Some(ws))
        else {
            return self.fail(
                round,
                format!("the workflow script asked `{op}` of a workspace it has not opened"),
            );
        };
        let workspace = workspace.clone();
        let step = round.step;
        match (op, text("role")) {
            ("move", None) | ("run", Some("coder")) => {
                let Some(attempt) = request.get("attempt").and_then(Value::as_u64) else {
                    return self.fail(
                        round,
                        format!("the workflow script asked `{op}` without an attempt"),
                    );
                };
                if let Err(ended) = self.begin(round, &workspace, attempt, text("carry")) {
                    return ended;
                }
                if !round.members.is_empty() {
                    return self.fail(
                        round,
                        "the workflow script started a second member in one attempt".into(),
                    );
                }
                if op == "move" {
                    return self.mover(round, &workspace);
                }
                let (_, setup) = round.opened.as_ref().expect("opened above");
                let subject = super::subject_of(step.task);
                let (coder, stopped) = self
                    .run_coder(step, setup, &round.brief, &workspace, &subject)
                    .await;
                round.members.push(member_run("coder", &coder, stopped));
                round.findings = round.investigation.then(|| findings_of(&coder));
                let profile = self.coder_for(step.id);
                let seat = crate::config::SeatModel::new(
                    profile.backend.as_deref(),
                    profile.model.as_deref(),
                );
                Served::Reply(json!({
                    "error": coder.error,
                    "never_started": coder.never_started(),
                    "seat": seat.to_string(),
                    "end": end_label(coder.end),
                    "findings": round.findings,
                    "stopped": stopped,
                }))
            }
            ("run", Some("reviewer")) => {
                let again = request.get("again") == Some(&Value::Bool(true));
                let reviewed = round.members.iter().any(|member| member.role == "reviewer");
                if round.gated != 2
                    || reviewed != again
                    || round.asked_again
                    || again != round.first_review.is_some()
                {
                    return self.fail(
                        round,
                        "the workflow script asked for a reviewer before the gates passed, or again"
                            .into(),
                    );
                }
                let brief = round.review_brief.get_or_insert_with(|| {
                    Self::review_brief(
                        step,
                        round.findings.as_deref(),
                        &round.checks,
                        &round.excerpts,
                        &round.change,
                        &round.copies,
                        &round.members,
                    )
                });
                if again {
                    brief.push_str(ASK_VERDICT);
                    round.asked_again = true;
                }
                let brief = brief.clone();
                let (reviewer, problem) = self
                    .review(
                        step,
                        &workspace,
                        round.session,
                        &brief,
                        &round.change,
                        &mut round.members,
                    )
                    .await;
                // The host decides, as judge does: `None` asks once more.
                let decided = problem.or_else(|| {
                    Self::reviewed(
                        round.investigation,
                        round.first_review.as_deref(),
                        &reviewer,
                    )
                });
                if decided.is_none() {
                    round.first_review = Some(reviewer.reply.trim().to_string());
                }
                round.review = Some(decided.clone().unwrap_or_else(|| reviewer.verdict()));
                Served::Reply(json!({ "verdict": decided }))
            }
            ("change", None) => {
                if !round.checks.is_empty() {
                    return self.fail(
                        round,
                        "the workflow script read the change again after its checks ran".into(),
                    );
                }
                if request.get("format") == Some(&Value::Bool(true)) {
                    let (_, setup) = round.opened.as_ref().expect("opened above");
                    self.format(step, &workspace, setup).await;
                }
                (round.gated, round.review, round.first_review) = (0, None, None);
                Served::Reply(match self.host.change(&workspace) {
                    Ok(change) => {
                        let reply = json!({"tree": change.tree, "diff": change.diff, "paths": change.paths});
                        round.change = change;
                        reply
                    }
                    Err(error) => json!({"error": error}),
                })
            }
            ("gates", None) if request.get("after") != Some(&Value::Bool(true)) => {
                let (_, setup) = round.opened.as_ref().expect("opened above");
                let (problem, copies) = self.gates_before(step, &workspace, &round.change, setup);
                round.copies = copies;
                round.gated = u8::from(problem.is_none());
                Served::Reply(json!({"problem": problem}))
            }
            ("gates", None) => {
                let (_, setup) = round.opened.as_ref().expect("opened above");
                if round.gated != 1 || round.checks.len() != setup.commands.len() {
                    return self.fail(
                        round,
                        "the workflow script asked for the gates before every check ran".into(),
                    );
                }
                let unchanged = || {
                    self.host
                        .change(&workspace)
                        .is_ok_and(|now| now == round.change)
                };
                let nothing = !round.investigation && round.change.diff.trim().is_empty();
                let problem =
                    self.gates_after(step, &round.checks, &round.excerpts, unchanged, nothing);
                round.gated = if problem.is_none() { 2 } else { 0 };
                Served::Reply(json!({"problem": problem}))
            }
            ("check", None) => {
                let (_, setup) = round.opened.as_ref().expect("opened above");
                let next = setup.commands.get(round.checks.len());
                if round.gated != 1 || next.is_none() || text("command") != next.map(String::as_str)
                {
                    return self.fail(
                        round,
                        "the workflow script asked for a command that is not the step's next check"
                            .into(),
                    );
                }
                let command = next.cloned().unwrap_or_default();
                let run = self
                    .run_check(&workspace, &command, &mut round.checks, &mut round.excerpts)
                    .await;
                Served::Reply(
                    json!({"exit": run.exit, "output": super::check_excerpt(&run.output)}),
                )
            }
            // Terminal: the landing is journaled with the commit, so a script
            // that dies after it cannot leave a branch the record lacks.
            ("land", None) => {
                let (Some(verdict), true) = (
                    round.review.clone().filter(|_| round.approved()),
                    text("tree") == Some(round.change.tree.as_str()),
                ) else {
                    return self.fail(
                        round,
                        "the workflow script asked to land a tree the reviewer did not approve"
                            .into(),
                    );
                };
                let trial = self.trial(
                    step,
                    round.attempt,
                    &round.brief,
                    &round.change,
                    round.checks.clone(),
                    round.members.clone(),
                    None,
                    Verdict::new(VerdictKind::Complete, ""),
                );
                let verdict = match self.land(step, &workspace, round.moved_to.as_deref(), &trial) {
                    Ok(landed) => {
                        round.landed = Some(landed);
                        verdict
                    }
                    Err(error) => Verdict::new(
                        VerdictKind::Blocked,
                        format!("the step was accepted but could not be committed: {error}"),
                    ),
                };
                self.end(round, &workspace, verdict)
            }
            ("close", None) => {
                let verdict = request
                    .get("verdict")
                    .cloned()
                    .and_then(|v| serde_json::from_value::<Verdict>(v).ok());
                let (Some(verdict), true) = (verdict, round.attempt > 0) else {
                    return self.fail(
                        round,
                        "the workflow script closed its step without a verdict".into(),
                    );
                };
                if verdict.kind == VerdictKind::Complete
                    && (round.gated != 2
                        || !round.change.diff.trim().is_empty()
                        || (round.investigation && !round.approved()))
                {
                    return self.fail(round, "the workflow script closed its step as complete before the gates passed or a reviewer approved it".into());
                }
                match self.held(round, Verdict::new(verdict.kind, verdict.reasons)) {
                    Ok(verdict) => self.end(round, &workspace, verdict),
                    Err(ended) => ended,
                }
            }
            _ => self.fail(
                round,
                format!("the workflow script asked for `{op}`, which the host does not offer"),
            ),
        }
    }

    /// The start of attempt `attempt`: the one before it is journaled as sent
    /// back for `carry`, and the next coder's brief is composed.
    fn begin(
        &self,
        round: &mut Round<'_>,
        workspace: &str,
        attempt: u64,
        carry: Option<&str>,
    ) -> Result<(), Served> {
        if attempt == u64::from(round.attempt) {
            return Ok(());
        }
        if attempt != u64::from(round.attempt) + 1 || attempt > u64::from(self.attempts) {
            return Err(Served::Ended(Err(self.script_failed(
                round,
                &format!(
                    "the workflow script started attempt {attempt}, which is not the next one"
                ),
            ))));
        }
        let carry = match (round.attempt > 0)
            .then(|| Verdict::new(VerdictKind::Continue, carry.unwrap_or_default()))
        {
            Some(sent) => Some(self.held(round, sent)?),
            None => None,
        };
        if let Some(verdict) = carry.clone() {
            match self.journal_attempt(round, workspace, verdict) {
                Ok((None, _)) => {}
                Ok((Some(ended), _)) => return Err(Served::Ended(ended)),
                Err(error) => return Err(Served::Ended(Err(error))),
            }
        }
        let attempt = round.attempt + 1;
        if let Some(halted) = self.attempt_start(round.step, workspace, attempt) {
            return Err(Served::Ended(Err(halted)));
        }
        let (_, setup) = round.opened.as_ref().expect("a workspace is open");
        round.brief = self.coder_brief_for(
            round.step,
            setup,
            carry.as_ref().map(|verdict| verdict.reasons.as_str()),
            round.moved_to.is_some(),
        );
        round.attempt = attempt;
        round.members.clear();
        round.checks.clear();
        round.excerpts.clear();
        round.change = Change::default();
        round.copies.clear();
        round.findings = None;
        round.review_brief = None;
        (
            round.gated,
            round.review,
            round.asked_again,
            round.first_review,
        ) = (0, None, false, None);
        Ok(())
    }

    /// The verdict to journal the attempt in hand with. Once the host holds
    /// the reviewer's, that is it: the script's must agree in kind, and one
    /// that does not is a script fault that stops the step.
    fn held(&self, round: &Round<'_>, sent: Verdict) -> Result<Verdict, Served> {
        match &round.review {
            None => Ok(sent),
            Some(review) if review.kind == sent.kind => Ok(review.clone()),
            Some(review) => Err(self.fail(
                round,
                format!(
                    "the workflow script's verdict {:?} disagrees with its reviewer's {:?}",
                    sent.kind, review.kind
                ),
            )),
        }
    }

    /// Journal the attempt in hand with `verdict` and end or continue the step.
    fn end(&self, round: &Round<'_>, workspace: &str, verdict: Verdict) -> Served {
        Served::Ended(match self.journal_attempt(round, workspace, verdict) {
            Err(error) => Err(error),
            Ok((Some(ended), _)) => ended,
            Ok((None, last)) => Err(self.out_of_attempts(round.step, workspace, &last)),
        })
    }

    /// The step's move, made by the harness in place of the first coder.
    fn mover(&self, round: &mut Round<'_>, workspace: &str) -> Served {
        let step = round.step;
        let Some(mv) = mechanical::directive(step.task).filter(|_| {
            round.attempt == 1
                && !round.investigation
                && step.scope.is_none()
                && round
                    .opened
                    .as_ref()
                    .is_some_and(|(_, setup)| setup.may_edit_tree(workspace))
        }) else {
            return Served::Reply(json!({"moved": false}));
        };
        match self.host.move_items(workspace, &mv) {
            Ok(Some(made)) => {
                self.announce_move(step, &mv, &made);
                round.moved_to = Some(made);
                round
                    .members
                    .push(member_run("harness", &MemberEnd::default(), false));
                Served::Reply(json!({"moved": true}))
            }
            Ok(None) => Served::Reply(json!({"moved": false})),
            Err(error) => Served::Ended(Err(self.move_failed(step, workspace, &error))),
        }
    }

    /// Journal the attempt in hand with `verdict`, from what the host itself
    /// returned during it. `Some` when that ends the step, with the summary.
    fn journal_attempt(
        &self,
        round: &Round<'_>,
        workspace: &str,
        verdict: Verdict,
    ) -> Result<(Option<Result<String, String>>, String), String> {
        let mut trial = self.trial(
            round.step,
            round.attempt,
            &round.brief,
            &round.change,
            round.checks.clone(),
            round.members.clone(),
            round.findings.clone(),
            verdict,
        );
        trial.landed.clone_from(&round.landed);
        let last = trial.summary(
            &super::subject_of(round.step.task),
            self.attempts,
            RETURN_CAP,
        );
        Ok((
            self.journal(round.step, workspace, trial, &last, &round.change.diff)?,
            last,
        ))
    }
}

/// Why the script runner does not run on `os`. It runs on Linux and macOS:
/// Windows has no fence for it. `None` where it runs.
fn unsupported_on(os: &str) -> Option<String> {
    (!matches!(os, "linux" | "macos"))
        .then(|| format!("{RUNNER_ENV}=script runs on Linux and macOS only, and this host is {os}"))
}

/// Where macOS keeps the Xcode `python3` shim. It is not an interpreter: it
/// writes an xcrun cache and execs the real one, which the fence forbids.
#[cfg(all(any(target_os = "linux", target_os = "macos"), feature = "confine"))]
const XCODE_SHIM: &str = "/usr/bin/python3";

/// The interpreter to confine for the `python3` that `PATH` found. On macOS
/// the Xcode shim is replaced by the `python3` in the selected developer
/// tool directory (`tools`); with none, the switch refuses. It never runs the
/// shim, and never runs unconfined.
#[cfg(all(any(target_os = "linux", target_os = "macos"), feature = "confine"))]
fn unshimmed(
    found: std::path::PathBuf,
    os: &str,
    tools: impl FnOnce() -> Option<std::path::PathBuf>,
) -> Result<std::path::PathBuf, String> {
    let shim = std::path::Path::new(XCODE_SHIM);
    if os != "macos" || found != shim {
        return Ok(found);
    }
    tools()
        .and_then(|tools| std::fs::canonicalize(tools.join("python3")).ok())
        .filter(|real| real != shim)
        .ok_or_else(|| format!("{RUNNER_ENV}=script: python3 is the Xcode shim; install a python3"))
}

/// Off Linux and macOS, or without confinement, there is no script runner: the switch
/// refuses rather than run the script unconfined.
#[cfg(not(all(any(target_os = "linux", target_os = "macos"), feature = "confine")))]
pub(super) enum Child {}

#[cfg(not(all(any(target_os = "linux", target_os = "macos"), feature = "confine")))]
impl Child {
    pub(super) fn spawn(_source: &str) -> Result<Self, String> {
        Err(unsupported_on(std::env::consts::OS).unwrap_or_else(|| {
            format!(
                "{RUNNER_ENV}=script needs {agent} built with confinement, and this build has none",
                agent = crate::build_info::agent_name()
            )
        }))
    }
    pub(super) async fn send(&mut self, _line: &Value) -> Result<(), String> {
        match *self {}
    }
    pub(super) async fn line(&mut self) -> Option<String> {
        match *self {}
    }
    pub(super) async fn stderr(self) -> String {
        match self {}
    }
}

/// A running workflow script: its stdin, its stdout as lines, and the tail
/// of its stderr. Dropping it kills the child.
#[cfg(all(any(target_os = "linux", target_os = "macos"), feature = "confine"))]
pub(super) struct Child {
    _child: agent_bridle::ConfinedTokioChild,
    stdin: tokio::net::unix::pipe::Sender,
    stdout: tokio::io::Lines<tokio::io::BufReader<tokio::net::unix::pipe::Receiver>>,
    stderr: tokio::task::JoinHandle<String>,
}

#[cfg(all(any(target_os = "linux", target_os = "macos"), feature = "confine"))]
impl Child {
    /// The python3 `path` (a `PATH` value) finds, symlinks resolved, and
    /// on macOS the real interpreter in place of the Xcode shim.
    pub(super) fn interpreter(
        path: Option<&std::ffi::OsStr>,
    ) -> Result<std::path::PathBuf, String> {
        let found =
            crate::toolchains::launch::resolve_on_path(path, "python3").ok_or_else(|| {
                format!("{RUNNER_ENV}=script needs python3 on PATH, and none was found")
            })?;
        #[cfg(target_os = "macos")]
        let tools = crate::confined_exec::developer_tool_directory;
        #[cfg(not(target_os = "macos"))]
        let tools = || None;
        unshimmed(found, std::env::consts::OS, tools)
    }

    /// Start `python3 -I -B -c <source>` with no write, no network and no
    /// exec but itself, reading only its own installation.
    pub(super) fn spawn(source: &str) -> Result<Self, String> {
        use newt_policy::caveats::{Caveats, Scope};
        use tokio::io::{AsyncBufReadExt, AsyncReadExt};
        if let Some(why) = unsupported_on(std::env::consts::OS) {
            return Err(why);
        }
        if !crate::confined_exec::kernel_fs_fence_available() {
            return Err(format!(
                "{RUNNER_ENV}=script needs a kernel fence for the script, and this host has none"
            ));
        }
        let python = Self::interpreter(std::env::var_os("PATH").as_deref())?;
        // `<prefix>/bin/python3.x`: its standard library is under `<prefix>`.
        let prefix = python
            .parent()
            .and_then(std::path::Path::parent)
            .unwrap_or(&python);
        // A macOS framework launcher re-spawns its Python.app: admit it too.
        let mut exec = vec![python.to_string_lossy().into_owned()];
        exec.extend(crate::confined_exec::exec_grant_companions(
            exec.clone().iter(),
        ));
        let caveats = Caveats {
            fs_read: Scope::only([prefix.to_string_lossy().into_owned()]),
            fs_write: Scope::none(),
            exec: Scope::only(exec),
            net: Scope::none(),
            ..Caveats::top()
        };
        let mut child = crate::confined_exec::ConstrainedExecutor::spawn_piped(
            &python.to_string_lossy(),
            &["-I", "-B", "-X", "utf8", "-c", source],
            &caveats,
        )
        .map_err(|error| format!("the workflow script could not start: {error}"))?;
        let pipes = (child.take_stdin(), child.take_stdout(), child.take_stderr());
        let (Some(stdin), Some(stdout), Some(mut stderr)) = pipes else {
            return Err("the workflow script started without its pipes".into());
        };
        let stderr = tokio::spawn(async move {
            let mut text = String::new();
            let _ = stderr.read_to_string(&mut text).await;
            text
        });
        Ok(Self {
            _child: child,
            stdin,
            stdout: tokio::io::BufReader::new(stdout).lines(),
            stderr,
        })
    }

    pub(super) async fn send(&mut self, line: &serde_json::Value) -> Result<(), String> {
        use tokio::io::AsyncWriteExt;
        let text = format!("{line}\n");
        self.stdin
            .write_all(text.as_bytes())
            .await
            .map_err(|error| format!("the workflow script stopped reading: {error}"))
    }

    /// The next line, or `None` once the script has closed its stdout.
    pub(super) async fn line(&mut self) -> Option<String> {
        self.stdout.next_line().await.ok().flatten()
    }

    /// The end of what the script wrote to stderr, once it has exited.
    pub(super) async fn stderr(self) -> String {
        let Self { _child, stderr, .. } = self;
        // Killed first: a script still running would hold stderr open.
        drop(_child);
        let text = stderr.await.unwrap_or_default();
        let chars: Vec<char> = text.chars().collect();
        chars[chars.len().saturating_sub(800)..].iter().collect()
    }
}

#[cfg(test)]
#[path = "script_tests.rs"]
mod tests;

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 19:56 EST | Date: 2026-12-25
