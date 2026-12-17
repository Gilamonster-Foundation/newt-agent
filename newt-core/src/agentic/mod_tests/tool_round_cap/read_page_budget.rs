//! #1761 slice B: one plain `read_file` at a small declared window.
use super::*;
use newt_policy::caveats::{CountBound, Scope};

/// Scripted model: round 1 writes `out.md`, then it reads `big.txt` from the
/// top and follows each page's `offset=` footer until a page has none, then
/// answers in plain text. Anything else in the last tool result (a notice
/// that the read did not fit) stops it with "stuck".
struct PageThroughResponder {
    last_line: String,
}

fn next_offset(tool_result: &str) -> Option<u64> {
    let rest = &tool_result[tool_result.find("call read_file with offset=")? + 27..];
    rest[..rest.find(|c: char| !c.is_ascii_digit())?]
        .parse()
        .ok()
}

impl Respond for PageThroughResponder {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap();
        let tools: Vec<&str> = body["messages"]
            .as_array()
            .map(|m| {
                m.iter()
                    .filter(|m| m["role"] == "tool")
                    .map(|m| m["content"].as_str().unwrap_or(""))
                    .collect()
            })
            .unwrap_or_default();
        let call = |name: &str, args: serde_json::Value| {
            ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "message": {"role": "assistant", "content": "", "tool_calls": [{
                    "function": {"name": name, "arguments": args}
                }]}
            }))
        };
        let text = |t: &str| {
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({"message": {"role": "assistant", "content": t}}))
        };
        // Branch on what the last result says, never on how many results are
        // left: compaction removes earlier ones.
        match tools.last() {
            None => call(
                "write_file",
                serde_json::json!({"path": "out.md", "content": "partial work\n"}),
            ),
            Some(last) if last.starts_with("wrote out.md") => {
                call("read_file", serde_json::json!({"path": "big.txt"}))
            }
            Some(last) => match next_offset(last) {
                Some(offset) => call(
                    "read_file",
                    serde_json::json!({"path": "big.txt", "offset": offset}),
                ),
                None if last.contains(&self.last_line) => text("done"),
                // The notice promises a retry works: repeat the last call.
                None if last.contains("again in your next step") => {
                    let args = body["messages"].as_array().and_then(|m| {
                        m.iter()
                            .rev()
                            .find_map(|m| m["tool_calls"][0]["function"].get("arguments"))
                    });
                    call("read_file", args.cloned().unwrap_or_default())
                }
                None => text("stuck"),
            },
        }
    }
}

/// What a page-through turn did, for the #1761 reports.
#[derive(Debug)]
struct PageThrough {
    result: Result<String, String>,
    end_reason: Option<crate::TurnEndReason>,
    dispatches: usize,
    /// Request-to-request drops in message count: the compactions that removed messages.
    compactions: usize,
    reached_end: bool,
    last_tool_result: String,
}

/// Write `out.md`, then read a `lines`-line file from the top, following each
/// page's footer, at `num_ctx`.
async fn page_through(num_ctx: u32, lines: usize) -> PageThrough {
    let ws = tempfile::TempDir::new().unwrap();
    let body: String = (1..=lines)
        .map(|n| format!("L{n:04} the quick brown fox jumps over the lazy dog, again\n"))
        .collect();
    std::fs::write(ws.path().join("big.txt"), body).unwrap();
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/chat"))
        .respond_with(PageThroughResponder {
            last_line: format!("L{lines:04} "),
        })
        .mount(&server)
        .await;
    let messages = giant_prompt_messages("summarize big.txt");
    let caveats = Caveats {
        fs_read: Scope::All,
        fs_write: Scope::only([ws.path().to_str().unwrap().to_string()]),
        exec: Scope::none(),
        net: Scope::none(),
        max_calls: CountBound::Unlimited,
        valid_for_generation: Scope::All,
    };
    let uri = server.uri();
    let workspace = ws.path().to_str().unwrap();
    let mut end_reason = None;
    let ctx = ChatCtx {
        workspace,
        max_tool_rounds: 300,
        num_ctx: Some(num_ctx),
        end_reason: Some(&mut end_reason),
        ..hard_budget_ctx(
            &uri,
            &messages,
            &caveats,
            "summarize big.txt",
            BackendKind::Ollama,
        )
    };
    let ctx = ChatCtx {
        safe_context: None,
        ..ctx
    };
    let result = chat_complete(ctx, &mut NoMcp).await;
    let bodies: Vec<serde_json::Value> = server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter_map(|r| serde_json::from_slice(&r.body).ok())
        .collect();
    let counts: Vec<usize> = bodies
        .iter()
        .map(|b| b["messages"].as_array().map_or(0, Vec::len))
        .collect();
    let tool_results: Vec<String> = bodies
        .iter()
        .filter_map(|b| {
            b["messages"]
                .as_array()?
                .iter()
                .rev()
                .find(|m| m["role"] == "tool")
                .map(|m| m["content"].as_str().unwrap_or("").to_string())
        })
        .collect();
    assert!(
        ws.path().join("out.md").exists(),
        "the write before the reads must survive"
    );
    PageThrough {
        result: result.map(|r| r.0).map_err(|e| format!("{e:#}")),
        end_reason,
        dispatches: bodies.len(),
        compactions: counts.windows(2).filter(|w| w[1] < w[0]).count(),
        reached_end: tool_results
            .iter()
            .any(|t| t.contains(&format!("L{lines:04} "))),
        last_tool_result: tool_results
            .last()
            .cloned()
            .unwrap_or_default()
            .chars()
            .take(300)
            .collect(),
    }
}

