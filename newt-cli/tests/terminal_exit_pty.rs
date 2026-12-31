//! Real-resource grounding for the mocked terminal-guard/drop-order tests.
//!
//! Run: `cargo test -p newt-agent --test terminal_exit_pty`.
//! Also run with `--no-default-features` to cover the compiled lean morphology.
//! `NEWT_TERMINAL_EXIT_TEST_BIN` optionally selects an already-built binary for
//! focused before/after diagnosis; requested surface checks still apply.
//!
//! Unlike guard-only tests, these run actual CLI startup, input, an optional
//! mocked provider turn, and the operator's `/exit`. The PTY/process are real;
//! only inference is mocked. Full termios equality grounds the save/restore
//! contract: canonical input plus echo alone cannot prove that signals or
//! newline/output processing were restored. A nondefault baseline must be
//! preserved too, not silently replaced with "sane" terminal defaults.

#![cfg(unix)]

mod common;
#[path = "terminal_exit_pty/replay.rs"]
mod replay;
#[cfg(all(target_os = "linux", feature = "rich-tui"))]
#[path = "terminal_exit_pty/scoped/mod.rs"]
mod scoped;

use std::path::PathBuf;
use std::time::Duration;

use serde_json::json;
use tests_pty::Pty;
use tokio::process::Command;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

const BUDGET: Duration = Duration::from_secs(30);
const MODEL: &str = "terminal-exit-fixture";
const PROMPT: &str = "What is two plus two? Give a short answer.";
const ANSWER: &str = "The answer is four. TERM_EXIT_ANSWER.";
const LEAN_READY: &str = "TERM_EXIT_READY> ";
// TurnMetrics::display_line for the provider turn, priced by the fixture's
// `[pricing.overrides]` rate ($1 per 1k tokens each way). The turn sends one
// generation request (the accepted answer is not reissued for display, #2372)
// reporting 32 in / 12 out, so the per-attempt totals are 32 in / 12 out and the
// price is $0.044 (#2313). The line only reads this way when the TUI passes its
// per-turn attempt ledger AND prices those totals: without the ledger it reads
// "cost unknown". Independent of elapsed time.
const TURN_METRICS: &str = " 32 in / 12 out · ~$0.0440";

#[derive(Clone, Copy, Debug)]
enum Surface {
    Lean,
    ExplicitStream,
    Dumb,
    Short,
    #[cfg(feature = "rich-tui")]
    RichPerTurn,
    #[cfg(feature = "rich-tui")]
    Cockpit,
}

const SURFACES: &[Surface] = &[
    Surface::Lean,
    #[cfg(feature = "rich-tui")]
    Surface::RichPerTurn,
    #[cfg(feature = "rich-tui")]
    Surface::Cockpit,
];

impl Surface {
    fn configure(self, cmd: &mut Command) {
        match self {
            Self::Lean => {
                cmd.env("NEWT_FOOTER", "off").env("NEWT_NO_COCKPIT", "1");
            }
            Self::ExplicitStream => {
                cmd.env("NEWT_FOOTER", "on")
                    .env("NEWT_TUI_PRESENTATION", "stream");
            }
            Self::Dumb | Self::Short => {
                cmd.env("NEWT_FOOTER", "on");
                #[cfg(feature = "rich-tui")]
                cmd.arg("--splash");
                if matches!(self, Self::Dumb) {
                    cmd.env("TERM", "dumb");
                }
            }
            #[cfg(feature = "rich-tui")]
            Self::RichPerTurn => {
                cmd.env("NEWT_FOOTER", "on").env("NEWT_NO_COCKPIT", "1");
            }
            #[cfg(feature = "rich-tui")]
            Self::Cockpit => {
                cmd.env("NEWT_FOOTER", "on").env_remove("NEWT_NO_COCKPIT");
            }
        }
    }

