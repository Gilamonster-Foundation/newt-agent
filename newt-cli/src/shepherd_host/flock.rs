//! `FlockHost`: the process behind a durable member (#3569).
//!
//! A durable member is the same confined `newt headless --member` child a
//! step member is, kept alive with `--member-durable`. A message is the
//! instruction file rewritten and one byte on the child's lifeline; the
//! answer is the `member_end` record the child appends to its trace. Stopping
//! is the step member's stop (`supervise`): the lifeline closes, and a child
//! still there a grace later is killed with its process group.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use newt_core::agentic::flock::FlockLauncher;
use newt_core::agentic::roster::{Member, MemberLog, MemberState};
use newt_core::agentic::shepherd::{MemberEnd, MEMBER_END_KIND};
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};

use super::{supervise, MemberProcess, Spawned};

/// A durable member has no deadline of its own: the operator or the end of
/// the session stops it. `supervise` wants one, so it is a year.
const NO_DEADLINE: Duration = Duration::from_secs(365 * 24 * 3600);
/// How often the member's trace is read for a new answer.
const ANSWER_POLL: Duration = Duration::from_millis(200);

/// The files one durable member runs on, removed when it ends.
struct Files {
    message: PathBuf,
    trace: PathBuf,
}

impl Files {
    fn create(repo: &Path, name: &str) -> std::io::Result<Self> {
        let dir = newt_core::scratch::ensure_scratch(repo)?.join("flock");
        std::fs::create_dir_all(&dir)?;
        let stem = format!("{}-{name}", crate::crew::worktree_id());
        let files = Self {
            message: dir.join(format!("{stem}.message.md")),
            trace: dir.join(format!("{stem}.trace.jsonl")),
        };
        // The child reads this file at start; it holds no message yet.
        std::fs::write(&files.message, "")?;
        Ok(files)
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        for path in [&self.message, &self.trace] {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// The argv of a durable member. `--confined` is not optional.
fn argv(workspace: &Path, files: &Files) -> Vec<std::ffi::OsString> {
    [
        "headless".as_ref(),
        "--confined".as_ref(),
        "--member".as_ref(),
        "--member-durable".as_ref(),
        "--cwd".as_ref(),
        workspace.as_os_str(),
        "--instruction-file".as_ref(),
        files.message.as_os_str(),
        "--events".as_ref(),
        files.trace.as_os_str(),
    ]
    .into_iter()
    .map(Into::into)
    .collect()
}

/// A durable member's process: a step member's, plus a way to close the
/// lifeline that the delivery task writes to.
struct Durable {
    inner: Spawned,
    close: tokio::sync::watch::Sender<bool>,
}

impl MemberProcess for Durable {
    async fn exited(&mut self) {
        self.inner.exited().await;
    }

    fn release(&mut self) {
        let _ = self.close.send(true);
    }

    fn kill(&mut self) {
        self.inner.kill();
    }
}

/// The answers in `trace` after the first `seen` records.
fn new_answers(trace: &str, seen: &mut usize) -> Vec<MemberEnd> {
    let answers: Vec<MemberEnd> = trace
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|record| record["kind"] == MEMBER_END_KIND)
        .filter_map(|record| serde_json::from_value(record).ok())
        .collect();
    let fresh = answers.get(*seen..).unwrap_or_default().to_vec();
    *seen = answers.len();
    fresh
}

/// Hand each message to the child, one at a time: the next is not written
/// until the last was answered, because the child reads one file.
async fn deliver(
    mut inbox: UnboundedReceiver<String>,
    mut answered: UnboundedReceiver<()>,
    mut stdin: tokio::process::ChildStdin,
    mut close: tokio::sync::watch::Receiver<bool>,
    message: PathBuf,
    log: MemberLog,
) {
    loop {
        let text = tokio::select! {
            text = inbox.recv() => match text { Some(text) => text, None => break },
            _ = close.wait_for(|closed| *closed) => break,
        };
        if std::fs::write(&message, &text).is_err() || stdin.write_all(b"\n").await.is_err() {
            break;
        }
        let _ = stdin.flush().await;
        log.activity("working on a message");
        tokio::select! {
            _ = answered.recv() => {}
            _ = close.wait_for(|closed| *closed) => break,
        }
        log.activity("waiting for a message");
    }
    // Dropping stdin is the end of the lifeline.
}

/// Read the trace for answers and show each on the member's row.
async fn read_answers(trace: PathBuf, log: MemberLog, answered: UnboundedSender<()>) {
    let mut seen = 0;
    loop {
        tokio::time::sleep(ANSWER_POLL).await;
        let Ok(text) = tokio::fs::read_to_string(&trace).await else {
            continue;
        };
        for answer in new_answers(&text, &mut seen) {
            match &answer.error {
                Some(error) => log.say(&format!("(the turn failed: {error})")),
                None => log.say(&answer.reply),
            }
            let _ = answered.send(());
        }
    }
}

/// Starts durable members as child processes of this binary.
pub struct FlockHost {
    dir: PathBuf,
    newt: PathBuf,
    runtime: tokio::runtime::Handle,
}

impl FlockHost {
    /// # Errors
    /// No kernel fence to confine a member with, or the running binary's
    /// path cannot be resolved.
    pub fn new(dir: PathBuf, runtime: tokio::runtime::Handle) -> anyhow::Result<Self> {
        anyhow::ensure!(
            newt_core::confined_exec::kernel_fs_fence_available(),
            "a durable sub-agent needs the confined lane, which this host cannot run \
             (it needs Landlock on Linux or Seatbelt on macOS)"
        );
        Ok(Self {
            dir: dunce::simplified(&dir.canonicalize()?).to_path_buf(),
            newt: std::env::current_exe()?,
            runtime,
        })
    }
}

impl FlockLauncher for FlockHost {
    fn launch(&self, name: &str, mut member: Member) -> Result<UnboundedSender<String>, String> {
        let files = Files::create(&self.dir, name).map_err(|e| e.to_string())?;
        let mut command = tokio::process::Command::new(&self.newt);
        command
            .args(argv(&self.dir, &files))
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        command.process_group(0);
        let _enter = self.runtime.enter();
        let mut child = command.spawn().map_err(|e| e.to_string())?;
        let stderr = BufReader::new(child.stderr.take().expect("stderr is piped"));
        let stdin = child.stdin.take().expect("stdin is piped");
        let (inbox_tx, inbox) = unbounded_channel();
        let (answered_tx, answered) = unbounded_channel();
        let (close, closed) = tokio::sync::watch::channel(false);
        let log = member.log_handle();
        let mut process = Durable {
            inner: Spawned {
                child,
                lifeline: None,
                status: None,
            },
            close,
        };
        self.runtime.spawn(async move {
            let delivery = tokio::spawn(deliver(
                inbox,
                answered,
                stdin,
                closed,
                files.message.clone(),
                log.clone(),
            ));
            let answers = tokio::spawn(read_answers(files.trace.clone(), log, answered_tx));
            let (ended_early, _) = supervise(stderr, &mut process, &mut member, NO_DEADLINE).await;
            delivery.abort();
            answers.abort();
            match ended_early {
                Some(_) => member.finish(MemberState::Stopped, "stopped"),
                None => member.finish(MemberState::Failed, "the process exited"),
            }
            drop(files);
        });
        Ok(inbox_tx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(reply: &str) -> String {
        MemberEnd {
            reply: reply.into(),
            ..MemberEnd::default()
        }
        .trace_line()
        .to_string()
    }

    #[test]
    fn each_answer_is_read_once_and_other_records_are_not_answers() {
        let mut seen = 0;
        let trace = format!("{{\"kind\":\"solve_result\"}}\n{}\n", record("one"));
        let fresh = new_answers(&trace, &mut seen);
        assert_eq!(fresh.len(), 1);
        assert_eq!(fresh[0].reply, "one");
        let trace = format!("{trace}{}\n", record("two"));
        let fresh = new_answers(&trace, &mut seen);
        assert_eq!(
            fresh.iter().map(|a| a.reply.as_str()).collect::<Vec<_>>(),
            ["two"]
        );
        assert!(new_answers(&trace, &mut seen).is_empty());
    }

    #[test]
    fn a_durable_member_is_always_the_confined_lane_and_never_the_unconfined() {
        let files = Files {
            message: "m".into(),
            trace: "t".into(),
        };
        let argv = argv(Path::new("/w"), &files);
        let argv: Vec<_> = argv
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(argv.contains(&"--confined".to_string()));
        assert!(argv.contains(&"--member-durable".to_string()));
        assert!(!argv
            .iter()
            .any(|a| a.contains("unsafe") || a.contains("yolo")));
        // A `Files` that was never created must not delete anything on drop.
        std::mem::forget(files);
    }
}