fn assert_no_refusal(report: &PageThrough) {
    let err = report.result.as_ref().err().map_or("", String::as_str);
    assert!(
        !err.contains("refusing before inference dispatch"),
        "#1761: a read caused a refusal: {report:#?}"
    );
}

/// #1761 condition 4 (a): at the smallest window where a page is still useful
/// (9216 here: base request plus what the loop can add leaves room), a plain
/// read pages a file through to its last line and the turn finishes.
#[tokio::test]
async fn a_plain_read_pages_to_the_end_at_the_smallest_useful_window() {
    let report = page_through(9_216, 300).await;
    eprintln!("9216/300: {report:#?}");
    assert_no_refusal(&report);
    assert!(report.reached_end, "{report:#?}");
    assert_eq!(report.result.as_deref(), Ok("done"), "{report:#?}");
    assert_eq!(report.end_reason, Some(crate::TurnEndReason::Completed));
}

/// #1761 check 1 (b): at an ordinary window, a file five times the input
/// budget pages exactly as on main: 12 dispatches, 3 compactions.
#[tokio::test]
async fn an_ordinary_window_pages_exactly_as_before() {
    let report = page_through(32_768, 5_000).await;
    eprintln!("32768/5000: {report:#?}");
    assert_no_refusal(&report);
    assert!(
        report.reached_end && report.result.as_deref() == Ok("done"),
        "{report:#?}"
    );
    assert_eq!(
        (report.dispatches, report.compactions),
        (12, 3),
        "main pages this in 12 dispatches and 3 compactions"
    );
}

/// #1761 (c): at 8192 the first pages fit, but once compaction has run, the
/// base request plus its marker leaves less than a useful page. The read
/// returns the notice, which does not invite a retry (the test model retries
/// whenever one is invited), the turn ends normally, and the write before it
/// survives. On main this read made the next request ~13284 tokens and the
/// turn was refused.
#[tokio::test]
async fn below_a_useful_page_the_read_returns_the_notice() {
    let report = page_through(8_192, 1_000).await;
    eprintln!("8192/1000: {report:#?}");
    assert_no_refusal(&report);
    assert!(
        report
            .last_tool_result
            .starts_with("read_file did not read big.txt"),
        "{report:#?}"
    );
    assert!(
        report
            .last_tool_result
            .contains("reading again will not change that"),
        "no room even in an empty round: the notice must not invite a retry: {report:#?}"
    );
    assert_eq!(report.result.as_deref(), Ok("stuck"));
    assert_eq!(report.end_reason, Some(crate::TurnEndReason::Completed));
}

/// #1761: a file that fits whole is read whole, exactly as on main, even at
/// a window where a page that had to be cut would leave no room.
#[tokio::test]
async fn a_small_file_at_a_small_window_is_read_whole() {
    let report = page_through(8_192, 20).await;
    eprintln!("8192/20: {report:#?}");
    assert_no_refusal(&report);
    assert!(report.reached_end, "{report:#?}");
    assert_eq!(report.result.as_deref(), Ok("done"), "{report:#?}");
    assert_eq!(report.dispatches, 3, "write, one whole read, answer");
}

/// Scripted model: round 1 asks for two whole-file reads in ONE response;
/// after that it answers in plain text.
struct TwoReadsOneRoundResponder;