    fn ready_marker(self) -> &'static str {
        match self {
            Self::Lean | Self::ExplicitStream | Self::Dumb | Self::Short => LEAN_READY,
            #[cfg(feature = "rich-tui")]
            // The classic editor exists only between turns. In the cockpit
            // this hint follows the turn flag, not whether ReadLine is pending:
            // it can coexist with pre/post-turn work and is not an idle receipt.
            Self::RichPerTurn | Self::Cockpit => "^D exit",
        }
    }

    fn assert_selected(self, screen: &str) {
        let cockpit = screen.contains("\x1b[?7l"); // Presenter::open disables wrap.
        assert!(!screen.contains("cockpit unavailable"), "{screen:?}");
        match self {
            Self::Lean | Self::ExplicitStream | Self::Dumb | Self::Short => {
                assert!(
                    screen.contains(LEAN_READY),
                    "lean editor missing: {screen:?}"
                );
                assert!(!cockpit, "lean case selected the cockpit");
                // #1416. A real PTY may still be Stream. Never negotiate keys there.
                for sequence in [
                    "\x1b[?u",
                    "\x1b[c",
                    "\x1b[>1u",
                    "\x1b[<1u",
                    "\x1b[>4;2m",
                    "\x1b[>4;0m",
                ] {
                    assert!(
                        !screen.contains(sequence),
                        "Stream sent {sequence:?}: {screen:?}"
                    );
                }
                assert!(
                    !screen.contains("\x1b[?1049h"),
                    "stream entered the alternate screen"
                );
            }
            #[cfg(feature = "rich-tui")]
            Self::RichPerTurn => {
                assert!(
                    !screen.contains(LEAN_READY),
                    "rich case selected lean input"
                );
                assert!(!cockpit, "per-turn case selected the cockpit");
            }
            #[cfg(feature = "rich-tui")]
            Self::Cockpit => assert!(cockpit, "cockpit never activated: {screen:?}"),
        }
    }
}

struct Answer;

impl Respond for Answer {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let body: serde_json::Value = serde_json::from_slice(&request.body).expect("chat JSON");
        if body["stream"].as_bool().unwrap_or(false) {
            let frame =
                json!({"choices": [{"delta": {"content": ANSWER}, "finish_reason": "stop"}]});
            let usage = json!({"choices": [], "usage": {
                "prompt_tokens": 32, "completion_tokens": 12, "total_tokens": 44
            }});
            ResponseTemplate::new(200).set_body_raw(
                format!("data: {frame}\n\ndata: {usage}\n\ndata: [DONE]\n\n"),
                "text/event-stream",
            )
        } else {
            ResponseTemplate::new(200).set_body_json(json!({
                "model": MODEL,
                "choices": [{
                    "message": {"role": "assistant", "content": ANSWER},
                    "finish_reason": "stop"
                }],
                "usage": {"prompt_tokens": 32, "completion_tokens": 12, "total_tokens": 44}
            }))
        }
    }
}

fn seed_baseline(pty: &Pty, customized: bool) -> tests_pty::TermiosSnapshot {
    let mut baseline = pty.termios_snapshot();
    baseline.local_flags |= libc::ICANON | libc::ECHO | libc::ISIG | libc::IEXTEN;
    baseline.input_flags |= libc::ICRNL;
    baseline.output_flags |= libc::OPOST;
    if customized {
        // The partial mode a prior force-terminated raw-mode owner can leave.
        // An orderly successor must restore what it inherited, not "repair"
        // the operator's settings. Also change a control character explicitly.
        baseline.local_flags &= !(libc::ISIG | libc::IEXTEN);
        baseline.input_flags &= !(libc::ICRNL | libc::IXON);
        baseline.output_flags &= !libc::OPOST;
        baseline.control_chars[libc::VERASE] = 8;
    }
    pty.set_termios_snapshot(&baseline);
    assert_eq!(
        pty.termios_snapshot(),
        baseline,
        "fixture baseline installed"
    );
    baseline
}

fn paste(pty: &Pty, text: &str) {
    pty.type_in(&format!("\x1b[200~{text}\x1b[201~"));
}

fn exercise_rich_resizes(pty: &Pty, pid: u32, screen: &mut String) -> Result<String, String> {
    let mut expected = String::new();
    for cycle in 0..2 {
        let first = format!("TERM_RESIZE_{cycle}_FIRST");
        let middle = format!("TERM_RESIZE_{cycle}_MIDDLE");
        let last = format!("TERM_RESIZE_{cycle}_LAST");
        // Bracketed paste grows the draft without submitting any of its lines.
        expected = format!("{first}\n{middle}\n{last}");
        paste(pty, &expected);
        let grew = pty.wait_for_screen(&last, BUDGET);
        screen.push_str(&pty.screen());
        if !grew {
            return Err(format!(
                "cycle {cycle}: multiline input marker never appeared"
            ));
        }

        // Each resize gets a NEW input marker, so output from a prior frame
        // cannot satisfy this barrier. Raw bytes prove input responsiveness,
        // not clipping or erasure; the backend later proves draft preservation.
        for (step, (rows, cols)) in [(3, 80), (50, 200)].into_iter().enumerate() {
            pty.resize(rows, cols);
            tests_pty::signal_winch(pid);
            let suffix = format!("__C{cycle}R{step}__");
            paste(pty, &suffix);
            expected.push_str(&suffix);
            let accepted = pty.wait_for_screen(&suffix, BUDGET);
            screen.push_str(&pty.screen());
            if !accepted {
                return Err(format!(
                    "cycle {cycle}: fresh input marker missing after resize to {cols}x{rows}"
                ));
            }
        }

        // Clear only the first draft. The second remains intact for Enter;
        // backend capture must contain it exactly and never contain cycle 0.
        if cycle == 0 {
            pty.type_in("\x03");
            let cleared = pty.wait_for_screen_after("Ctrl-C to interrupt", "^D exit", BUDGET);
            screen.push_str(&pty.screen());
            if !cleared {
                return Err("cleared draft never returned to the input hint".to_string());
            }
        }
        if !pty.is_raw() {
            return Err(format!(
                "cycle {cycle}: editor released raw mode while still mounted"
            ));
        }
    }
    Ok(expected)
}

