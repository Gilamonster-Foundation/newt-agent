//! One operator, one denied action and one result across the terminal modes.
//! The server stops the real turn at retrieval and again at generation. No
//! sleeps, external models, host settings or grants participate in the replay.
use super::*;
use serde_json::Value;
use std::sync::mpsc::{channel, Receiver, Sender};
use wiremock::matchers::body_string_contains;
use wiremock::MockBuilder;

const QUESTION: &str = "Run the REPLAY_PROBE check";
const WAITING: &str = "waiting for terminal-exit-fixture";
const WARNING: &str = "warning: using a summarizer OVERRIDE";

/// Receipt of the sender proves that the client reached this request. Dropping
/// it also unblocks a pending response on assertion failure.
async fn pause(
    server: &MockServer,
    request: MockBuilder,
    response: impl Respond + 'static,
) -> Receiver<Sender<()>> {
    let (entered, checkpoint) = channel();
    request
        .respond_with(move |req: &Request| {
            let (release, wait) = channel();
            if entered.send(release).is_ok() {
                let _ = wait.recv_timeout(BUDGET * 2);
            }
            response.respond(req)
        })
        .with_priority(1)
        .up_to_n_times(1)
        .mount(server)
        .await;
    checkpoint
}

fn ask_for_command(req: &Request) -> ResponseTemplate {
    let message = json!({
        "role": "assistant", "content": "Check the replay",
        "tool_calls": [{
            "id": "call_replay", "index": 0, "type": "function",
            "function": {
                "name": "run_command",
                "arguments": json!({"command": "/usr/bin/printf test-deny"}).to_string()
            }
        }]
    });
    let usage = json!({"prompt_tokens": 32, "completion_tokens": 12, "total_tokens": 44});
    let request: Value = serde_json::from_slice(&req.body).unwrap();
    if request["stream"] == true {
        let delta = json!({"choices":[{"index":0,"delta":message,"finish_reason":null}]});
        let stop = json!({"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]});
        let usage = json!({"choices":[],"usage":usage});
        ResponseTemplate::new(200).set_body_raw(
            format!("data: {delta}\n\ndata: {stop}\n\ndata: {usage}\n\ndata: [DONE]\n\n"),
            "text/event-stream",
        )
    } else {
        ResponseTemplate::new(200).set_body_json(json!({
            "model": MODEL, "choices": [{"message":message,"finish_reason":"tool_calls"}],
            "usage":usage
        }))
    }
}

fn expect(pty: &Pty, marker: &str) {
    assert!(
        pty.wait_for_screen(marker, BUDGET),
        "missing {marker:?}: {:?}",
        pty.screen()
    );
}

fn paste(pty: &Pty, text: &str) {
    pty.type_in(&format!("\x1b[200~{text}\x1b[201~"));
}

async fn replay(surface: Surface, framed: bool, mouse: bool) {
    let rich = !matches!(surface, Surface::Lean);
    let (server, root, config) = provider_fixture().await;
    let prepare = pause(
        &server,
        Mock::given(path("/v1/embeddings")).and(body_string_contains(QUESTION)),
        ResponseTemplate::new(200).set_body_json(json!({
            "object":"list", "data":[{"object":"embedding","index":0,"embedding":[1.0,0.0]}]
        })),
    )
    .await;
    let dispatch = pause(
        &server,
        Mock::given(path("/v1/chat/completions")).and(body_string_contains(QUESTION)),
        ask_for_command,
    )
    .await;

    // A large, known system message reaches the provider even in an ephemeral
    // session. Force the first-turn warning independently of installed models.
    let context = "one ".repeat(29_000);
    let prompt_file = root.path().join("system.txt");
    std::fs::write(&prompt_file, &context).unwrap();
    std::fs::write(
        config.with_file_name("summarizer.toml"),
        format!("model = \"{MODEL}\"\n"),
    )
    .unwrap();
    let base = std::fs::read_to_string(&config).unwrap();
    std::fs::write(
        &config,
        format!(
            r#"{base}
[[model_tuning]]
model = "{MODEL}"
context_window = 65536
[context.features]
semantic = true
[context.semantic]
embeddings_api = "openai"
embeddings_endpoint = "{}"
"#,
            server.uri()
        ),
    )
    .unwrap();

    let pty = Pty::open_with_cursor_reply(1, 1);
    let baseline = seed_baseline(&pty, false);
    let mut cmd = terminal_command(surface, root.path(), &config, &pty);
    cmd.args(["--ephemeral", "--prompt-for-permissions"])
        .env("NEWT_SYSTEM_PROMPT_FILE", prompt_file)
        .env("NEWT_MOUSE", if mouse { "1" } else { "0" });
    let layout = root.path().join("session.yaml");
    let template = include_str!("../../../newt-tui/assets/session.yaml")
        .replace("pin: scroll", "pin: on_reach");
    if framed {
        std::fs::write(&layout, template.replace("label: Newt", "label: Opening")).unwrap();
        cmd.env("NEWT_TUI_LAYOUT", &layout)
            .env("NEWT_TUI_PRESENTATION", "framed");
    } else if rich {
        cmd.env_remove("NEWT_FOOTER").env("NO_COLOR", "1");
    } else {
        cmd.arg("--plain");
    }
    let child = cmd.spawn().unwrap();
    drop(cmd);
    expect(&pty, surface.ready_marker());
    let startup = pty.screen();
    surface.assert_selected(&startup);
    assert_eq!(startup.contains("Opening"), framed);

    // The two output markers do not occur in the operator's command.
    paste(&pty, "!printf 'replay-%s\\n' active complete");
    pty.type_in("\r");
    assert!(pty.wait_for_screen_after("replay-complete", surface.ready_marker(), BUDGET));
    let shell = pty.screen();
    for marker in ["replay-active", "replay-complete"] {
        assert_eq!(shell.matches(marker).count(), 1, "{shell:?}");
    }
    paste(&pty, QUESTION);
    pty.type_in("\r");
    let release = prepare.recv_timeout(BUDGET).expect("retrieval started");
    if rich {
        // #3781. Sample a fresh frame *while* retrieval is blocked. Previously
        // NO_COLOR left only the ^C interrupt hint until the first chat POST.
        pty.screen();
        expect(&pty, "working…");
        pty.screen();
    }
    release.send(()).unwrap();
    let release = dispatch.recv_timeout(BUDGET).expect("chat request started");
    assert!(
        pty.wait_for_screen_after(WARNING, WAITING, BUDGET),
        "{:?}",
        pty.screen()
    );
    let activity = pty.screen();
    if rich {
        assert!(
            !activity.contains("thinking…"),
            "spinner joined the warning: {activity:?}"
        );
        // Keep a 200-line draft with its cursor before the last word. Stream
        // has a single-line editor between turns and uses no mounted draft.
        let draft = format!("{}next_draft", "pending\n".repeat(199));
        paste(&pty, &draft);
        pty.type_in("\x1b[D\x1b[D\x1b[D\x1b[D\x1b[D");
        expect(&pty, "next_draft");
        if framed {
            std::fs::write(&layout, template.replace("label: Newt", "label: Revised")).unwrap();
            pty.type_in("\x00l");
            expect(&pty, "Revised");
            std::fs::write(&layout, "invalid").unwrap();
            pty.type_in("\x00l");
            expect(&pty, "Keeping the previous layout.");
        }
    }
    release.send(()).unwrap();
    if rich {
        expect(&pty, "F4 inspect");
        let pid = child.id().unwrap();
        pty.resize(5, 18);
        tests_pty::signal_winch(pid);
        expect(&pty, "1 of 6");
        pty.resize(50, 200);
        tests_pty::signal_winch(pid);
        assert!(pty.wait_for_screen_after("1 of 6", "F4 inspect", BUDGET));
        if framed && mouse {
            // #3887. Returning to a roomy frame must put the request back
            // beside the pinned header and the original draft.
            for text in ["\x1b[?1049h", "Revised", "next_draft"] {
                assert!(
                    pty.wait_for_screen_after("1 of 6", text, BUDGET),
                    "missing {text:?} after resize"
                );
            }
        }
        pty.type_in("\x1bOS");
        expect(&pty, "no decision submitted");
        pty.type_in("\x1b");
        assert!(pty.wait_for_screen_after("no decision submitted", "F4 inspect", BUDGET));
    } else {
        expect(&pty, "[d]eny");
    }
    pty.type_in("d\r");
    assert!(
        pty.wait_for_screen_after("TERM_EXIT_ANSWER.", "64 in / 24 out", BUDGET),
        "{:?}",
        pty.screen()
    );
    if rich {
        paste(&pty, "my_");
        expect(&pty, "my_draft");
        pty.type_in("\x03");
        assert!(pty.wait_for_screen_after("my_draft", "^D exit", BUDGET));
    } else {
        assert!(pty.wait_for_screen_after("64 in / 24 out", LEAN_READY, BUDGET));
    }
    paste(&pty, "/exit");
    pty.type_in("\r");
    let status = wait_for_exit(child, true).await;
    assert_eq!(pty.termios_snapshot(), baseline);
    let screen = pty.screen_to_eof();
    assert!(status.is_some_and(|s| s.success()), "{screen:?}");
    assert!(screen.contains("permission refused"), "{screen:?}");
    // #3889. A real turn in an ephemeral session must leave no resume command.
    assert!(!screen.contains("newt --resume "), "{screen:?}");

    // A Rich repaint may paint the same row again. Count semantic events at
    // the session boundary, not the terminal's repeated bytes.
    let calls = server.received_requests().await.unwrap();
    let attempts = calls
        .iter()
        .filter(|r| r.url.path() == "/v1/chat/completions")
        .filter_map(|r| serde_json::from_slice::<Value>(&r.body).ok())
        .filter(|b| b["messages"][0]["role"] == "system")
        .collect::<Vec<_>>();
    assert_eq!(attempts.len(), 2, "one tool round, one answer");
    for body in &attempts {
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(
            messages[0]["content"].as_str().unwrap().len(),
            context.len()
        );
        let prompts = messages
            .iter()
            .filter(|m| m["role"] == "user")
            .collect::<Vec<_>>();
        assert_eq!(prompts.len(), 1);
        assert_eq!(prompts[0]["content"], QUESTION);
    }
    let results = attempts[1]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "tool")
        .collect::<Vec<_>>();
    assert_eq!(results.len(), 1);
    assert!(results[0]["content"]
        .as_str()
        .unwrap()
        .contains("capability denied"));
}

/// #3804. A height-only resize used to orphan the first line of a wrapped
/// Stream prompt. Check the actual redraw, cursor and clean cancellation.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(terminal_exit_pty)]
async fn wrapped_stream_draft_survives_resize_and_interrupt() {
    let (server, root, config) = provider_fixture().await;
    let pty = Pty::open_with_cursor_reply(1, 1);
    pty.resize(5, 18);
    let baseline = seed_baseline(&pty, false);
    let child = terminal_command(Surface::Lean, root.path(), &config, &pty)
        .args(["--plain", "--ephemeral", "--no-prompt-for-permissions"])
        .spawn()
        .unwrap();
    expect(&pty, LEAN_READY);
    paste(&pty, "Run the  check");
    pty.type_in(&"\x1b[D".repeat(6));
    paste(&pty, "REPLAY_");
    expect(&pty, "Run the REPLAY_ check");
    pty.screen();

    // The cursor is one row below the prompt. Repaint from that prompt,
    // leaving earlier transcript rows alone.
    pty.resize(10, 18);
    tests_pty::signal_winch(child.id().unwrap());
    expect(&pty, "Run the REPLAY_ check");
    let redraw = pty.screen();
    paste(&pty, "PROBE");
    expect(&pty, QUESTION);
    pty.screen();

    // #3804. Growing to exactly one filled row can leave the cursor in
    // pending wrap. Neither this repaint nor the next edit owns a row above it.
    pty.type_in("\x1b[F");
    expect(&pty, QUESTION);
    pty.screen();
    let exact = (LEAN_READY.len() + QUESTION.len()) as u16;
    pty.resize(10, exact);
    tests_pty::signal_winch(child.id().unwrap());
    expect(&pty, QUESTION);
    let widened = pty.screen();
    paste(&pty, "!");
    expect(&pty, &format!("{QUESTION}!"));
    let continued = pty.screen();

    // Change geometry without signalling. The next paste wraps at the
    // new width, but the previous draft fits in a single reflowed row.
    pty.resize(10, exact + 5);
    paste(&pty, "again");
    expect(&pty, &format!("{QUESTION}!again"));
    let pasted = pty.screen();
    pty.type_in("\x03");
    let status = wait_for_exit(child, true).await;
    assert_eq!(pty.termios_snapshot(), baseline);
    assert!(
        status.is_some_and(|s| s.success()),
        "{:?}",
        pty.screen_to_eof()
    );
    let calls = server.received_requests().await.unwrap();
    assert!(!calls
        .iter()
        .any(|r| String::from_utf8_lossy(&r.body).contains(QUESTION)));
    assert!(
        redraw.contains(&format!("\x1b[1A\x1b[J{LEAN_READY}")),
        "{redraw:?}"
    );
    for frame in [widened, continued, pasted] {
        assert!(
            frame.contains(&format!("\x1b[1G\x1b[J{LEAN_READY}")),
            "{frame:?}"
        );
    }
}

/// #3804. With one cell left, a combining accent fits the current row
/// and a wide character wraps. Repainting from the wrong row can erase
/// the previous reply or leave an extra prompt in the terminal.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(terminal_exit_pty)]
async fn stream_repaints_only_the_rows_occupied_by_unicode_input() {
    let (_server, root, config) = provider_fixture().await;
    let mut failures = Vec::new();
    // A narrow base can land in the last cell before its variation
    // selector arrives. Fill the gap so the entire glyph starts below.
    for (draft, rewind, gap) in [
        ("e\u{301}", "", ""),
        ("界", "\x1b[1A", " "),
        ("❤\u{fe0f}", "\x1b[1A", " "),
        ("1\u{fe0f}\u{20e3}", "\x1b[1A", " "),
    ] {
        let pty = Pty::open_with_cursor_reply(1, 1);
        pty.resize(5, LEAN_READY.len() as u16 + 1);
        let baseline = seed_baseline(&pty, false);
        let child = terminal_command(Surface::Lean, root.path(), &config, &pty)
            .args(["--plain", "--ephemeral", "--no-prompt-for-permissions"])
            .spawn()
            .unwrap();
        expect(&pty, LEAN_READY);
        paste(&pty, draft);
        expect(&pty, draft);
        pty.screen();
        pty.type_in("z");
        expect(&pty, &format!("{draft}z"));
        let frame = pty.screen();
        pty.type_in("\x03");
        assert!(wait_for_exit(child, true)
            .await
            .is_some_and(|s| s.success()));
        assert_eq!(pty.termios_snapshot(), baseline);
        let repaint = format!("\x1b[1G{rewind}\x1b[J{LEAN_READY}{gap}{draft}z");
        if !frame.contains(&repaint) {
            failures.push((draft, frame));
        }
    }
    assert!(failures.is_empty(), "{failures:?}");
}

/// #3804. A tab may end at the margin and a single glyph can span
/// the prompt boundary. Rewinding an extra row deletes earlier output.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(terminal_exit_pty)]
async fn stream_uses_the_displayed_prompt_for_its_rewind() {
    let (_server, root, config) = provider_fixture().await;
    let mut failures = Vec::new();
    let short = "abcdefghijkl";
    let edge = "abcdefghijklmnopq";
    let styled = "\x1b[32m❤\u{fe0f}\x1b[0m";
    for (prompt, display, draft, rewind) in [
        (format!("{edge}\t"), edge.to_owned(), "x", ""),
        (
            format!("{short}\t"),
            format!("{short}    "),
            "scout",
            "\x1b[1A",
        ),
        (
            format!("{edge}{styled}"),
            format!("{edge}\x1b[32m ❤\u{fe0f}\x1b[0m"),
            "x",
            "\x1b[1A",
        ),
        (
            "abcdefghijklmnop👍".into(),
            "abcdefghijklmnop👍".into(),
            "🏽",
            "",
        ),
    ] {
        let pty = Pty::open_with_cursor_reply(1, 1);
        pty.resize(5, 18);
        let baseline = seed_baseline(&pty, false);
        let child = terminal_command(Surface::Lean, root.path(), &config, &pty)
            .env("NEWT_PROMPT", &prompt)
            .args(["--plain", "--ephemeral", "--no-prompt-for-permissions"])
            .spawn()
            .unwrap();
        expect(&pty, short);
        paste(&pty, draft);
        expect(&pty, draft);
        pty.screen();
        pty.type_in("z");
        expect(&pty, &format!("{draft}z"));
        let frame = pty.screen();
        pty.type_in("\x03");
        assert!(wait_for_exit(child, true)
            .await
            .is_some_and(|s| s.success()));
        assert_eq!(pty.termios_snapshot(), baseline);
        let want = format!("\x1b[1G{rewind}\x1b[J{display}{draft}z");
        if !frame.contains(&want) {
            failures.push((prompt, frame));
        }
    }
    assert!(failures.is_empty(), "{failures:?}");
}

/// #3804. A hard break in a custom Stream prompt used to repeat the
/// title on each redraw and include the title in the caret column.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(terminal_exit_pty)]
async fn stream_commits_completed_prompt_lines_once() {
    let (_server, root, config) = provider_fixture().await;
    let pty = Pty::open_with_cursor_reply(1, 1);
    pty.resize(8, 18);
    let baseline = seed_baseline(&pty, false);
    let child = terminal_command(Surface::Lean, root.path(), &config, &pty)
        .env("NEWT_PROMPT", "\x1b[32mTITLE_A\x1b[0m\nTITLE_B\r\n❯ ")
        .args(["--plain", "--ephemeral", "--no-prompt-for-permissions"])
        .spawn()
        .unwrap();
    expect(&pty, "TITLE_B");
    paste(&pty, "xy");
    expect(&pty, "❯ xy");
    pty.type_in("\x1b[Dz");
    expect(&pty, "❯ xzy");
    pty.type_in("\x03");
    assert!(wait_for_exit(child, true)
        .await
        .is_some_and(|s| s.success()));
    assert_eq!(pty.termios_snapshot(), baseline);
    let frame = pty.screen_to_eof();
    for title in ["TITLE_A", "TITLE_B"] {
        assert_eq!(frame.matches(title).count(), 1, "{frame:?}");
    }
    assert!(frame.contains("TITLE_A\x1b[0m\r\nTITLE_B\r\n"), "{frame:?}");
    assert!(frame.contains("❯ xzy\x1b[5G"), "{frame:?}");
}

/// #3804. Replay the same CLI turn, foreground shell and denied action
/// in Stream, Docked and experimental Framed. #3781 left no activity cue
/// while the first context request was waiting for the provider.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(terminal_exit_pty)]
async fn same_turn_and_denial_across_terminal_modes() {
    #[cfg(feature = "rich-tui")]
    for framed in [false, true] {
        replay(Surface::Cockpit, framed, false).await;
    }
    replay(Surface::Lean, false, false).await;
}

/// #3887. With mouse reporting the live permission window can borrow
/// the Framed viewport. Shrinking releases it and growing hosts it again.
#[cfg(all(feature = "rich-tui", feature = "live-spill"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(terminal_exit_pty)]
async fn framed_decision_returns_to_its_viewport_after_a_resize() {
    replay(Surface::Cockpit, true, true).await;
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 18:51 EST | Date: 2026-12-27
