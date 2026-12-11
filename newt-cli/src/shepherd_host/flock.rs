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

use newt_core::agentic::flock::{FlockLauncher, MemberAuthority};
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
        let mut private = tempfile::Builder::new();
        private.prefix("flock-");
        #[cfg(unix)]
        private.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700));
        let dir = private.tempdir_in(parent)?;
        trust_check(dir.path(), &trust).map_err(storage_trust_error)?;
        let message = Self::create_file(&dir.path().join("message"))?;
        let policy = Self::create_file(&dir.path().join("caveats.json"))?;
        serde_json::to_writer(policy, handed)?;
        Ok(Self { dir, message })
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

fn storage_trust_message(hints: &[TrustHint]) -> String {
    let paths = hints
        .iter()
        .map(|hint| newt_core::mcp::shell_quote_arg(&hint.path.to_string_lossy()))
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
async fn deliver(
    mut inbox: UnboundedReceiver<String>,
    mut answered: UnboundedReceiver<()>,
    mut stdin: tokio::process::ChildStdin,
    mut close: tokio::sync::watch::Receiver<bool>,
    mut message: std::fs::File,
    log: MemberLog,
) {
    loop {
        let text = tokio::select! {
            text = inbox.recv() => match text { Some(text) => text, None => break },
            _ = close.wait_for(|closed| *closed) => break,
        };
        if write_message(&mut message, &text).is_err() || stdin.write_all(b"\n").await.is_err() {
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

fn show_answer(log: &MemberLog, answer: &MemberEnd) {
    match &answer.error {
        Some(error) => log.say(&format!("(the turn failed: {error})\n{}", answer.reply)),
        None => log.say(&answer.reply),
    }
}

/// Read the trace for answers and show each on the member's row.
async fn read_answers(trace: PathBuf, log: MemberLog, answered: UnboundedSender<()>) {
    let mut offset = 0u64;
    loop {
        tokio::time::sleep(ANSWER_POLL).await;
        let Some(tail) = read_from(&trace, offset).await else {
            continue;
        };
        let (fresh, consumed) = new_answers(&tail);
        offset += consumed as u64;
        for answer in fresh {
            show_answer(&log, &answer);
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
}

impl FlockLauncher for FlockHost {
    fn launch(
        &self,
        _name: &str,
        mut member: Member,
        authority: &MemberAuthority,
    ) -> Result<UnboundedSender<String>, String> {
        let files = Files::create(&self.dir, &authority.caveats).map_err(|e| e.to_string())?;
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
            let delivery = tokio::spawn(deliver(
                inbox,
                answered,
                stdin,
                closed,
                files.message,
                log.clone(),
            ));
            let answers = tokio::spawn(read_answers(
                files.dir.path().join("trace"),
                log,
                answered_tx,
            ));
            let (ended_early, heard) =
                supervise(stderr, &mut process, &mut member, NO_DEADLINE).await;
            delivery.abort();
            answers.abort();
            finish(member, ended_early, &heard);
            drop(files.dir);
        });
        Ok(inbox_tx)
    }
}

pub(super) fn finish(member: Member, ended_early: Option<&str>, heard: &super::Heard) {
    if ended_early.is_some() {
        member.finish(MemberState::Stopped, "stopped");
        return;
    }
    let last = heard
        .tail
        .iter()
        .rfind(|line| !line.trim().is_empty())
        .map_or("the process exited", String::as_str);
    member.finish(MemberState::Failed, &redact_seat_diagnostic(last));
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
}