async fn provider_fixture() -> (MockServer, tempfile::TempDir, PathBuf) {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "object": "list", "data": [{"id": MODEL, "object": "model"}]
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(Answer)
        .mount(&server)
        .await;

    let root = common::isolated_root();
    let config_dir = root.path().join(".newt");
    std::fs::create_dir(&config_dir).expect("isolated config dir");
    let config = config_dir.join("config.toml");
    std::fs::write(
        &config,
        format!(
            r#"default_backend = "terminal-fixture"

[[backends]]
name = "terminal-fixture"
endpoint = "{}"
model = "{MODEL}"
kind = "openai"

[pricing.overrides.{MODEL}]
input_usd_per_1k = 1.0
output_usd_per_1k = 1.0

[tui.permissions]
preset = "read_only"
prompt = false
extra_exec = []
net = []
"#,
            server.uri()
        ),
    )
    .expect("isolated config");

    (server, root, config)
}

/// Ground the dock command and scope tests in a real session. Showing the
/// client identity must leave the terminal idle, and a disabled or ephemeral
/// host must refuse sharing before opening an endpoint.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(terminal_exit_pty)]
async fn dock_controls_do_not_start_an_implicit_connection() {
    let (_server, root, config) = provider_fixture().await;
    let result = common::newt_at(root.path())
        .timeout(BUDGET)
        .env("NEWT_NO_MODEL_PULL", "1")
        .args(["--plain", "--no-splash", "--ephemeral", "--config"])
        .arg(config)
        .write_stdin(concat!(
            "/dock disable\n/dock server\n/dock status\n/dock enable\n",
            "/dock server\n/dock client\n/dock status\n/dock send hello\n/exit\n"
        ))
        .assert()
        .success();
    let out = String::from_utf8_lossy(&result.get_output().stdout);
    #[cfg(not(feature = "mesh"))]
    assert_eq!(out.matches("--features mesh").count(), 4, "{out}");
    #[cfg(feature = "mesh")]
    for expected in [
        "docking disabled",
        "sharing requires a saved session",
        "client words:",
        "Agent Mesh idle",
        "first connect using",
    ] {
        assert_eq!(out.matches(expected).count(), 1, "{out}");
    }
    assert!(
        !out.contains("server key:") && !out.contains(ANSWER),
        "{out}"
    );
}

/// #3794. Run the real chat loop with a real pipe, both with and without
/// --plain. Long input is echoed once. No Rich TUI projection may leak
/// into a log, including the disclosure handle on the third wrapped row.
/// #1408. Completing the turn used to erase a row even when the pipe
/// received no activity cue. A captured reply must stay plain text.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(terminal_exit_pty)]
async fn piped_chat_keeps_one_prompt_one_answer_and_no_preview() {
    use std::process::Stdio;
    use tokio::io::AsyncWriteExt;
    for (plain, mono) in [(true, false), (false, false), (false, true)] {
        let (_server, root, config) = provider_fixture().await;
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_newt"));
        common::isolate(&mut cmd, root.path());
        if plain {
            cmd.arg("--plain");
        }
        if mono {
            cmd.arg("--mono");
        }
        let mut child = cmd
            .args(["--no-splash", "--no-prompt-for-permissions"])
            .arg("--config")
            .arg(config)
            .env("TERM", "xterm-256color")
            .env("NEWT_NO_MODEL_PULL", "1")
            .env("NEWT_PROMPT", LEAN_READY)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let line = format!(
            "START_MARKER  {}  {PROMPT}  END_MARKER",
            "context ".repeat(55)
        );
        child
            .stdin
            .take()
            .unwrap()
            .write_all(format!("{line}\n/exit\n").as_bytes())
            .await
            .unwrap();
        let out = tokio::time::timeout(BUDGET, child.wait_with_output())
            .await
            .unwrap()
            .unwrap();
        assert!(
            out.status.success(),
            "{:?}",
            String::from_utf8_lossy(&out.stderr)
        );
        let text = String::from_utf8(out.stdout).unwrap();
        // #1408. Pin the exact lean echoes including the space and LF.
        // Other output contains paths, versions and elapsed time.
        for value in [line.as_str(), "/exit"] {
            let echo = format!("{LEAN_READY}{value}\n");
            assert_eq!(text.matches(echo.as_str()).count(), 1, "{text:?}");
        }
        for expected in ["START_MARKER", "END_MARKER", "TERM_EXIT_ANSWER."] {
            assert_eq!(text.matches(expected).count(), 1, "{text}");
        }
        for excluded in [
            "newt --resume ",
            "\x1b[K",
            "\x1b[0K",
            "F6 history",
            "F7 plan",
            "Session ready",
            " more\n",
            "▸ more...",
            "> more...",
            "▾ less...",
            "v less...",
            "input disabled",
        ] {
            assert!(!text.contains(excluded), "{text}");
        }
    }
}

