//! `FlockHost`: the process behind a durable member (#3569).
//!
//! A durable member is the same confined `newt headless --member` child a
//! step member is, kept alive with `--member-durable`. A message is the
//! instruction file rewritten and one byte on the child's lifeline; the
//! answer is the `member_end` record the child appends to its trace. Stopping
//! is the step member's stop (`supervise`): the lifeline closes, and a child
//! still there a grace later is killed with its process group.

use std::path::{Path, PathBuf};
use std::time::Duration;

use newt_core::agentic::flock::{Delivery, FlockLauncher, MemberAuthority};
use newt_core::agentic::roster::{Member, MemberLog, MemberState};
use newt_core::agentic::shepherd::{redact_seat_diagnostic, MemberEnd, MEMBER_END_KIND};
use newt_core::git_staging::{Refusal, TrustHint};
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};

use super::{supervise, MemberProcess, Spawned};

/// A durable member has no deadline of its own: the operator or the end of
/// the session stops it. `supervise` wants one, so it is a year.
const NO_DEADLINE: Duration = Duration::from_secs(365 * 24 * 3600);
/// How often the member's trace is read for a new answer.
const ANSWER_POLL: Duration = Duration::from_millis(200);

/// An exclusive directory in operator storage and the original message handle.
struct Files {
    dir: tempfile::TempDir,
    message: std::fs::File,
    /// The lock on the directory itself: holding it is what makes the
    /// directory's ownership visible to a later session's sweep. A dir whose
    /// flock-owner died drops this handle, so the lock frees and the dir is
    /// sweepable.
    #[cfg(unix)]
    _owner: std::fs::File,
}

impl Files {
    fn create(workspace: &Path, session: &newt_core::Caveats) -> anyhow::Result<Self> {
        let parent = newt_core::Config::user_config_dir()
            .ok_or_else(|| anyhow::anyhow!("no operator storage for durable members"))?;
        let (writes, handed) = crate::headless::flock_storage_policy(workspace, session);
        Self::create_in(&parent, &writes, &handed)
    }

    fn create_in(
        parent: &Path,
        writes: &newt_core::Scope<String>,
        handed: &newt_core::Caveats,
    ) -> anyhow::Result<Self> {
        use newt_core::git_staging::{trust_check, TrustContext};
        anyhow::ensure!(
            matches!(writes, newt_core::Scope::Only(_)),
            "no private directory under unrestricted writes"
        );
        let trust = TrustContext::bind(writes).map_err(|e| anyhow::anyhow!("{e}"))?;
        // Check before creating anything. The config directory may be absent
        // on first use, but its owner directory must already exist.
        let ancestor = if parent.try_exists()? {
            parent
        } else {
            parent
                .parent()
                .ok_or_else(|| anyhow::anyhow!("no parent for operator storage"))?
        };
        trust_check(ancestor, &trust).map_err(storage_trust_error)?;
        #[cfg(unix)]
        let builder = {
            let mut builder = std::fs::DirBuilder::new();
            std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
            builder
        };
        #[cfg(not(unix))]
        let builder = std::fs::DirBuilder::new();
        match builder.create(parent) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
        trust_check(parent, &trust).map_err(storage_trust_error)?;
        #[cfg(unix)]
        sweep_orphaned_dirs(parent);
        let mut private = tempfile::Builder::new();
        private.prefix("flock-");
        #[cfg(unix)]
        private.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700));
        let dir = private.tempdir_in(parent)?;
        trust_check(dir.path(), &trust).map_err(storage_trust_error)?;
        #[cfg(unix)]
        let _owner = take_directory_lock(dir.path())?;
        let message = Self::create_file(&dir.path().join("message"))?;
        let policy = Self::create_file(&dir.path().join("caveats.json"))?;
        serde_json::to_writer(policy, handed)?;
        Ok(Self {
            dir,
            message,
            #[cfg(unix)]
            _owner,
        })
    }

    fn create_file(path: &Path) -> std::io::Result<std::fs::File> {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        options.open(path)
    }
}

fn storage_trust_error(refusal: Refusal) -> anyhow::Error {
    if refusal.hints().is_empty() {
        return anyhow::anyhow!(
            "{refusal}. Start newt from a workspace that does not contain that directory, \
             then try `/flock new` again."
        );
    }
    anyhow::Error::msg(storage_trust_message(refusal.hints()))
}