impl Respond for TwoReadsOneRoundResponder {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap();
        let answered = body["messages"]
            .as_array()
            .is_some_and(|m| m.iter().any(|m| m["role"] == "tool"));
        if answered {
            return ResponseTemplate::new(200).set_body_json(
                serde_json::json!({"message": {"role": "assistant", "content": "done"}}),
            );
        }
        let read = |path: &str| serde_json::json!({"function": {"name": "read_file", "arguments": {"path": path}}});
        ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "message": {"role": "assistant", "content": "", "tool_calls": [read("a.txt"), read("b.txt")]}
        }))
    }
}

/// #1761 condition 2: two reads in one round share the free budget. The
/// second read is priced against what the first one left, and the first left
/// room for the second's notice at least, so the request after the round
/// passes its own preflight with both results whole.
#[tokio::test]
async fn two_reads_in_one_round_share_the_free_budget() {
    let ws = tempfile::TempDir::new().unwrap();
    let body: String = (1..=1_000)
        .map(|n| format!("L{n:04} the quick brown fox jumps over the lazy dog, again\n"))
        .collect();
    std::fs::write(ws.path().join("a.txt"), &body).unwrap();
    std::fs::write(ws.path().join("b.txt"), &body).unwrap();
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/chat"))
        .respond_with(TwoReadsOneRoundResponder)
        .mount(&server)
        .await;
    let messages = giant_prompt_messages("compare a.txt and b.txt");
    let caveats = Caveats {
        fs_read: Scope::All,
        fs_write: Scope::none(),
        exec: Scope::none(),
        net: Scope::none(),
        max_calls: CountBound::Unlimited,
        valid_for_generation: Scope::All,
    };
    let uri = server.uri();
    let workspace = ws.path().to_str().unwrap();
    let mut end_reason = None;
    let ctx = ChatCtx {
        workspace,
        max_tool_rounds: 4,
        num_ctx: Some(12_288),
        end_reason: Some(&mut end_reason),
        ..hard_budget_ctx(
            &uri,
            &messages,
            &caveats,
            "compare a.txt and b.txt",
            BackendKind::Ollama,
        )
    };
    let ctx = ChatCtx {
        safe_context: None,
        ..ctx
    };
    let result = chat_complete(ctx, &mut NoMcp).await;
    let requests = server.received_requests().await.unwrap();
    let last: serde_json::Value = serde_json::from_slice(&requests.last().unwrap().body).unwrap();
    let results: Vec<String> = last["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "tool")
        .map(|m| m["content"].as_str().unwrap_or("").to_string())
        .collect();
    let lens: Vec<usize> = results.iter().map(String::len).collect();
    eprintln!(
        "RESULT: {:?} END_REASON: {end_reason:?} TOOL_RESULT_LENS: {lens:?}",
        result.as_ref().map(|r| r.0.clone())
    );
    assert_eq!(
        result.as_ref().map(|r| r.0.as_str()).ok(),
        Some("done"),
        "{:?}",
        result.as_ref().err()
    );
    assert_eq!(results.len(), 2, "both reads must answer");
    assert!(
        results[0].contains("call read_file with offset="),
        "the first read is a page: {}",
        results[0]
    );
    assert!(
        results[0].len() + results[1].len() < 2 * results[0].len(),
        "the second read must not take the whole free budget again: {lens:?}"
    );
    assert!(
        results[1].contains("call read_file with offset="),
        "b.txt gets the page that fits the room a.txt left: {}",
        results[1]
    );
}

/// #1761: no window refuses a plain read. A page served without the loop's
/// reserve once let the nudges and the compaction marker push the next
/// request over the budget: 9216 failed on Windows by 39 tokens, and on
/// Linux 60 of 81 windows from 8960 to 9600 were refused (15 of the 21 here).
#[tokio::test]
async fn no_window_near_the_smallest_refuses_a_plain_read() {
    let mut refused = Vec::new();
    for num_ctx in (8960..=9600).step_by(32) {
        let r = page_through(num_ctx, 300).await;
        if r.result
            .as_ref()
            .is_err_and(|e| e.contains("refusing before inference"))
        {
            refused.push(num_ctx);
        }
    }
    assert!(refused.is_empty(), "windows refused: {refused:?}");
}

/// #1761: a file that main reads whole in one or two pages is not refused
/// either. A reserve priced for every message the loop might ever add cut a
/// 60-line page into pieces until the read-only nudge came, and that send was
/// refused at 6 windows from 8336 to 8376 where main refused none. Main
/// reads the 40 and 60 line files to the end at every window, so this does too.
#[tokio::test]
async fn no_window_in_the_small_band_refuses_a_short_file() {
    let mut refused = Vec::new();
    let mut unfinished = Vec::new();
    for lines in [40, 60, 80, 120] {
        // 72 lands on 8336, where 60 lines was first refused.
        for num_ctx in (8192..=8960).step_by(72) {
            let r = page_through(num_ctx, lines).await;
            if r.result
                .as_ref()
                .is_err_and(|e| e.contains("refusing before inference"))
            {
                refused.push((lines, num_ctx));
            }
            if lines <= 60 && !r.reached_end {
                unfinished.push((lines, num_ctx));
            }
        }
    }
    assert!(refused.is_empty(), "(lines, window) refused: {refused:?}");
    assert!(
        unfinished.is_empty(),
        "(lines, window) not read to the end: {unfinished:?}"
    );
}

/// Scripted model: round 1 asks for a text_search and a read in ONE
/// response. When the read's notice invites a retry it repeats the read,
/// then answers in plain text.
struct SearchThenReadResponder;

impl Respond for SearchThenReadResponder {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap();
        let last = body["messages"]
            .as_array()
            .and_then(|m| m.iter().rev().find(|m| m["role"] == "tool"))
            .and_then(|m| m["content"].as_str())
            .map(str::to_string);
        let calls = |calls: serde_json::Value| {
            ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "message": {"role": "assistant", "content": "", "tool_calls": calls}
            }))
        };
        let read =
            serde_json::json!({"function": {"name": "read_file", "arguments": {"path": "b.txt"}}});
        match last {
            None => calls(serde_json::json!([
                {"function": {"name": "text_search", "arguments": {"query": "newt", "path": "wide.txt"}}},
                read,
            ])),
            Some(last) if last.contains("again in your next step") => {
                calls(serde_json::json!([read]))
            }
            Some(_) => ResponseTemplate::new(200).set_body_json(
                serde_json::json!({"message": {"role": "assistant", "content": "done"}}),
            ),
        }
    }
}