fn terminal_command(
    surface: Surface,
    root: &std::path::Path,
    config: &std::path::Path,
    pty: &Pty,
) -> Command {
    let binary = std::env::var_os("NEWT_TERMINAL_EXIT_TEST_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_newt")));
    let mut cmd = Command::new(binary);
    // The hermetic setup (#2665) starts from a cleared environment: no
    // ambient helper/reporting connection, proxy, permission bypass or input
    // mode reaches the child. Child-only; sibling tests keep their environment.
    common::isolate(&mut cmd, root);
    cmd.arg("--no-splash")
        .arg("--config")
        .arg(config)
        .env("NEWT_DISABLE_OCAP", "0")
        .env("NEWT_FULL_ACCESS", "0")
        .env("NEWT_EDIT_MODE", "emacs")
        .env("NEWT_NO_MODEL_PULL", "1")
        .env("NEWT_PROMPT", LEAN_READY)
        .env("TERM", "xterm-256color")
        .stdin(pty.slave_stdio())
        .stdout(pty.slave_stdio())
        .stderr(pty.slave_stdio())
        .kill_on_drop(true);
    surface.configure(&mut cmd);
    cmd
}

// Always reap, including timeout cases. A killed child never proves clean exit.
async fn wait_for_exit(
    mut child: tokio::process::Child,
    requested: bool,
) -> Option<std::process::ExitStatus> {
    if requested {
        if let Ok(Ok(status)) = tokio::time::timeout(BUDGET, child.wait()).await {
            return Some(status);
        }
    }
    let _ = child.start_kill();
    tokio::time::timeout(BUDGET, child.wait())
        .await
        .expect("stalled fixture child did not reap within its budget")
        .expect("reap stalled fixture child");
    None
}

/// #2960. The active workspace panel used to show the launcher's writable
/// workspace and commands even after the operator switched to Review.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(terminal_exit_pty)]
async fn workspace_shows_the_review_preset_without_changing_the_next_launch() {
    let (_server, root, config) = provider_fixture().await;
    let writable = std::fs::read_to_string(&config)
        .unwrap()
        .replace("preset = \"read_only\"", "preset = \"workspace_dev\"");
    std::fs::write(&config, &writable).unwrap();
    // Keep the protected operator settings outside the writable project.
    let project = root.path().join("project");
    std::fs::create_dir(&project).unwrap();
    let pty = Pty::open();
    pty.resize(70, 170);
    let child = terminal_command(Surface::Lean, root.path(), &config, &pty)
        .current_dir(project)
        .env("NEWT_NO_PROMPT_FOR_PERMISSIONS", "1")
        .args(["--plain", "--ephemeral"])
        .spawn()
        .unwrap();
    let started = pty.wait_for_screen(LEAN_READY, BUDGET);
    if started {
        pty.type_in("/settings caveats review\r");
    }
    let switched = started && pty.wait_for_screen_after("Preset ID", LEAN_READY, BUDGET);
    if switched {
        pty.type_in("/workspace\r");
    }
    let ready = switched && pty.wait_for_screen_after("Active this session:", "Cancel", BUDGET);
    if ready {
        pty.type_in("0\r");
    }
    let cancelled =
        ready && pty.wait_for_screen_after("Workspace settings cancelled", LEAN_READY, BUDGET);
    if cancelled {
        pty.type_in("/exit\r");
    }
    let status = wait_for_exit(child, cancelled).await;
    let screen = pty.screen_when_finished(status.is_some());
    assert!(status.is_some_and(|s| s.success()), "{screen}");
    let (_, panel) = screen.split_once("Active this session:").unwrap();
    let (active, _) = panel.split_once("Selected workspace:").unwrap();
    assert!(active.contains("Write: None."), "{active}");
    assert!(active.contains("Commands: none"), "{active}");
    assert_eq!(std::fs::read_to_string(config).unwrap(), writable);
}