/// Sweep `parent` for `flock-*` directories whose owning session died: an
/// entry that is a real directory (never a symlink) and whose ownership lock
/// is free. Each is opened and, if the lock can be taken, removed whole. A
/// directory whose owner still lives cannot be locked, so it is left alone.
#[cfg(unix)]
fn sweep_orphaned_dirs(parent: &Path) {
    let Ok(entries) = std::fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with("flock-") {
            continue;
        }
        let path = entry.path();
        // A symlink is not a member's directory: leave it, and never follow it.
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_dir() {
            continue;
        }
        if let Ok(file) = std::fs::File::open(&path) {
            if file.try_lock().is_ok() {
                let _ = std::fs::remove_dir_all(&path);
            }
        }
    }
}

/// Take the ownership lock on a freshly created member directory. The handle
/// is held for the member's life, so a later session's sweep sees the lock
/// busy.
/// ponytail: `tempdir_in` then lock — a sweeper that wins the lock between
/// the two makes `/flock new` fail with an error, and no data is lost.
#[cfg(unix)]
fn take_directory_lock(path: &Path) -> std::io::Result<std::fs::File> {
    let file = std::fs::File::open(path)?;
    file.try_lock()?;
    Ok(file)
}

fn storage_trust_message(hints: &[TrustHint]) -> String {
    let paths = hints
        .iter()
        .map(|hint| newt_mcp_config::mcp::shell_quote_arg(&hint.path.to_string_lossy()))
        .collect::<Vec<_>>()
        .join(" ");
    format!(
        "a durable sub-agent needs private storage. Remove group and other write permissions \
         with `chmod go-w {paths}`, then try `/flock new` again."
    )
}

/// The argv of a durable member. `--confined` is not optional.
fn argv(workspace: &Path, dir: &Path, authority: &MemberAuthority) -> Vec<std::ffi::OsString> {
    let mut args = super::confined_member_argv(
        workspace,
        &dir.join("message"),
        &dir.join("trace"),
        &authority.route,
    );
    args.push("--member-durable".into());
    super::member_authority_args(&mut args, &dir.join("caveats.json"), Some(&authority.tools));
    args
}

fn write_message(file: &mut std::fs::File, text: &str) -> std::io::Result<()> {
    use std::io::{Seek, Write};
    file.rewind()?;
    file.set_len(0)?;
    file.write_all(text.as_bytes())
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

/// The answers in `tail`, the bytes appended to the trace since the last
/// read, and how many bytes of it are complete. A last line with no newline
/// yet may be half written, so it is neither parsed nor counted: the next
/// read starts at its beginning. A line that is not valid JSON (or not UTF-8)
/// is skipped on its own and never holds back the ones after it.
fn new_answers(tail: &[u8]) -> (Vec<MemberEnd>, usize) {
    let complete = tail
        .iter()
        .rposition(|b| *b == b'\n')
        .map_or(0, |at| at + 1);
    let answers = tail[..complete]
        .split(|b| *b == b'\n')
        .filter_map(|line| serde_json::from_slice::<serde_json::Value>(line).ok())
        .filter(|record| record["kind"] == MEMBER_END_KIND)
        .filter_map(|record| serde_json::from_value(record).ok())
        .collect();
    (answers, complete)
}

/// The bytes past `offset` in the file.
async fn read_from(path: &Path, offset: u64) -> Option<Vec<u8>> {
    use tokio::io::{AsyncReadExt, AsyncSeekExt};
    let mut file = tokio::fs::File::open(path).await.ok()?;
    file.seek(std::io::SeekFrom::Start(offset)).await.ok()?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).await.ok()?;
    Some(bytes)
}

/// Hand each message to the child, one at a time: the next is not written
/// until the last was answered, because the child reads one file.
async fn deliver<W: tokio::io::AsyncWrite + Unpin>(
    mut inbox: UnboundedReceiver<Delivery>,
    mut answered: UnboundedReceiver<MemberEnd>,
    mut lifeline: W,
    mut close: tokio::sync::watch::Receiver<bool>,
    mut write: impl FnMut(&str) -> std::io::Result<()>,
    log: MemberLog,
) {
    loop {
        let message = tokio::select! {
            text = inbox.recv() => match text { Some(text) => text, None => break },
            _ = close.wait_for(|closed| *closed) => break,
        };
        let sent: std::io::Result<()> = async {
            write(message.text())?;
            lifeline.write_all(b"\n").await?;
            lifeline.flush().await
        }
        .await;
        if let Err(error) = sent {
            log.activity(&format!("could not deliver the message: {error}"));
            break;
        }
        message.started();
        log.activity("working on a message");
        tokio::select! {
            end = answered.recv() => match end {
                Some(end) => message.answer(&end),
                None => break,
            },
            _ = close.wait_for(|closed| *closed) => break,
        }
        log.activity("waiting for a message");
    }
    // Dropping the lifeline is the end of the child's.
}

fn show_answer(log: &MemberLog, answer: &MemberEnd) {
    match &answer.error {
        Some(error) => log.say(&format!("(the turn failed: {error})\n{}", answer.reply)),
        None => log.say(&answer.reply),
    }
}