/// The tool results of every request, in order, after a search of
/// `width`-char lines and a read in one round at 12288.
async fn search_then_read(width: usize) -> (Result<String, String>, Vec<Vec<String>>) {
    let ws = tempfile::TempDir::new().unwrap();
    let body: String = (1..=1_000)
        .map(|n| format!("L{n:04} the quick brown fox jumps over the lazy dog, again\n"))
        .collect();
    std::fs::write(ws.path().join("b.txt"), &body).unwrap();
    let line = format!("newt {}\n", "x".repeat(width));
    std::fs::write(ws.path().join("wide.txt"), line.repeat(25)).unwrap();
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/chat"))
        .respond_with(SearchThenReadResponder)
        .mount(&server)
        .await;
    let messages = giant_prompt_messages("search wide.txt and read b.txt");
    let caveats = Caveats {
        fs_read: Scope::All,
        fs_write: Scope::none(),
        exec: Scope::none(),
        net: Scope::none(),
        max_calls: CountBound::Unlimited,
        valid_for_generation: Scope::All,
    };
    let uri = server.uri();
    let workspace = ws.path().to_str().unwrap();
    let mut end_reason = None;
    let ctx = ChatCtx {
        workspace,
        max_tool_rounds: 4,
        num_ctx: Some(12_288),
        end_reason: Some(&mut end_reason),
        ..hard_budget_ctx(
            &uri,
            &messages,
            &caveats,
            "search wide.txt and read b.txt",
            BackendKind::Ollama,
        )
    };
    let ctx = ChatCtx {
        safe_context: None,
        ..ctx
    };
    let result = chat_complete(ctx, &mut NoMcp)
        .await
        .map(|r| r.0)
        .map_err(|e| e.to_string());
    let results = server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .map(|r| {
            let body: serde_json::Value = serde_json::from_slice(&r.body).unwrap();
            body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|m| m["role"] == "tool")
                .map(|m| m["content"].as_str().unwrap_or("").to_string())
                .collect()
        })
        .collect();
    (result, results)
}

/// #1761 review: a notice that invites a retry keeps its promise. A search
/// whose result is not sized takes the room, so the read in the same round
/// gets the notice, and the read repeated in the next step gets a page.
#[tokio::test]
async fn a_read_retried_after_the_notice_gets_a_page() {
    let (result, requests) = search_then_read(640).await;
    assert_eq!(result.as_deref(), Ok("done"), "{requests:?}");
    let notice = requests[1].last().unwrap();
    assert!(
        notice.contains("Read b.txt again in your next step"),
        "the read in the search's round gets the notice: {notice}"
    );
    let retried = requests.last().unwrap().last().unwrap();
    assert!(
        retried.starts_with("L0001 ") && retried.contains("call read_file with offset="),
        "the retry gets a page: {retried}"
    );
}