/// Ground the startup gate with real MCP discovery. Even a skipped server
/// ended the interruptible turn early, leaving the prompt disabled forever.
#[cfg(feature = "rich-tui")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(terminal_exit_pty)]
async fn skipped_mcp_server_allows_ready_prompt_and_ctrl_d() {
    let (_server, root, config) = provider_fixture().await;
    std::fs::write(
        root.path().join(".mcp.json"),
        r#"{"mcpServers":{"startup-probe":{"command":"never-run-this-fixture"}}}"#,
    )
    .unwrap();
    let pty = Pty::open_with_cursor_reply(1, 1);
    let baseline = seed_baseline(&pty, false);
    let child = terminal_command(Surface::Cockpit, root.path(), &config, &pty)
        .args(["--ephemeral", "--no-prompt-for-permissions"])
        .spawn()
        .unwrap();
    let ready = pty.wait_for_screen(Surface::Cockpit.ready_marker(), BUDGET);
    let mut screen = pty.screen();
    if ready {
        // Open Initialization to prove this launch actually ran MCP setup.
        pty.type_in("\x1b[17~\x1b[C");
    }
    let skipped = ready && pty.wait_for_screen_after("startup-probe", "skipped", BUDGET);
    if skipped {
        pty.type_in("\x1b[17~\x04");
    }
    let status = wait_for_exit(child, skipped).await;
    let restored = pty.termios_snapshot();
    screen.push_str(&pty.screen_to_eof());
    assert!(
        status.is_some_and(|s| s.success()),
        "ready={ready}, skipped={skipped}, exit={status:?}: {screen:?}"
    );
    assert!(!screen.contains("Startup failed"), "{screen:?}");
    assert!(!screen.contains("newt --resume "), "{screen:?}");
    Surface::Cockpit.assert_selected(&screen);
    assert_eq!(restored, baseline);
}

/// Ground the in-memory resume resolver and branch hint in real CLI launches.
/// Changing branches during a turn must not move the conversation's scope.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(terminal_exit_pty)]
async fn exit_command_reopens_the_active_conversation() {
    let (_server, root, config) = provider_fixture().await;
    let git_dir = root.path().join(".git");
    std::fs::create_dir_all(&git_dir).unwrap();
    let head = git_dir.join("HEAD");
    std::fs::write(&head, "ref: refs/heads/original\n").unwrap();
    std::fs::write(
        git_dir.join("config"),
        "[remote \"origin\"]\nurl = https://example.invalid/sample.git\n",
    )
    .unwrap();
    let store =
        newt_core::ConversationStore::new(root.path().join(".newt"), root.path(), 0).unwrap();
    let id = store.create("Earlier work", None).unwrap();
    store.append_turn(&id, "Question", "RESUME_MARKER").unwrap();
    store.create("Later work", None).unwrap();

    let mut args = Vec::<String>::new();
    for _ in 0..2 {
        let pty = Pty::open();
        let child = terminal_command(Surface::Lean, root.path(), &config, &pty)
            .arg("--no-prompt-for-permissions")
            .args(&args)
            .spawn()
            .unwrap();
        if args.is_empty() && pty.wait_for_screen(LEAN_READY, BUDGET) {
            pty.type_in("/resume Earlier work\r");
        }
        let ready = pty.wait_for_screen_after("RESUME_MARKER", LEAN_READY, BUDGET);
        let mut screen = pty.screen();
        if ready {
            if args.is_empty() {
                std::fs::write(&head, "ref: refs/heads/next\n").unwrap();
            }
            pty.type_in("\x04");
        }
        let status = wait_for_exit(child, ready).await;
        screen.push_str(&pty.screen_to_eof());
        assert!(status.is_some_and(|s| s.success()), "{screen:?}");
        let command = screen.trim_end().lines().last().unwrap().trim();
        assert_eq!(command, format!("newt --resume {id} code ."));
        if args.is_empty() {
            assert!(screen.contains("branch \"original\""), "{screen:?}");
            let other = Pty::open();
            let failed = terminal_command(Surface::Lean, root.path(), &config, &other)
                .args(command.split_whitespace().skip(1))
                .spawn()
                .unwrap();
            let status = wait_for_exit(failed, true).await;
            let message = other.screen_to_eof();
            assert!(status.is_some_and(|s| !s.success()), "{message:?}");
            assert!(message.contains("branch where you started"), "{message:?}");
            assert!(!message.contains("RESUME_MARKER"));
            std::fs::write(&head, "ref: refs/heads/original\n").unwrap();
        }
        args = command
            .split_whitespace()
            .skip(1)
            .map(String::from)
            .collect();
    }
}