/// Read the trace for answers and show each on the member's row.
async fn read_answers(trace: PathBuf, log: MemberLog, answered: UnboundedSender<MemberEnd>) {
    let mut offset = 0u64;
    loop {
        tokio::time::sleep(ANSWER_POLL).await;
        let Some(tail) = read_from(&trace, offset).await else {
            continue;
        };
        absorb(&tail, &mut offset, &log, &answered);
    }
}

/// Show the complete answers in `tail` and advance `offset` past them (see `new_answers`).
fn absorb(tail: &[u8], offset: &mut u64, log: &MemberLog, answered: &UnboundedSender<MemberEnd>) {
    let (fresh, consumed) = new_answers(tail);
    *offset += consumed as u64;
    for answer in fresh {
        show_answer(log, &answer);
        let _ = answered.send(answer);
    }
}

/// Starts durable members as child processes of this binary.
pub struct FlockHost {
    dir: PathBuf,
    newt: PathBuf,
    runtime: tokio::runtime::Handle,
}

impl FlockHost {
    /// Configure a durable child with the captured session authority and its private files.
    pub fn configure_child(
        command: &mut tokio::process::Command,
        workspace: &Path,
        dir: &Path,
        authority: &MemberAuthority,
    ) {
        super::configure_member(command, &authority.route, Some(&authority.destination));
        command.args(argv(workspace, dir, authority));
    }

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

    /// Start `member`'s child in its private `files` and supervise it until it ends.
    fn start(
        &self,
        files: Files,
        mut member: Member,
        authority: &MemberAuthority,
    ) -> Result<UnboundedSender<Delivery>, String> {
        let mut command = tokio::process::Command::new(&self.newt);
        Self::configure_child(&mut command, &self.dir, files.dir.path(), authority);
        member.set_model(&authority.route_label());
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
            let mut message = files.message;
            let delivery = tokio::spawn(deliver(
                inbox,
                answered,
                stdin,
                closed,
                move |text| write_message(&mut message, text),
                log.clone(),
            ));
            let answers = tokio::spawn(read_answers(
                files.dir.path().join("trace"),
                log,
                answered_tx,
            ));
            let (ended_early, heard) =
                supervise(stderr, &mut process, &mut member, NO_DEADLINE).await;
            // Copied, not taken: `Spawned`'s drop reads it to tell a reaped
            // child from a live one.
            let status = process.inner.status;
            delivery.abort();
            answers.abort();
            finish(member, ended_early, status, &heard);
            drop(files.dir);
        });
        Ok(inbox_tx)
    }
}

impl FlockLauncher for FlockHost {
    fn launch(
        &self,
        _name: &str,
        member: Member,
        authority: &MemberAuthority,
    ) -> Result<UnboundedSender<Delivery>, String> {
        let files = Files::create(&self.dir, &authority.caveats).map_err(|e| e.to_string())?;
        self.start(files, member, authority)
    }
}

pub(super) fn finish(
    member: Member,
    ended_early: Option<&str>,
    status: Option<std::process::ExitStatus>,
    heard: &super::Heard,
) {
    if ended_early.is_some() {
        member.finish(MemberState::Stopped, "stopped");
        return;
    }
    // Killed by a signal: the signal is the cause, not an old stderr line.
    if let Some(status) = status {
        if status.code().is_none() {
            member.finish(
                MemberState::Failed,
                &format!("the process was killed ({status})"),
            );
            return;
        }
    }
    let last = heard
        .tail
        .iter()
        .rfind(|line| !line.trim().is_empty())
        .map_or("the process exited", String::as_str);
    // Redact before cutting, so a credential cut mid-word cannot leak.
    let line: String = redact_seat_diagnostic(last).chars().take(200).collect();
    let status = status.map_or("no exit status".to_string(), |status| status.to_string());
    member.finish(MemberState::Failed, &format!("{status}: {line}"));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writable_storage_names_each_directory_in_the_flock_repair() {
        let hints = ["/config", "/config/operator files"].map(|path| TrustHint {
            path: path.into(),
            chmod_arg: "g-w",
            mode: 0o775,
        });
        let message = storage_trust_message(&hints);
        assert!(
            message.contains("chmod go-w /config '/config/operator files'"),
            "{message}"
        );
        assert!(message.contains("durable sub-agent") && message.contains("/flock new"));
        assert!(!message.contains("governed push") && !message.contains("newt doctor"));
    }

    #[test]
    fn a_storage_refusal_inside_the_workspace_names_a_remedy() {
        let said = storage_trust_error(Refusal::from(
            "governed push refused: '~/.config/newt' is inside a model-writable tree; \
             the file must live outside the session's writable roots"
                .to_string(),
        ))
        .to_string();
        assert!(
            said.contains("/flock new") && said.contains("workspace"),
            "{said}"
        );
    }

    #[test]
    fn flock_failed_turn_shows_the_partial_reply_and_error() {
        let roster =
            newt_core::agentic::roster::Roster::new(std::sync::Arc::new(|| Duration::ZERO));
        let member = roster.start("flock:a", None, "working");
        show_answer(
            &member.log_handle(),
            &MemberEnd {
                reply: "partial answer".into(),
                error: Some("interrupted".into()),
                ..Default::default()
            },
        );
        let lines = roster.log(member.id());
        assert!(
            lines.iter().any(|line| line == "│ partial answer"),
            "{lines:?}"
        );
        assert!(lines.iter().any(|line| line.contains("interrupted")));
    }

    fn record(reply: &str) -> String {
        MemberEnd {
            reply: reply.into(),
            ..MemberEnd::default()
        }
        .trace_line()
        .to_string()
    }

    /// A test-only sink standing in for the message file: every message is
    /// appended to the shared list, readable through the returned handle.
    type MessageSink = std::sync::Arc<std::sync::Mutex<Vec<String>>>;

    fn message_sink() -> (MessageSink, impl FnMut(&str) -> std::io::Result<()>) {
        let sink = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let write = {
            let sink = sink.clone();
            move |text: &str| -> std::io::Result<()> {
                sink.lock().unwrap().push(text.to_string());
                Ok(())
            }
        };
        (sink, write)
    }

    #[test]
    fn each_answer_is_read_once_and_other_records_are_not_answers() {
        let first = format!("{{\"kind\":\"solve_result\"}}\n{}\n", record("one"));
        let (fresh, used) = new_answers(first.as_bytes());
        assert_eq!(fresh.len(), 1);
        assert_eq!(fresh[0].reply, "one");
        assert_eq!(used, first.len());
        // The reader passes only what was appended since.
        let (fresh, used) = new_answers(format!("{}\n", record("two")).as_bytes());
        assert_eq!(
            fresh.iter().map(|a| a.reply.as_str()).collect::<Vec<_>>(),
            ["two"]
        );
        assert!(used > 0);
        assert!(new_answers(b"").0.is_empty());
    }

    /// #3569 review: a record still being written is not consumed, so the
    /// offset does not move past it and it is read whole next time.
    #[test]
    fn a_half_written_last_line_is_left_for_the_next_read() {
        let done = format!("{}\n", record("one"));
        let line = record("two");
        let (half, rest) = line.split_at(line.len() / 2);
        let (fresh, used) = new_answers(format!("{done}{half}").as_bytes());
        assert_eq!(fresh.len(), 1);
        assert_eq!(used, done.len(), "the partial line is not counted");
        let (fresh, used) = new_answers(format!("{half}{rest}\n").as_bytes());
        assert_eq!(fresh[0].reply, "two");
        assert_eq!(used, line.len() + 1);
    }

    /// A line holding invalid UTF-8 is skipped alone: the good record after
    /// it is still returned and the offset moves past both.
    #[test]
    fn a_line_of_invalid_utf8_does_not_hide_the_answer_after_it() {
        let mut bytes = b"\xff\xfe not json\n".to_vec();
        bytes.extend_from_slice(format!("{}\n", record("good")).as_bytes());
        let (fresh, used) = new_answers(&bytes);
        assert_eq!(fresh.len(), 1);
        assert_eq!(fresh[0].reply, "good");
        assert_eq!(used, bytes.len());
    }

    /// Grounds the durable argv test's assumption that the message is
    /// private and delivery always writes the file the host created.
    #[cfg(unix)]
    #[test]
    #[ignore = "real filesystem; weekly and release, single-threaded"]
    fn flock_message_slot_is_outside_the_workspace() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let root = tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let repo = root.path().join("workspace");
        std::fs::create_dir(&repo).unwrap();
        let writes = newt_core::Scope::only([repo.to_str().unwrap().to_owned()]);
        let session = newt_core::Caveats {
            fs_write: newt_core::Scope::none(),
            ..newt_core::Caveats::top()
        };
        assert!(Files::create_in(&repo, &writes, &session).is_err());
        let mut files = Files::create_in(&root.path().join("operator"), &writes, &session).unwrap();
        let dir = files.dir.path();
        let policy = std::fs::File::open(dir.join("caveats.json")).unwrap();
        assert_eq!(
            policy.metadata().unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            serde_json::from_reader::<_, newt_core::Caveats>(policy).unwrap(),
            session
        );
        assert!(!dir.starts_with(&repo));
        assert_eq!(dir.metadata().unwrap().permissions().mode() & 0o777, 0o700);
        let slot = dir.join("message");
        let original = dir.join("original");
        std::fs::rename(&slot, &original).unwrap();
        // A self-link has no target. Reopening the name would fail with ELOOP.
        symlink("message", &slot).unwrap();
        write_message(&mut files.message, "first answer").unwrap();
        write_message(&mut files.message, "next").unwrap();
        assert_eq!(std::fs::read_to_string(original).unwrap(), "next");
        assert!(Files::create_file(&slot).is_err());
    }

    /// A member that exits on its own: its row names the exit status and its
    /// last stderr line, its inbox closes, and
    /// its private directory is removed.
    #[cfg(unix)]
    #[ignore = "real processes; weekly and release, single-threaded"]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_started_member_that_exits_reports_its_status_and_leaves_nothing_behind() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let repo = root.path().join("workspace");
        std::fs::create_dir(&repo).unwrap();
        let writes = newt_core::Scope::only([repo.to_str().unwrap().to_owned()]);
        let session = newt_core::Caveats {
            fs_write: newt_core::Scope::none(),
            ..newt_core::Caveats::top()
        };
        let files = Files::create_in(&root.path().join("operator"), &writes, &session).unwrap();
        let dir = files.dir.path().to_path_buf();
        // A stub child: it ignores the arguments `start` passes.
        let stub = root.path().join("newt");
        std::fs::write(&stub, "#!/bin/sh\necho 'error: boom' >&2\nexit 3\n").unwrap();
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        let host = FlockHost {
            dir: repo.clone(),
            newt: stub,
            runtime: tokio::runtime::Handle::current(),
        };
        let roster =
            newt_core::agentic::roster::Roster::new(std::sync::Arc::new(|| Duration::ZERO));
        let member = roster.start("flock:a", None, "working");
        let authority = MemberAuthority {
            caveats: session.clone(),
            tools: vec![],
            destination: "d".into(),
            route: newt_core::config::BackendOverride::default(),
        };
        let inbox = host.start(files, member, &authority).unwrap();
        tokio::time::timeout(newt_core::test_guard::HANG_GUARD, inbox.closed())
            .await
            .expect("the member's inbox did not close");
        let started = std::time::Instant::now();
        while dir.exists() {
            assert!(
                started.elapsed() < newt_core::test_guard::HANG_GUARD,
                "the member's directory was not removed"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(roster.rows()[0].state, MemberState::Failed);
        assert_eq!(roster.rows()[0].outcome, "exit status: 3: error: boom");
    }

    fn route_flags(route: newt_core::config::BackendOverride) -> Vec<std::ffi::OsString> {
        let authority = MemberAuthority {
            caveats: newt_core::Caveats::top(),
            tools: vec![],
            route,
            destination: "fixture".into(),
        };
        argv(Path::new("/w"), Path::new("operator"), &authority)
            .into_iter()
            .take_while(|arg| arg != "headless")
            .collect()
    }

    #[test]
    fn durable_argv_carries_the_cli_override() {
        let route = newt_core::config::BackendOverride {
            endpoint: Some("http://session.test".into()),
            model: Some("chosen".into()),
            ..Default::default()
        };
        assert_eq!(
            route_flags(route),
            [
                "--backend-endpoint",
                "http://session.test",
                "--backend-model",
                "chosen"
            ]
        );
    }

    #[test]
    fn durable_argv_carries_the_model_adopted_from_the_server() {
        let cfg = newt_core::ResolvedConfig::unrequested(newt_core::Config {
            backends: vec![newt_core::config::BackendConfig {
                name: "session".into(),
                endpoint: "http://session.test".into(),
                ..Default::default()
            }],
            ..Default::default()
        });
        let backend = cfg.backends().next().unwrap();
        assert!(backend.backend.model.is_none());
        let mut route = cfg.member_route(&backend, Some("served".into())).unwrap();
        route.kind = Some(newt_core::BackendKind::Openai);
        route.api = Some(newt_core::OpenAiApi::ChatCompletions);
        assert_eq!(
            route_flags(route),
            [
                "--backend-name",
                "session",
                "--backend-model",
                "served",
                "--backend-kind",
                "openai",
                "--backend-api",
                "chat_completions"
            ]
        );
    }

    #[test]
    fn empty_tool_snapshot_is_an_explicit_empty_member_tools_argument() {
        let authority = MemberAuthority {
            caveats: newt_core::Caveats::top(),
            tools: vec![],
            route: Default::default(),
            destination: "fixture".into(),
        };
        let args = argv(Path::new("/w"), Path::new("operator"), &authority);
        assert!(args
            .windows(2)
            .any(|pair| pair[0] == "--member-tools" && pair[1].is_empty()));
    }

    #[test]
    fn a_durable_member_is_always_the_confined_lane_and_never_the_unconfined() {
        let authority = MemberAuthority {
            caveats: newt_core::ToolPermissions {
                preset: newt_core::PermissionPreset::ReadOnly,
                ..Default::default()
            }
            .to_caveats("/w"),
            tools: vec!["read_file".into(), "list_files".into()],
            route: Default::default(),
            destination: "fixture".into(),
        };
        let dir = Path::new("operator");
        let argv = argv(Path::new("/w"), dir, &authority);
        assert!(argv
            .windows(2)
            .any(|pair| pair[0] == "--member-caveats" && pair[1] == dir.join("caveats.json")));
        assert!(argv
            .windows(2)
            .any(|pair| pair[0] == "--member-tools" && pair[1] == "read_file,list_files"));
        let argv: Vec<_> = argv
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(argv.contains(&"--confined".to_string()));
        assert!(argv.contains(&"--member-durable".to_string()));
        assert!(!argv
            .iter()
            .any(|a| a.contains("unsafe") || a.contains("yolo")));
    }

    #[tokio::test(start_paused = true)]
    async fn delivery_writes_the_message_then_one_lifeline_byte_and_waits_for_the_answer() {
        use tokio::io::AsyncReadExt;
        let roster =
            newt_core::agentic::roster::Roster::new(std::sync::Arc::new(|| Duration::ZERO));
        let member = roster.start("flock:a", None, "working");
        let log = member.log_handle();
        let (inbox_tx, inbox) = unbounded_channel();
        let (answered_tx, answered) = unbounded_channel();
        let (close, closed) = tokio::sync::watch::channel(false);
        let (lifeline, mut reader) = tokio::io::duplex(64);
        let (sink, write) = message_sink();
        let task = tokio::spawn(deliver(inbox, answered, lifeline, closed, write, log));

        inbox_tx.send(Delivery::test_message("m1")).unwrap();
        tokio::time::sleep(Duration::from_millis(1)).await;
        assert_eq!(sink.lock().unwrap().clone(), ["m1".to_string()]);
        let mut byte = [0u8; 1];
        assert_eq!(reader.read(&mut byte).await.unwrap(), 1);
        assert_eq!(&byte, b"\n");
        assert_eq!(roster.rows()[0].activity, "working on a message");

        answered_tx.send(MemberEnd::default()).unwrap();
        tokio::time::sleep(Duration::from_millis(1)).await;
        assert_eq!(roster.rows()[0].activity, "waiting for a message");

        close.send(true).unwrap();
        tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .expect("delivery stops when the lifeline closes")
            .unwrap();
        let mut rest = Vec::new();
        reader.read_to_end(&mut rest).await.unwrap();
        assert!(rest.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn a_stop_mid_wait_closes_the_lifeline() {
        use tokio::io::AsyncReadExt;
        let roster =
            newt_core::agentic::roster::Roster::new(std::sync::Arc::new(|| Duration::ZERO));
        let member = roster.start("flock:a", None, "working");
        let log = member.log_handle();
        let (inbox_tx, inbox) = unbounded_channel();
        let (_answered_tx, answered) = unbounded_channel::<MemberEnd>();
        let (close, closed) = tokio::sync::watch::channel(false);
        let (lifeline, mut reader) = tokio::io::duplex(64);
        let (sink, write) = message_sink();
        let task = tokio::spawn(deliver(inbox, answered, lifeline, closed, write, log));

        inbox_tx.send(Delivery::test_message("m1")).unwrap();
        tokio::time::sleep(Duration::from_millis(1)).await;
        // No answer is coming, so delivery still reports it is working on
        // the message and has written it exactly once.
        assert_eq!(roster.rows()[0].activity, "working on a message");
        assert_eq!(sink.lock().unwrap().clone(), ["m1".to_string()]);

        close.send(true).unwrap();
        tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .expect("a stop mid-wait ends delivery")
            .unwrap();
        // Dropping the lifeline is how the child learns to end: one byte
        // handed it, then EOF.
        let mut rest = Vec::new();
        reader.read_to_end(&mut rest).await.unwrap();
        assert_eq!(rest, b"\n");
    }

    #[tokio::test(start_paused = true)]
    async fn two_messages_are_delivered_one_at_a_time_and_answered_in_order() {
        use tokio::io::AsyncReadExt;
        let roster =
            newt_core::agentic::roster::Roster::new(std::sync::Arc::new(|| Duration::ZERO));
        let member = roster.start("flock:a", None, "working");
        let log = member.log_handle();
        let (inbox_tx, inbox) = unbounded_channel();
        let (answered_tx, answered) = unbounded_channel();
        let (close, closed) = tokio::sync::watch::channel(false);
        let (lifeline, mut reader) = tokio::io::duplex(64);
        let (sink, write) = message_sink();
        let task = tokio::spawn(deliver(
            inbox,
            answered,
            lifeline,
            closed,
            write,
            log.clone(),
        ));

        inbox_tx.send(Delivery::test_message("m1")).unwrap();
        inbox_tx.send(Delivery::test_message("m2")).unwrap();
        tokio::time::sleep(Duration::from_millis(1)).await;
        assert_eq!(sink.lock().unwrap().clone(), ["m1".to_string()]);
        let mut byte = [0u8; 1];
        assert_eq!(reader.read(&mut byte).await.unwrap(), 1);

        let mut offset = 0u64;
        let one = format!("{}\n", record("one"));
        absorb(one.as_bytes(), &mut offset, &log, &answered_tx);
        tokio::time::sleep(Duration::from_millis(1)).await;
        assert_eq!(sink.lock().unwrap().clone(), ["m1", "m2"]);
        assert_eq!(reader.read(&mut byte).await.unwrap(), 1);

        let two = format!("{}\n", record("two"));
        absorb(two.as_bytes(), &mut offset, &log, &answered_tx);
        tokio::time::sleep(Duration::from_millis(1)).await;
        let answers: Vec<_> = roster
            .log(member.id())
            .into_iter()
            .filter(|line| line != "── member said ──")
            .collect();
        assert_eq!(answers, ["│ one", "│ two"]);

        close.send(true).unwrap();
        tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .expect("delivery stops when the lifeline closes")
            .unwrap();
    }

    #[test]
    fn absorb_advances_past_complete_lines_and_holds_at_an_unterminated_tail() {
        let roster =
            newt_core::agentic::roster::Roster::new(std::sync::Arc::new(|| Duration::ZERO));
        let member = roster.start("flock:a", None, "working");
        let log = member.log_handle();
        let (answered_tx, mut answered) = unbounded_channel();
        let mut offset = 0u64;
        // Each poll re-reads an unterminated tail from `offset` until its
        // newline arrives, so a tail with no newline is held, not consumed.
        let one = record("one");
        let mut tail = "{\"kind\":\"solve_result\"}\n".to_string();
        tail.push_str(&one);
        tail.push('\n');
        absorb(tail.as_bytes(), &mut offset, &log, &answered_tx);
        assert_eq!(offset as usize, tail.len());
        assert_eq!(answered.try_recv().unwrap().reply, "one");

        // A half-written tail leaves the offset where it was.
        absorb(record("two").as_bytes(), &mut offset, &log, &answered_tx);
        assert_eq!(offset as usize, tail.len());
        assert_eq!(
            answered.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty)
        );

        // The unterminated tail is read again whole once its newline lands:
        // exactly one answer, shown once.
        let mut rest = record("two");
        rest.push('\n');
        absorb(rest.as_bytes(), &mut offset, &log, &answered_tx);
        let answers: Vec<_> = roster
            .log(member.id())
            .into_iter()
            .filter(|line| line != "── member said ──")
            .collect();
        assert_eq!(answers, ["│ one", "│ two"]);
        assert_eq!(answered.try_recv().unwrap().reply, "two");
        assert_eq!(
            answered.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty)
        );
    }

    /// A new member's storage sweep removes a `flock-*` directory whose owner
    /// died (no live lock), while leaving a still-owned one alone. Real
    /// filesystem: the sweep and the lock are kernel-level, so this grounds
    /// the mocked behaviour the other `Files` tests assume.
    #[cfg(unix)]
    #[test]
    #[ignore = "real filesystem; weekly and release, single-threaded"]
    fn a_new_member_sweeps_flock_dirs_whose_owner_is_gone() {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        let root = tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let parent = root.path().join("operator");
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&parent)
            .unwrap();
        let writes =
            newt_core::Scope::only([root.path().join("workspace").to_str().unwrap().to_owned()]);
        let handed = newt_core::Caveats::top();

        // A stale dir whose owner is gone: no lock held, so it is swept.
        let stale = parent.join("flock-stale");
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&stale)
            .unwrap();
        std::fs::write(stale.join("message"), "stale").unwrap();

        // A live member holds its dir's lock for the length of `files`; its
        // first sweep already removes the stale dir.
        let files = Files::create_in(&parent, &writes, &handed).unwrap();
        let live = files.dir.path().to_path_buf();
        assert!(
            !stale.exists(),
            "the first member's sweep kept the stale dir"
        );

        // A second member's sweep leaves the live member's dir, removes nothing else.
        let _again = Files::create_in(&parent, &writes, &handed).unwrap();
        assert!(live.is_dir(), "a live member's dir was swept");

        // A symlink named like a dir is never followed, never removed. Its
        // target is a dir outside `parent` that nothing locks, so surviving
        // the sweep proves the link was not followed (following it would drag
        // the target in and delete it).
        let elsewhere = root.path().join("elsewhere");
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&elsewhere)
            .unwrap();
        let link = parent.join("flock-link");
        std::os::unix::fs::symlink(&elsewhere, &link).unwrap();
        let _once_more = Files::create_in(&parent, &writes, &handed).unwrap();
        assert!(link.symlink_metadata().is_ok(), "a symlink was swept");
        assert!(elsewhere.is_dir(), "the symlink's target was swept");
    }

    #[tokio::test]
    async fn a_failed_message_write_is_shown_on_the_members_row() {
        let roster =
            newt_core::agentic::roster::Roster::new(std::sync::Arc::new(|| Duration::ZERO));
        let member = roster.start("flock:a", None, "working");
        let log = member.log_handle();
        let (inbox_tx, inbox) = unbounded_channel();
        let (_answered_tx, answered) = unbounded_channel::<MemberEnd>();
        let (_close, closed) = tokio::sync::watch::channel(false);
        let (lifeline, _reader) = tokio::io::duplex(64);
        let write = |_text: &str| Err(std::io::Error::other("disk full"));

        inbox_tx.send(Delivery::test_message("m1")).unwrap();
        deliver(inbox, answered, lifeline, closed, write, log).await;

        let activity = &roster.rows()[0].activity;
        assert!(activity.contains("could not deliver"), "{activity}");
        assert!(activity.contains("disk full"), "{activity}");
    }

    #[tokio::test]
    async fn a_broken_lifeline_is_shown_on_the_members_row() {
        let roster =
            newt_core::agentic::roster::Roster::new(std::sync::Arc::new(|| Duration::ZERO));
        let member = roster.start("flock:a", None, "working");
        let log = member.log_handle();
        let (inbox_tx, inbox) = unbounded_channel();
        let (_answered_tx, answered) = unbounded_channel::<MemberEnd>();
        let (_close, closed) = tokio::sync::watch::channel(false);
        let (lifeline, reader) = tokio::io::duplex(64);
        drop(reader);
        let (_sink, write) = message_sink();

        inbox_tx.send(Delivery::test_message("m1")).unwrap();
        deliver(inbox, answered, lifeline, closed, write, log).await;

        let activity = &roster.rows()[0].activity;
        assert!(activity.contains("could not deliver"), "{activity}");
    }

    fn a_member() -> (std::sync::Arc<newt_core::agentic::roster::Roster>, Member) {
        let roster =
            newt_core::agentic::roster::Roster::new(std::sync::Arc::new(|| Duration::ZERO));
        let member = roster.start("coder", None, "a step");
        (roster, member)
    }

    fn heard(tail: &[&str]) -> crate::shepherd_host::Heard {
        let mut heard = crate::shepherd_host::Heard::default();
        heard.tail = tail.iter().map(|line| (*line).to_string()).collect();
        heard
    }

    #[test]
    fn a_stopped_durable_member_ends_as_stopped_not_failed() {
        let (roster, member) = a_member();
        finish(member, Some("stopped by the operator"), None, &heard(&[]));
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
        finish(member, None, Some(status), &heard(&[]));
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
        let said = heard(&["warning: deprecated flag"]);
        finish(
            member,
            None,
            Some(std::process::ExitStatus::from_raw(9)),
            &said,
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
        let said = heard(&[&"e".repeat(20_000)]);
        finish(
            member,
            None,
            Some(std::process::ExitStatus::from_raw(1 << 8)),
            &said,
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
        let said = heard(&["error: http://10.0.0.1:8080/v1 refused"]);
        finish(
            member,
            None,
            Some(std::process::ExitStatus::from_raw(1 << 8)),
            &said,
        );
        assert_eq!(
            roster.rows()[0].outcome,
            "exit status: 1: error: [endpoint omitted] refused"
        );

        // No status, nothing heard: a plain fallback.
        let (roster, member) = a_member();
        finish(member, None, None, &heard(&[]));
        assert_eq!(
            roster.rows()[0].outcome,
            "no exit status: the process exited"
        );

        // No status, only blank lines: the same fallback.
        let (roster, member) = a_member();
        let said = heard(&["  "]);
        finish(member, None, None, &said);
        assert_eq!(
            roster.rows()[0].outcome,
            "no exit status: the process exited"
        );
    }

    #[test]
    fn a_durable_member_with_no_exit_status_reports_its_last_line() {
        let (roster, member) = a_member();
        finish(member, None, None, &heard(&["error: backend refused"]));
        assert_eq!(
            roster.rows()[0].outcome,
            "no exit status: error: backend refused"
        );
    }
}