/// Ground terminal restoration and the saved conversation ID on every surface.
async fn run_case(surface: Surface, customized: bool, provider_turn: bool, resize_editor: bool) {
    let (server, root, config) = provider_fixture().await;
    let pty = if resize_editor {
        // Resize rebuilds the inline viewport and asks for the cursor again.
        // Supply the terminal half of that protocol while testing input and
        // draft preservation. This fixture does not assert screen geometry.
        Pty::open_with_cursor_reply(1, 1)
    } else {
        Pty::open()
    };
    let baseline = seed_baseline(&pty, customized);
    if matches!(surface, Surface::Short) {
        pty.resize(4, 80);
    }
    let mut cmd = terminal_command(surface, root.path(), &config, &pty);
    cmd.arg("--no-prompt-for-permissions");
    // Classic and lean surfaces must ignore even a missing cockpit layout.
    let layout = root.path().join("session.yaml");
    if customized {
        cmd.env("NEWT_TUI_LAYOUT", &layout);
    }
    #[cfg(feature = "rich-tui")]
    if customized && matches!(surface, Surface::Cockpit) {
        let template = include_str!("../../newt-tui/assets/session.yaml");
        std::fs::write(&layout, template.replace("label: Newt", "label: Opening")).unwrap();
    }
    let child = cmd.spawn().expect("spawn real CLI on the owned PTY");
    // Command retains its reusable Stdio handles after spawn. Drop those
    // parent-side slave duplicates so child exit can produce real PTY EOF.
    drop(cmd);

    // Wait for painted input, not a guessed startup delay. The non-resize cases
    // keep a quiet PTY to exercise the bounded cursor-query fallback separately.
    let ready = pty.wait_for_screen(surface.ready_marker(), BUDGET);
    let mut screen = pty.screen();
    let resized = if ready && resize_editor {
        exercise_rich_resizes(
            &pty,
            child.id().expect("running CLI has a pid"),
            &mut screen,
        )
    } else {
        Ok(PROMPT.to_string())
    };
    let mut answered = !provider_turn;
    let mut metrics_complete = !provider_turn;
    let mut ready_after_answer = !provider_turn;
    if ready && resized.is_ok() {
        if provider_turn {
            if resize_editor {
                pty.type_in("\r");
            } else if layout.exists() {
                // The prefix and redraw key must neither edit nor submit the
                // draft. The provider count and exact prompt below check both.
                pty.type_in(PROMPT);
                let edited = std::fs::read_to_string(&layout)
                    .unwrap()
                    // #3806. Startup output can already have moved the
                    // scrolling logo into history. Pin the new label so the
                    // reload is visible without rewriting the launch marker.
                    .replace("pin: scroll", "pin: on_reach")
                    .replace("Opening", "Revised");
                std::fs::write(&layout, edited).unwrap();
                pty.type_in("\x00l");
                pty.wait_for_screen("Revised", BUDGET);
                screen.push_str(&pty.screen());
                pty.type_in("\r");
            } else {
                pty.type_in(&format!("{PROMPT}\r"));
            }
            answered = pty.wait_for_screen("TERM_EXIT_ANSWER.", BUDGET);
            if answered {
                // Streamed ANSWER can precede provider completion and memory
                // sync. The flushed final metrics follow that post-turn work.
                // Keep peeking so same/split-drain markers are never discarded.
                metrics_complete =
                    pty.wait_for_screen_after("TERM_EXIT_ANSWER.", TURN_METRICS, BUDGET);
                if metrics_complete {
                    ready_after_answer = match surface {
                        #[cfg(feature = "rich-tui")]
                        // A complete Line is queued until ReadLine if needed.
                        // Unlike Ctrl-D, literal /exit cannot be dropped here.
                        Surface::Cockpit => true,
                        _ => {
                            pty.wait_for_screen_after(TURN_METRICS, surface.ready_marker(), BUDGET)
                        }
                    };
                }
            }
            screen.push_str(&pty.screen());
        }
        // Classic surfaces require a fresh editor after final metrics. The
        // cockpit stays mounted and queues this complete Line until ReadLine;
        // neither a mode hint nor Ctrl-D is used as its idle synchronization.
        if ready_after_answer {
            // Typing a leading slash opens the rich palette, where the first
            // Enter completes rather than submits. Paste the complete command
            // so Enter is a submission, just as an operator's full-line paste.
            match surface {
                Surface::Lean | Surface::ExplicitStream | Surface::Dumb | Surface::Short => {
                    pty.type_in("/exit\r");
                }
                #[cfg(feature = "rich-tui")]
                Surface::RichPerTurn | Surface::Cockpit => {
                    pty.type_in("\x1b[200~/exit\x1b[201~\r");
                }
            }
        }
    }

    let status = wait_for_exit(child, ready && resized.is_ok() && ready_after_answer).await;
    let restored = pty.termios_snapshot();
    screen.push_str(&pty.screen_to_eof());
    let case = format!(
        "{surface:?}, customized={customized}, provider_turn={provider_turn}, resize_editor={resize_editor}"
    );
    assert!(ready, "{case}: editor never became ready: {screen:?}");
    assert!(resized.is_ok(), "{case}: {resized:?}: {screen:?}");
    assert!(answered, "{case}: mocked answer never appeared: {screen:?}");
    assert!(
        metrics_complete,
        "{case}: final turn metrics never followed the answer: {screen:?}"
    );
    assert!(
        ready_after_answer,
        "{case}: no post-turn exit boundary (fresh editor for classic surfaces): {screen:?}"
    );
    let status = status.unwrap_or_else(|| {
        panic!("{case}: CLI did not exit within its bounded budget: {screen:?}")
    });
    assert!(status.success(), "{case}: CLI exited {status}: {screen:?}");
    surface.assert_selected(&screen);
    if layout.exists() {
        assert!(
            screen.contains("Opening"),
            "{case}: layout not loaded: {screen:?}"
        );
        if provider_turn {
            assert!(
                screen.contains("Revised"),
                "{case}: layout not reloaded: {screen:?}"
            );
        }
    }
    if resize_editor {
        assert!(
            !screen.contains("terminal did not report the cursor position"),
            "{case}: the resize fixture must answer cursor queries: {screen:?}"
        );
    }
    assert_eq!(
        restored, baseline,
        "{case}: /exit changed inherited termios"
    );
    // Ground the resume resolver in real terminal teardown. Only a saved
    // conversation has an ID the next process can actually reopen.
    let store =
        newt_core::ConversationStore::new(root.path().join(".newt"), root.path(), 0).unwrap();
    let saved = store.list().unwrap();
    assert_eq!(saved.len(), usize::from(provider_turn), "{case}");
    if let [conversation] = saved.as_slice() {
        let command = format!("newt --resume {} code .", conversation.id);
        assert!(screen.trim_end().ends_with(&command), "{case}: {screen:?}");
    }
    assert_eq!(
        screen.matches("newt --resume ").count(),
        saved.len(),
        "{case}"
    );

    let requests = server.received_requests().await.expect("captured requests");
    let expected_prompt = resized.expect("resize result checked after reaping the CLI");
    let carries_prompt = |request: &&wiremock::Request| {
        serde_json::from_slice::<serde_json::Value>(&request.body)
            .ok()
            .and_then(|body| body["messages"].as_array().cloned())
            .is_some_and(|messages| {
                messages.iter().any(|message| {
                    message["role"] == "user"
                        && message["content"]
                            .as_str()
                            .is_some_and(|text| text == expected_prompt)
                })
            })
    };
    let saw_prompt = requests.iter().any(|request| carries_prompt(&request));
    // #2313: the metrics line above is priced on the turn's per-attempt
    // totals, and those attempts are exactly the turn's generation requests
    // (one: the answer). The startup capability `ping` is not part of the turn.
    let turn_requests = requests
        .iter()
        .filter(|request| request.url.path() == "/v1/chat/completions")
        .filter(carries_prompt)
        .count();
    assert_eq!(
        turn_requests,
        if provider_turn { 1 } else { 0 },
        "{case}: attempts == the turn's generation requests"
    );
    assert_eq!(
        saw_prompt, provider_turn,
        "{case}: backend must receive the exact submitted draft"
    );
    assert!(
        !requests
            .iter()
            .any(|request| String::from_utf8_lossy(&request.body).contains("TERM_RESIZE_0_")),
        "{case}: the cleared draft reached inference"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(terminal_exit_pty)]
async fn immediate_operator_exit_preserves_full_termios() {
    for &surface in SURFACES {
        for customized in [false, true] {
            run_case(surface, customized, false, false).await;
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(terminal_exit_pty)]
async fn operator_exit_after_a_provider_turn_preserves_full_termios() {
    for &surface in SURFACES {
        for customized in [false, true] {
            run_case(surface, customized, true, false).await;
        }
    }
}

/// #3805. A named Stream override used to fall through to Docked on
/// a full-sized terminal. Force the footer on to check precedence too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(terminal_exit_pty)]
async fn explicit_stream_turn_leaves_a_capable_terminal_unchanged() {
    run_case(Surface::ExplicitStream, true, true, false).await;
}

/// #3805. Forcing a footer used to start a cockpit on a terminal without
/// cursor support or space for the editor. Both still owe a complete turn.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(terminal_exit_pty)]
async fn limited_terminals_use_stream_and_restore_termios() {
    for surface in [Surface::Dumb, Surface::Short] {
        run_case(surface, false, true, false).await;
    }
}

/// Grounds the mocked multiline-editor and idle Ctrl-C tests in the classic
/// driver's actual lease lifecycle. Fresh markers after resizes prove input
/// responsiveness, not visible geometry; backend capture proves the final
/// draft survives exactly and the cleared draft was never submitted.
#[cfg(feature = "rich-tui")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(terminal_exit_pty)]
async fn rich_editor_preserves_draft_through_resizes_and_clear_then_restores_termios() {
    for customized in [false, true] {
        run_case(Surface::RichPerTurn, customized, true, true).await;
    }
}

/// #3660. Grounds the dispatch tests for `/vi`, `/emacs` and `/nano` in the
/// mounted editor: the draft typed behind the command survives the rebuild,
/// and keys that only the new mode understands edit it before it is sent.
#[cfg(feature = "rich-tui")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(terminal_exit_pty)]
async fn editor_shortcuts_keep_the_draft_and_activate_their_bindings() {
    let (server, root, config) = provider_fixture().await;
    let pty = Pty::open();
    pty.resize(50, 160);
    let mut cmd = terminal_command(Surface::Cockpit, root.path(), &config, &pty);
    cmd.arg("--no-prompt-for-permissions");
    let child = cmd.spawn().expect("spawn real CLI on the owned PTY");
    drop(cmd);
    let shows =
        |text: &str| pty.wait_for_grid(BUDGET, |rows| rows.iter().any(|row| row.contains(text)));
    let mut failed = (!shows("] emacs ")).then(|| "startup".to_string());
    // Nano cuts and pastes the line twice. Ctrl-H is help in Emacs but erases
    // a character in Nano, the mode before it. Escape is Normal mode in Vi.
    // The status row names the mode even while a draft hides the key hint.
    for (command, status, draft, keys, sent) in [
        ("/nano", "] nano ", "one", "\x0b\x15\x15", "oneone"),
        ("/emacs", "] emacs ", "two", "\x08\x01E", "Etwo"),
        ("/vi", "] vi --INSERT-- ", "three", "\x1b", "Vthree"),
    ] {
        if failed.is_some() {
            break;
        }
        // The command and the draft arrive together, so the draft is already
        // in the editor, or on its way there, when the switch rebuilds it.
        pty.type_in(&format!("{command}\r{draft}"));
        let mut ok = shows(status) && shows(draft);
        pty.type_in(keys);
        if command == "/vi" {
            // Escape and a following key in one read would be an Alt chord.
            ok = ok && shows("] vi --NORMAL-- ");
            pty.type_in("0iV");
        }
        ok = ok && shows(sent);
        pty.type_in("\r");
        ok = ok && wait_for_user_message(&server, sent).await;
        if !ok {
            failed = Some(command.to_string());
        }
    }
    if failed.is_none() {
        pty.type_in("\x1b[200~/exit\x1b[201~\r");
    }
    let status = wait_for_exit(child, failed.is_none()).await;
    let screen = pty.screen_to_eof();
    assert_eq!(failed, None, "{screen:?}");
    assert!(status.is_some_and(|status| status.success()), "{screen:?}");
    assert!(!screen.contains("is retired"), "{screen:?}");
}

/// Wait until the provider has received `text` as a whole user message.
#[cfg(feature = "rich-tui")]
async fn wait_for_user_message(server: &MockServer, text: &str) -> bool {
    let received = async {
        loop {
            let requests = server.received_requests().await.expect("captured requests");
            let found = requests.iter().any(|request| {
                serde_json::from_slice::<serde_json::Value>(&request.body).is_ok_and(|body| {
                    body["messages"].as_array().is_some_and(|messages| {
                        messages
                            .iter()
                            .any(|m| m["role"] == "user" && m["content"] == text)
                    })
                })
            });
            if found {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(BUDGET, received).await.is_ok()
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 00:05 EST | Date: 2026-12-28
