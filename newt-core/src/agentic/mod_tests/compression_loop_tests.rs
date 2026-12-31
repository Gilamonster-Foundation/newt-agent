use super::*;
use crate::{BackendKind, MemMessage};
use newt_policy::caveats::Caveats;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

const DISABLED_BRAKE: crate::initiative::NoProgressRounds = crate::initiative::NoProgressRounds {
    steer_after: 0,
    stop_after: 0,
    evidence_only_stop_after: 0,
};

const TASK: &str =
    "ACTIVE TASK GAUNTLET-7f3d9c: read big.txt until told to stop, then restate this marker";
const CANNED_SUMMARY: &str =
        "## Active Task\nACTIVE TASK GAUNTLET-7f3d9c (canned summary)\n## Completed Actions\n1. read big.txt";

fn msgs() -> Vec<MemMessage> {
    vec![MemMessage::system("you are a test"), MemMessage::user(TASK)]
}

fn ctx<'a>(
    server_uri: &'a str,
    messages: &'a [MemMessage],
    caveats: &'a Caveats,
    workspace: &'a str,
) -> ChatCtx<'a> {
    ChatCtx {
        task: TASK,
        workspace,
        max_tool_rounds: 12,
        tool_output_lines: 2,
        mid_loop_trim_tokens: Some(5_000),
        ..crate::test_chat_ctx::chat_ctx(server_uri, messages, caveats)
    }
}

/// Workspace with one ~4 KB file the mock model reads over and over.
fn gauntlet_workspace() -> tempfile::TempDir {
    let ws = tempfile::TempDir::new().unwrap();
    let line = "the quick brown newt compresses context without discarding it\n";
    std::fs::write(ws.path().join("big.txt"), line.repeat(64)).unwrap();
    ws
}

/// Completed history is eligible for summarization; the current task and its
/// fresh read results remain protected. Do not rely on an action reminder
/// being mistaken for a newer operator turn to create that boundary.
fn gauntlet_messages_with_history(workspace: &std::path::Path, copies: usize) -> Vec<MemMessage> {
    let earlier_read = std::fs::read_to_string(workspace.join("big.txt")).unwrap();
    vec![
        MemMessage::system("you are a test"),
        MemMessage::user("Read the earlier fixtures and report their contents."),
        MemMessage::assistant(format!(
            "Completed earlier file review:\n{}",
            earlier_read.repeat(copies)
        )),
        MemMessage::user(TASK),
    ]
}

fn body_json(req: &Request) -> serde_json::Value {
    serde_json::from_slice(&req.body).unwrap_or_default()
}

fn messages_contain(body: &serde_json::Value, needle: &str) -> bool {
    body["messages"]
        .as_array()
        .map(|msgs| {
            msgs.iter().any(|m| {
                m["content"]
                    .as_str()
                    .map(|c| c.contains(needle))
                    .unwrap_or(false)
            })
        })
        .unwrap_or(false)
}

/// chars/4 estimate of a request's message list (mirrors the loop's
/// fallback estimator) — used to measure the reclaim across requests.
fn body_message_tokens(body: &serde_json::Value) -> usize {
    body["messages"]
        .as_array()
        .map(|msgs| {
            msgs.iter()
                .map(|m| {
                    crate::tokens::TokenEstimation::default()
                        .tokens_for_chars(m.to_string().chars().count())
                })
                .sum()
        })
        .unwrap_or(0)
}

/// chars/4 estimate of the complete model input: messages plus the tool
/// schemas that ride on every tools-enabled request.
fn body_request_tokens(body: &serde_json::Value) -> usize {
    let estimation = crate::tokens::TokenEstimation::default();
    body_message_tokens(body)
        + body
            .get("tools")
            .map(|tools| estimate_value_tokens(tools, estimation))
            .unwrap_or(0)
}

/// A summarizer that records every request it receives and returns the
/// canned summary.
fn canned_summarizer(prompts: Arc<Mutex<Vec<String>>>) -> Summarizer {
    Box::new(move |prompt: String| {
        let prompts = prompts.clone();
        Box::pin(async move {
            prompts.lock().unwrap().push(prompt);
            Ok((CANNED_SUMMARY.to_string(), None))
        })
    })
}

/// Ollama-shaped gauntlet responder: keeps demanding `read_file` of the
/// big fixture until the compaction marker shows up in the request, then
/// answers. Records per-request observations the assertions need.
struct GauntletResponder {
    final_answer: String,
    /// `(had_marker, est_message_tokens, est_full_request_tokens)` per
    /// non-streaming request.
    log: Arc<Mutex<Vec<(bool, usize, usize)>>>,
    task_in_marker_request: Arc<AtomicBool>,
    summary_in_marker_request: Arc<AtomicBool>,
    old_placeholder_seen: Arc<AtomicBool>,
    static_marker_instead: bool,
    /// #1761: search wide.txt with text_search, whose results are not sized
    /// to the room, so a result as large as main's whole-file read stays in
    /// the request.
    search: bool,
}

impl Respond for GauntletResponder {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let body = body_json(req);
        let has_marker = messages_contain(&body, SUMMARY_PREFIX);
        if !body["stream"].as_bool().unwrap_or(false) {
            self.log.lock().unwrap().push((
                has_marker,
                body_message_tokens(&body),
                body_request_tokens(&body),
            ));
        }
        if messages_contain(&body, "earlier tool-call messages omitted") {
            self.old_placeholder_seen.store(true, Ordering::SeqCst);
        }
        if has_marker {
            if messages_contain(&body, TASK) {
                self.task_in_marker_request.store(true, Ordering::SeqCst);
            }
            let summary_needle = if self.static_marker_instead {
                "Summary generation was unavailable."
            } else {
                CANNED_SUMMARY
            };
            if messages_contain(&body, summary_needle) {
                self.summary_in_marker_request.store(true, Ordering::SeqCst);
            }
            return ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "message": { "content": self.final_answer }
            }));
        }
        if body.get("tools").is_some() {
            // #2637: a bare `read_file` repeat is NEVER refused — every
            // repeat gets the full content back (cached or fresh), so this
            // fixture's pre-compaction growth is unaffected by the guard.
            let call = if self.search {
                serde_json::json!({ "name": "text_search", "arguments": { "query": "newt", "path": "wide.txt" } })
            } else {
                serde_json::json!({ "name": "read_file", "arguments": { "path": "big.txt" } })
            };
            ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "message": { "content": "", "tool_calls": [{ "function": call }]}
            }))
        } else {
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({ "message": { "content": "cap exit" } }))
        }
    }
}

/// THE B5 acceptance property: compression fires on a long tool-heavy
/// conversation and the original task text still reaches the next
/// request — summarized, not discarded.
#[tokio::test]
async fn active_task_survives_compression() {
    let server = MockServer::start().await;
    let log = Arc::new(Mutex::new(Vec::new()));
    let task_in_marker = Arc::new(AtomicBool::new(false));
    let summary_in_marker = Arc::new(AtomicBool::new(false));
    let old_placeholder = Arc::new(AtomicBool::new(false));
    Mock::given(method("POST"))
        .and(path("/api/chat"))
        .respond_with(GauntletResponder {
            final_answer: "the marker is GAUNTLET-7f3d9c".into(),
            log: log.clone(),
            task_in_marker_request: task_in_marker.clone(),
            summary_in_marker_request: summary_in_marker.clone(),
            old_placeholder_seen: old_placeholder.clone(),
            static_marker_instead: false,
            search: false,
        })
        .mount(&server)
        .await;

    let ws = gauntlet_workspace();
    let workspace = ws.path().to_string_lossy().to_string();
    let messages = gauntlet_messages_with_history(ws.path(), 4);
    let caveats = Caveats::top();
    let uri = server.uri();
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let summarizer = canned_summarizer(prompts.clone());
    let mut compress_state = CompressState::new();
    let mut c = ctx(&uri, &messages, &caveats, &workspace);
    // Repeated reads supply compression pressure here; action reminders are
    // a separate policy with their own wire tests. Their wording/initiative
    // must not determine this fixture's reclaim ratio or compression boundary.
    c.action_nudges = false;
    // The trigger is a complete-request ceiling, including the expanded
    // builtin tool catalog. Derive it as the live catalog weight plus ~5k
    // message tokens of headroom (a catalog-INDEPENDENT offset), so completed
    // history fits before fresh reads trigger the summarizing pass; catalog
    // growth shifts the threshold with it. The
    // >40% reclaim assertion below still measures actual dispatched
    // requests.
    c.mid_loop_trim_tokens = Some(
        builtin_catalog_tokens(PromptDisposition::Act)
            + prompt_read::response_repository_policy_tokens()
            + 5_600,
    );
    assert!(
        initial_request_budget(&messages, TASK, &workspace).saturating_sub(1)
            <= c.mid_loop_trim_tokens.unwrap(),
        "completed history must fit initially; fresh reads trigger the compression"
    );
    c.summarizer = Some(&*summarizer);
    c.compress_state = Some(&mut compress_state);
    let (reply, _streamed, _usage, hallu) = chat_complete(c, &mut NoMcp)
        .await
        .expect("chat_complete should succeed");

    // The turn completed with a real answer, not a cap/diagnostic exit.
    assert_eq!(
        crate::agentic::model_explanation(&reply),
        "the marker is GAUNTLET-7f3d9c"
    );
    assert_eq!(hallu, 0);

    // The summarizer ran exactly once and its request carried the
    // original task verbatim (the verbatim-Active-Task anchor).
    let prompts = prompts.lock().unwrap();
    assert_eq!(prompts.len(), 1, "one compression, one summary request");
    assert!(
        prompts[0].contains(TASK),
        "summary request must quote the task verbatim"
    );

    // The post-compression request still carried the task AND the
    // summary, wrapped in the marker — summarize, don't discard.
    assert!(task_in_marker.load(Ordering::SeqCst), "B5 property");
    assert!(summary_in_marker.load(Ordering::SeqCst));
    assert!(
        !old_placeholder.load(Ordering::SeqCst),
        "the old amputation placeholder must never be dispatched"
    );

    // Reclaim numbers: the compressed request must be materially smaller
    // than the largest pre-compression request.
    let log = log.lock().unwrap();
    let before = log
        .iter()
        .filter(|(m, ..)| !m)
        .map(|&(_, t, _)| t)
        .max()
        .expect("pre-compression requests were dispatched");
    let after = log
        .iter()
        .find(|(m, ..)| *m)
        .map(|&(_, t, _)| t)
        .expect("a compressed request was dispatched");
    println!("e2e reclaim: ~{before} -> ~{after} est. message tokens");
    let fixed = prompt_read::response_repository_policy_tokens();
    let reclaimable_before = before.saturating_sub(fixed);
    let reclaimable_after = after.saturating_sub(fixed);
    assert!(
        reclaimable_after < reclaimable_before * 6 / 10,
        "compression must reclaim >40% of the non-policy messages here \
             (got {before} -> {after}, fixed policy ~{fixed})"
    );
}

/// THE B6 regression (#282): a FIRST-turn request on a fresh capability
/// cache (no `max_ok_input`, no `safe_context`) whose history exceeds the
/// `num_ctx` ceiling must compress BEFORE dispatch and dispatch under the
/// ceiling. Pre-fix, `send_budget` was `None` here — the after-benchmark
/// measured all 10 B6 runs shipping ~41k-token requests into a forced
/// 6,144 window with zero compression events (8/10 silently wrong),
/// because the `num_ctx` newt itself sent fed into nothing.
#[tokio::test]
async fn first_turn_over_num_ctx_ceiling_compresses_before_dispatch() {
    let _settings = super::http_loop_tests::default_loop_settings();
    let server = MockServer::start().await;
    let log = Arc::new(Mutex::new(Vec::new()));
    let task_in_marker = Arc::new(AtomicBool::new(false));
    let summary_in_marker = Arc::new(AtomicBool::new(false));
    let old_placeholder = Arc::new(AtomicBool::new(false));
    Mock::given(method("POST"))
        .and(path("/api/chat"))
        .respond_with(GauntletResponder {
            final_answer: "the marker is GAUNTLET-7f3d9c".into(),
            log: log.clone(),
            task_in_marker_request: task_in_marker.clone(),
            summary_in_marker_request: summary_in_marker.clone(),
            old_placeholder_seen: old_placeholder.clone(),
            static_marker_instead: false,
            search: false,
        })
        .mount(&server)
        .await;

    // The B6 shape, condensed: turn 1 of a fresh process already carries
    // a history far over the forced window (a restored conversation whose
    // assistant replies dumped file contents) — ~34k chars ≈ 9k estimated
    // tokens against a 6,144 num_ctx. The task itself is small and sits
    // up front (the protected head), the bulk is summarizable middle, and
    // the recent tail is small — compression CAN reach the budget here,
    // so a still-over-budget dispatch would be a wiring failure, not an
    // incompressibility artifact.
    let filler = "the quick brown newt reads three fifty-kilobyte fixtures\n".repeat(50);
    let mut messages = vec![MemMessage::system("you are a test"), MemMessage::user(TASK)];
    for _ in 0..12 {
        messages.push(MemMessage::assistant(format!("file contents: {filler}")));
        messages.push(MemMessage::user("continue"));
    }

    let ws = gauntlet_workspace();
    let workspace = ws.path().to_string_lossy().to_string();
    let caveats = Caveats::top();
    let uri = server.uri();
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let summarizer = canned_summarizer(prompts.clone());
    let mut compress_state = CompressState::new();
    let mut c = ctx(&uri, &messages, &caveats, &workspace);
    // First turn of a fresh session: NO capability-cache numbers, NO
    // token threshold — pre-#282 nothing armed the trigger. The only
    // ceiling in play is the num_ctx the loop itself is about to send.
    c.max_ok_input = None;
    c.safe_context = None;
    c.mid_loop_trim_tokens = None;
    // The expanded always-on catalog plus the exact prompt/card needs
    // ~3.5k tokens by itself. Derive the window from the live catalog:
    // reserve ~1,130 tokens of headroom above it (a catalog-INDEPENDENT
    // figure sized for the compressed head/card/summary/tail) as the input
    // ceiling, then back out the num_ctx that yields it. So the truthful
    // input budget tracks catalog growth while still forcing this ~12k-token
    // full request through compression before its first dispatch. (At
    // today's catalog this reproduces the historical 6,144 num_ctx /
    // 4,915-token ceiling.)
    let input_ceiling = builtin_catalog_tokens(PromptDisposition::Act)
        + prompt_read::response_repository_policy_tokens()
        + 1_130
        + observed_note_tokens(&workspace);
    let num_ctx = (input_ceiling * 100).div_ceil(c.input_ceiling_pct as usize) as u32;
    // The actual ceiling the loop derives (`num_ctx_input_ceiling`), reused
    // by the fit assertion below so budget and check stay in lockstep.
    let ceiling = num_ctx as usize * c.input_ceiling_pct as usize / 100;
    c.num_ctx = Some(num_ctx);
    c.summarizer = Some(&*summarizer);
    c.compress_state = Some(&mut compress_state);
    let (reply, _streamed, _usage, _hallu) = chat_complete(c, &mut NoMcp)
        .await
        .expect("the first turn must complete");

    // The turn produced the real answer (visibly degraded, not silently
    // wrong: compression ran and the model answered from the summary).
    assert_eq!(
        crate::agentic::model_explanation(&reply),
        "the marker is GAUNTLET-7f3d9c"
    );

    // Compression fired BEFORE the first dispatch: the summarizer ran,
    // and the VERY FIRST request the backend ever saw already carried
    // the compaction marker. Step 24.4 (#559): this ~34k-char middle now
    // exceeds the per-request cap, so the ONE compression event issues
    // several BOUNDED chunk + reduce summary requests instead of a single
    // truncated one — assert ≥1 (the before-dispatch guarantee is the
    // `first_had_marker` check below), not exactly one.
    assert!(
        !prompts.lock().unwrap().is_empty(),
        "compression ran before the first dispatch (≥1 bounded summary request)"
    );
    let log = log.lock().unwrap();
    let (first_had_marker, first_message_tokens, first_request_tokens) =
        *log.first().expect("at least one request dispatched");
    assert!(
        first_had_marker,
        "B6: the first dispatched request must already be compressed — \
             pre-#282 it went out raw at ~9k tokens"
    );

    // And the COMPLETE request dispatched under the ceiling
    // (`input_ceiling_pct`% of the derived num_ctx). Counting only messages
    // here would hide the catalog cost.
    assert!(
        first_request_tokens <= ceiling,
        "first dispatch must fit the num_ctx input ceiling \
             (got ~{first_request_tokens} est. full-request tokens, \
              including ~{first_message_tokens} message tokens, > {ceiling})"
    );

    // Summarize-don't-discard still holds on the turn-1 path.
    assert!(task_in_marker.load(Ordering::SeqCst), "task survives");
    assert!(summary_in_marker.load(Ordering::SeqCst), "summary present");
    assert!(!old_placeholder.load(Ordering::SeqCst));
}

/// Summarizer endpoint returns 500 → the static marker is dispatched
/// instead and the turn still completes (never aborts).
#[tokio::test]
async fn summarizer_500_degrades_to_static_marker_and_turn_completes() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/summarize"))
        .respond_with(ResponseTemplate::new(500).set_body_string("boom"))
        .mount(&server)
        .await;
    let log = Arc::new(Mutex::new(Vec::new()));
    let task_in_marker = Arc::new(AtomicBool::new(false));
    let static_in_marker = Arc::new(AtomicBool::new(false));
    let old_placeholder = Arc::new(AtomicBool::new(false));
    Mock::given(method("POST"))
        .and(path("/api/chat"))
        .respond_with(GauntletResponder {
            final_answer: "completed despite summarizer outage".into(),
            log: log.clone(),
            task_in_marker_request: task_in_marker.clone(),
            summary_in_marker_request: static_in_marker.clone(),
            old_placeholder_seen: old_placeholder.clone(),
            static_marker_instead: true,
            search: false,
        })
        .mount(&server)
        .await;

    // A summarizer that really performs the HTTP call — and gets a 500.
    let attempts = Arc::new(AtomicUsize::new(0));
    let summarize_url = format!("{}/summarize", server.uri());
    let attempts_in = attempts.clone();
    let summarizer: Summarizer = Box::new(move |prompt: String| {
        let url = summarize_url.clone();
        let attempts = attempts_in.clone();
        Box::pin(async move {
            attempts.fetch_add(1, Ordering::SeqCst);
            let resp = reqwest::Client::new()
                .post(&url)
                .body(prompt)
                .send()
                .await?;
            if !resp.status().is_success() {
                anyhow::bail!("summarizer endpoint {}", resp.status());
            }
            Ok((resp.text().await?, None))
        })
    });

    let ws = gauntlet_workspace();
    let workspace = ws.path().to_string_lossy().to_string();
    let messages = gauntlet_messages_with_history(ws.path(), 1);
    let caveats = Caveats::top();
    let uri = server.uri();
    let mut compress_state = CompressState::new();
    let mut c = ctx(&uri, &messages, &caveats, &workspace);
    // Isolate outage recovery from read-only reminders and the separately
    // tested post-compaction action directive. Keep the exact hard ceiling.
    c.action_nudges = false;
    // The complete-request gate now honestly includes the advertised
    // schemas. Derive the threshold as the live catalog weight plus a
    // ~1.8k-token sliver (a catalog-INDEPENDENT offset) that holds the task
    // plus the static fallback marker, so this test keeps isolating a
    // summarizer failure rather than tipping into an irreducible-window
    // refusal as the catalog grows. (Reproduces the historical 5,600 at
    // today's catalog size.)
    c.mid_loop_trim_tokens = Some(
        builtin_catalog_tokens(PromptDisposition::Act)
            + prompt_read::response_repository_policy_tokens()
            + 1_815
            + observed_note_tokens(&workspace),
    );
    assert!(
        initial_request_budget(&messages, TASK, &workspace).saturating_sub(1)
            <= c.mid_loop_trim_tokens.unwrap(),
        "completed history must fit initially; a fresh read triggers outage recovery"
    );
    c.summarizer = Some(&*summarizer);
    c.compress_state = Some(&mut compress_state);
    let ledger = std::sync::Mutex::new(crate::attempts::AttemptLedger::default());
    c.attempt_ledger = Some(&ledger);
    let (reply, _, _, _) = chat_complete(c, &mut NoMcp)
        .await
        .expect("a summarizer failure must never abort the turn");

    assert_eq!(
        crate::agentic::model_explanation(&reply),
        "completed despite summarizer outage"
    );
    // #2313 (b1a): with compaction in the turn, the primary rounds are still
    // exactly the attempts: attempts == requests on `/api/chat`, keyed by
    // their bodies. b3's red: the summarizer's own `/summarize` request is not
    // an attempt yet; once the producer wrapper lands, attempts must equal
    // EVERY received request here.
    let received = server.received_requests().await.expect("journal");
    let mut wire: Vec<_> = received
        .iter()
        .filter(|r| r.url.path() == "/api/chat")
        .map(|r| content_addressable::RawContentId::from_content(&r.body))
        .collect();
    assert!(
        received
            .iter()
            .all(|r| matches!(r.url.path(), "/api/chat" | "/summarize")),
        "no path beyond the rounds and the summarizer"
    );
    let mut recorded: Vec<_> = ledger
        .lock()
        .unwrap()
        .records()
        .map(|r| r.key.request)
        .collect();
    wire.sort();
    recorded.sort();
    assert_eq!(recorded, wire, "primary attempts == /api/chat requests");
    assert!(
        attempts.load(Ordering::SeqCst) >= 1,
        "the summarizer endpoint must have been attempted"
    );
    assert!(
        static_in_marker.load(Ordering::SeqCst),
        "the static fallback marker must reach the model"
    );
    assert!(task_in_marker.load(Ordering::SeqCst), "task still anchored");
    assert!(!old_placeholder.load(Ordering::SeqCst));
}

/// A fitting static fallback must not become an impossible request merely
/// because the optional action continuation is appended afterward.
#[tokio::test]
async fn optional_continuation_cannot_abort_a_fitting_static_fallback() {
    let _settings = crate::test_guard::GlobalSettingsGuard::acquire();
    crate::initiative::set_initiative_config(Default::default());
    let _initiative = crate::initiative::scoped_effective_initiative(crate::Initiative::Measured);
    let server = MockServer::start().await;
    let log = Arc::new(Mutex::new(Vec::new()));
    let task_in_marker = Arc::new(AtomicBool::new(false));
    let static_in_marker = Arc::new(AtomicBool::new(false));
    Mock::given(method("POST"))
        .and(path("/api/chat"))
        .respond_with(GauntletResponder {
            final_answer: "completed with action nudges enabled".into(),
            log: log.clone(),
            task_in_marker_request: task_in_marker.clone(),
            summary_in_marker_request: static_in_marker.clone(),
            old_placeholder_seen: Arc::new(AtomicBool::new(false)),
            static_marker_instead: true,
            search: true,
        })
        .mount(&server)
        .await;
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_in = attempts.clone();
    let summarizer: Summarizer = Box::new(move |_| {
        attempts_in.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { anyhow::bail!("fixture summarizer unavailable") })
    });
    let ws = gauntlet_workspace();
    // One text_search page (25 matches) about the size of big.txt read whole.
    let wide = "the quick brown newt compresses context without discarding it ".repeat(2);
    std::fs::write(ws.path().join("wide.txt"), format!("{wide}\n").repeat(25)).unwrap();
    let workspace = ws.path().to_string_lossy().to_string();
    let messages = msgs();
    let caveats = Caveats::top();
    let uri = server.uri();
    let mut state = CompressState::new();
    let mut c = ctx(&uri, &messages, &caveats, &workspace);
    assert!(
        c.action_nudges,
        "this regression must exercise the live continuation"
    );
    // Preserve the observed tight ceiling, derived from the current catalog.
    let ceiling = builtin_catalog_tokens(PromptDisposition::Act)
        + prompt_read::response_repository_policy_tokens()
        + 1_815
        + observed_note_tokens(&workspace);
    c.mid_loop_trim_tokens = Some(ceiling);
    c.summarizer = Some(&*summarizer);
    c.compress_state = Some(&mut state);
    let (reply, _, _, _) = chat_complete(c, &mut NoMcp)
        .await
        .expect("optional harness guidance must not abort a fitting fallback");
    assert_eq!(
        crate::agentic::model_explanation(&reply),
        "completed with action nudges enabled"
    );
    assert!(attempts.load(Ordering::SeqCst) > 0);
    assert!(task_in_marker.load(Ordering::SeqCst));
    assert!(static_in_marker.load(Ordering::SeqCst));
    let requests = server.received_requests().await.unwrap();
    let fallback = requests
        .iter()
        .map(body_json)
        .find(|body| messages_contain(body, SUMMARY_PREFIX))
        .expect("the real provider request must receive the static fallback");
    assert!(!messages_contain(&fallback, compress::CONTINUATION_PREFIX));
    assert!(requests
        .iter()
        .all(|request| body_request_tokens(&body_json(request)) <= ceiling));
}

/// OpenAI-path mirror: the same pipeline serves the second loop — the
/// marker + anchored task reach the post-compression request.
struct OpenAiGauntletResponder {
    final_answer: String,
    task_in_marker_request: Arc<AtomicBool>,
    summary_in_marker_request: Arc<AtomicBool>,
    directive_in_marker_request: Arc<AtomicBool>,
}

impl Respond for OpenAiGauntletResponder {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let body = body_json(req);
        if messages_contain(&body, SUMMARY_PREFIX) {
            if messages_contain(&body, TASK) {
                self.task_in_marker_request.store(true, Ordering::SeqCst);
            }
            if messages_contain(&body, CANNED_SUMMARY) {
                self.summary_in_marker_request.store(true, Ordering::SeqCst);
            }
            if messages_contain(&body, compress::CONTINUATION_PREFIX) {
                self.directive_in_marker_request
                    .store(true, Ordering::SeqCst);
            }
            return ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "choices": [{ "message": { "content": self.final_answer } }]
            }));
        }
        if body.get("tools").is_some() {
            ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "choices": [{ "message": {
                    "content": null,
                    "tool_calls": [{
                        "id": "call_1",
                        "type": "function",
                        "function": { "name": "read_file", "arguments": "{\"path\":\"big.txt\"}" }
                    }]
                }}]
            }))
        } else {
            ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "choices": [{ "message": { "content": "cap exit" } }]
            }))
        }
    }
}

#[tokio::test]
async fn openai_loop_compresses_with_the_same_pipeline() {
    let _settings = super::http_loop_tests::default_loop_settings();
    let server = MockServer::start().await;
    let task_in_marker = Arc::new(AtomicBool::new(false));
    let summary_in_marker = Arc::new(AtomicBool::new(false));
    let directive_in_marker = Arc::new(AtomicBool::new(false));
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(OpenAiGauntletResponder {
            final_answer: "openai: marker is GAUNTLET-7f3d9c".into(),
            task_in_marker_request: task_in_marker.clone(),
            summary_in_marker_request: summary_in_marker.clone(),
            directive_in_marker_request: directive_in_marker.clone(),
        })
        .mount(&server)
        .await;

    let ws = gauntlet_workspace();
    let workspace = ws.path().to_string_lossy().to_string();
    let messages = msgs();
    let caveats = Caveats::top();
    let uri = server.uri();
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let summarizer = canned_summarizer(prompts.clone());
    let mut compress_state = CompressState::new();
    let mut c = ctx(&uri, &messages, &caveats, &workspace);
    c.kind = BackendKind::Openai;
    c.api_key = Some("sk-test");
    c.summarizer = Some(&*summarizer);
    c.compress_state = Some(&mut compress_state);
    // Drive the count trigger: structural pruning shortens read results but
    // cannot reduce message cardinality, so the shared summary stage must
    // run on this wire too.
    c.mid_loop_trim_tokens = None;
    c.mid_loop_trim_threshold = 8;
    let (reply, _, _, _) = chat_complete(c, &mut NoMcp)
        .await
        .expect("openai loop should succeed");

    assert_eq!(
        crate::agentic::model_explanation(&reply),
        "openai: marker is GAUNTLET-7f3d9c"
    );
    assert!(!prompts.lock().unwrap().is_empty(), "summarizer engaged");
    assert!(task_in_marker.load(Ordering::SeqCst));
    assert!(summary_in_marker.load(Ordering::SeqCst));
    // This compaction fired MID-TURN (tool rounds preceded it), so the
    // real pipeline outcome must also carry the act-now continuation
    // directive to the wire (commit 2's seam, exercised end to end).
    assert!(
        directive_in_marker.load(Ordering::SeqCst),
        "the post-compaction act-now directive must reach the wire"
    );
}

// -----------------------------------------------------------------------
// Multi-compression long-haul regressions (review of PR #267, F1/F2/N3):
// the original suite never exercised a SECOND compression — the gap that
// let the self-poisoning boundary bug through.
// -----------------------------------------------------------------------

/// Per-request long-haul observations: `(dispatched message count, the
/// last tool-role message's content — the freshest result)`. #2555: the
/// FULL content (not just its length) is kept so assertions can tell a
/// steered repeat-read (short, names the tool) apart from a corrupted or
/// truncated fresh result, which a bare length could not.
type HaulLog = Arc<Mutex<Vec<(usize, Option<String>)>>>;

/// Endless-work responder: each round calls a (hallucinated) write-ish
/// tool and then `read_file` of `path` while tools are offered (the loop
/// runs to its round cap), answering only the cap-exit tools-disabled
/// completion. The non-read-only call keeps the loop's read-only nudge
/// quiet — no intervening user messages, the regime the reviewer's F1
/// traces locked up in (a periodic nudge would hand the boundary a fresh
/// anchor and mask the bug). Logs, per tool-offering request, the
/// dispatched message count and the length of the LAST tool-role message
/// — the freshest result the model is about to read.
struct LongHaulResponder {
    path: &'static str,
    log: HaulLog,
}

impl Respond for LongHaulResponder {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let body = body_json(req);
        if body.get("tools").is_some() {
            let empty = Vec::new();
            let msgs = body["messages"].as_array().unwrap_or(&empty);
            let last_tool_content = msgs
                .iter()
                .rev()
                .find(|m| m["role"].as_str() == Some("tool"))
                .and_then(|m| m["content"].as_str())
                .map(str::to_string);
            self.log
                .lock()
                .unwrap()
                .push((msgs.len(), last_tool_content));
            ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "message": { "content": "", "tool_calls": [
                    { "function": { "name": "apply_patch", "arguments": {} } },
                    { "function": { "name": "read_file", "arguments": { "path": self.path } } }
                ]}
            }))
        } else {
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({ "message": { "content": "long haul done" } }))
        }
    }
}

/// #2637: a bare `read_file` repeat is NEVER refused any more (the doctrine
/// fix) — every round's freshest tool-role message must be the exact, full
/// file content, whether served from the cache or from a real re-read.
/// There is no "steered" shape left to classify; anything that is not the
/// expected content is a bug (truncation, corruption, or a stray refusal).
fn assert_haul_round_is_full_content(round: usize, expected: &str, content: &str) {
    assert_eq!(
        content, expected,
        "round {round}: a bare read_file repeat must return the exact file content \
         (cached or fresh) — #2637 doctrine forbids ever refusing it"
    );
}

/// Three prior turns, then the active task — the reviewer's multi-turn
/// shape (the last REAL user message sits deep before the tool rounds).
fn multi_turn_msgs() -> Vec<MemMessage> {
    vec![
        MemMessage::system("you are a test"),
        MemMessage::user("prior turn: inspect the workspace"),
        MemMessage::assistant("inspected — looks healthy"),
        MemMessage::user("prior turn: run the linters"),
        MemMessage::assistant("linters are green"),
        MemMessage::user("prior turn: sketch a fix"),
        MemMessage::assistant("sketched in my head"),
        MemMessage::user(TASK),
    ]
}

/// Leave exactly one estimated token of room for the initial request. This
/// keeps the hard-budget regressions coupled to the live advertised tool
/// catalog rather than a stale numeric snapshot of its schema overhead.
// Price the real host note so tight-budget tests still exercise their named
// boundary rather than failing on unaccounted mandatory request overhead.
pub(super) fn add_observed_note(
    messages: &mut Vec<serde_json::Value>,
    task: &str,
    workspace: &str,
) {
    let claims = claim_check::TurnClaims::capture(workspace, &crate::Scope::All, None);
    let mut projection = semantic_pins::Projection::default();
    projection.planning = output_budget::guidance(
        None,
        None,
        std::path::Path::new(workspace),
        &crate::Scope::All,
        crate::tokens::TokenEstimation::default(),
        &Default::default(),
    );
    semantic_pins::refresh(
        &mut projection,
        None,
        messages,
        prompt_read::PromptReadContext::new(None, task, None),
        None,
        &claims,
        workspace,
        &crate::Scope::All,
    )
    .unwrap();
}

pub(super) fn observed_note_tokens(workspace: &str) -> usize {
    let mut messages = Vec::new();
    add_observed_note(&mut messages, TASK, workspace);
    estimate_tokens(&messages, crate::tokens::TokenEstimation::default())
}

fn initial_request_budget(messages: &[MemMessage], task: &str, workspace: &str) -> usize {
    let tools = merged_tool_definitions(
        &NoMcp,
        false,
        false,
        false,
        None,
        false,
        false,
        false,
        false,
        false,
        false,
        false,
        Default::default(),
        crate::agentic::shell_dialect_sentence(false, false),
    );
    let mut wire_messages: Vec<serde_json::Value> = messages
            .iter()
            .map(|message| {
                serde_json::json!({"role": message.role.as_str(), "content": message.content})
            })
            .collect();
    let receipt = crate::TurnPromptContext::ephemeral_operator(
        "ephemeral-headless",
        task.as_bytes().to_vec(),
        task.as_bytes().to_vec(),
    );
    prompt_read::ensure_active_prompt_card(
        &mut wire_messages,
        prompt_read::PromptReadContext::new(Some(&receipt), task, None),
        None,
        &Default::default(),
    );
    add_observed_note(&mut wire_messages, task, workspace);
    estimate_request_tokens(
        &wire_messages,
        Some(&tools),
        crate::tokens::TokenEstimation::default(),
    )
    .saturating_add(1)
}

/// Drive `rounds` tool rounds under count-only compression pressure.
/// Returns `(per-request log, summarizer invocations, reply, latched)`.
async fn run_long_haul(
    mem_messages: Vec<MemMessage>,
    rounds: usize,
    threshold: usize,
    file: &'static str,
    content: &str,
) -> (Vec<(usize, Option<String>)>, usize, String, bool) {
    let server = MockServer::start().await;
    let log = Arc::new(Mutex::new(Vec::new()));
    Mock::given(method("POST"))
        .and(path("/api/chat"))
        .respond_with(LongHaulResponder {
            path: file,
            log: log.clone(),
        })
        .mount(&server)
        .await;
    let ws = tempfile::TempDir::new().unwrap();
    std::fs::write(ws.path().join(file), content).unwrap();
    let workspace = ws.path().to_string_lossy().to_string();
    let caveats = Caveats::top();
    let uri = server.uri();
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let summarizer = canned_summarizer(prompts.clone());
    let mut compress_state = CompressState::new();
    let mut c = ctx(&uri, &mem_messages, &caveats, &workspace);
    // Repeated reads here exercise compression through the configured round cap.
    c.no_progress = DISABLED_BRAKE;
    c.max_tool_rounds = rounds;
    c.mid_loop_trim_threshold = threshold;
    c.mid_loop_trim_tokens = None; // count-only: the F1/F2 regime
    c.summarizer = Some(&*summarizer);
    c.compress_state = Some(&mut compress_state);
    let (reply, _, _, _) = chat_complete(c, &mut NoMcp)
        .await
        .expect("the long haul must complete");
    let log = log.lock().unwrap().clone();
    let calls = prompts.lock().unwrap().len();
    (log, calls, reply, compress_state.is_disabled())
}

/// F1 regression (i) — the reviewer's single-turn trace: 4 KB read_file
/// results to round 40 under the count-only trigger. Pre-fix, the second
/// compression anchored on its own summary: the count never shrank again
/// (65 messages at round 40), the summarizer re-fired per round, and the
/// fresh 4 KB result was one-lined before every dispatch from round ~20
/// — the model could never read anything for the rest of the turn.
#[tokio::test]
async fn forty_rounds_single_turn_stay_bounded_with_fresh_results_intact() {
    let line = "the quick brown newt compresses context without discarding it\n";
    let threshold = 15usize;
    let (log, summarizer_calls, reply, latched) =
        run_long_haul(msgs(), 40, threshold, "big.txt", &line.repeat(64)).await;

    assert_eq!(crate::agentic::model_explanation(&reply), "long haul done");
    assert!(!latched, "count-only pressure must never latch anti-thrash");
    assert_eq!(log.len(), 40, "all 40 tool rounds dispatched");
    // #2637: `read_file{"path":"big.txt"}` repeats byte-for-byte every
    // round. It is NEVER refused — every round from the 2nd on carries a
    // prior tool result, and it is always the exact file content, whether
    // served from the cache or by a real re-read (a compaction released the
    // memo). Round 0's request has no prior tool result yet (nothing has
    // run), so its `last_tool` is legitimately `None`.
    let mut fresh_rounds = 0;
    for (round, (len, last_tool)) in log.iter().enumerate() {
        assert!(
            *len <= threshold + 6,
            "round {round}: dispatched {len} messages — the count must stay \
                 bounded after every compression (threshold {threshold} + slack)"
        );
        match last_tool {
            Some(content) => {
                assert_haul_round_is_full_content(round, &line.repeat(64), content);
                fresh_rounds += 1;
            }
            None => assert_eq!(round, 0, "only round 0 may lack a prior tool result"),
        }
    }
    assert_eq!(
        fresh_rounds,
        log.len() - 1,
        "every round but the first must carry the full read_file content — #2637: never refused"
    );
    assert!(summarizer_calls >= 2, "the long haul compresses repeatedly");
    assert!(
        summarizer_calls <= 16,
        "summarizer invocations must be bounded, not per-round \
             (got {summarizer_calls} in 40 rounds)"
    );
    let max_len = log.iter().map(|(l, _)| *l).max().unwrap();
    println!(
        "forty-round trace: max dispatched len {max_len}, \
             summarizer calls {summarizer_calls}"
    );
}

/// F1 regression (ii) — the reviewer's multi-turn trace: 3 prior turns,
/// then 30 tool rounds. Pre-fix the regime locked in at round ~9 (the
/// anchor pinned the current task, the middle shrank to the previous
/// summary alone, nothing could ever shrink) and the summarizer re-ran
/// almost every round (71 invocations in 80 rounds).
#[tokio::test]
async fn thirty_rounds_multi_turn_stay_bounded_with_fresh_results_intact() {
    let line = "the quick brown newt compresses context without discarding it\n";
    let threshold = 15usize;
    let (log, summarizer_calls, reply, latched) = run_long_haul(
        multi_turn_msgs(),
        30,
        threshold,
        "big.txt",
        &line.repeat(64),
    )
    .await;

    assert_eq!(crate::agentic::model_explanation(&reply), "long haul done");
    assert!(!latched, "count-only pressure must never latch anti-thrash");
    assert_eq!(log.len(), 30, "all 30 tool rounds dispatched");
    // #2637: see the sibling forty-round test — an identical `read_file` is
    // NEVER refused, so every round but the first (no prior tool result yet)
    // carries the full, exact content.
    let mut fresh_rounds = 0;
    for (round, (len, last_tool)) in log.iter().enumerate() {
        assert!(
            *len <= threshold + 6,
            "round {round}: dispatched {len} messages — bounded"
        );
        match last_tool {
            Some(content) => {
                assert_haul_round_is_full_content(round, &line.repeat(64), content);
                fresh_rounds += 1;
            }
            None => assert_eq!(round, 0, "only round 0 may lack a prior tool result"),
        }
    }
    assert_eq!(
        fresh_rounds,
        log.len() - 1,
        "every round but the first must carry the full read_file content — #2637: never refused"
    );
    assert!(summarizer_calls >= 2);
    assert!(
        summarizer_calls <= 14,
        "summarizer invocations must be bounded, not per-round \
             (got {summarizer_calls} in 30 rounds)"
    );
    let max_len = log.iter().map(|(l, _)| *l).max().unwrap();
    println!(
        "thirty-round multi-turn trace: max dispatched len {max_len}, \
             summarizer calls {summarizer_calls}"
    );
}

/// #2637 / #2555: exercises the REAL production release hook
/// (`record_compaction_artifact` → `RepeatCallGuard::release_read_memos`,
/// mod.rs ~5349) through the actual chat loop, instead of calling
/// `RepeatCallGuard` methods by hand (that version was tautological — see
/// the removed `repeat_call_guard_tests::
/// compaction_committed_forces_fresh_read_rejected_preserves_memo`).
///
/// A bare repeated `read_file` of an UNCHANGED file is never refused
/// (#2637) and serves byte-identical content whether from the memo or a
/// genuine re-read (`ReadScope::content_id_of` re-verifies the memoized
/// content id against the file's actual current bytes on every cache
/// lookup, so a content mismatch would already force a real read
/// independent of this hook — that path can't observe the release call at
/// all). The signal that DOES distinguish them is `ToolEvent::from_cache`:
/// the `cached_read` call site stamps it `true` and a real execution never
/// sets it — deterministic, unlike the `duration_ms == Some(0)` shape this
/// test used to key on (a real sub-millisecond read also records zero).
/// Immediately after a COMMITTED compaction (the summarizer having just
/// fired), the guard must have dropped the memo, so that round's
/// `read_file` must NOT be `from_cache`; every other round (content held
/// constant throughout) must be, checked per round rather than in
/// aggregate.
#[tokio::test]
async fn compaction_release_forces_a_real_read_not_a_cache_hit() {
    let line = "the quick brown newt compresses context without discarding it\n";
    let threshold = 15usize;
    let file = "big.txt";
    let rounds = 40;

    let server = MockServer::start().await;
    let log = Arc::new(Mutex::new(Vec::new()));
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let summarizer = canned_summarizer(prompts.clone());
    let ws = tempfile::TempDir::new().unwrap();
    std::fs::write(ws.path().join(file), line.repeat(64)).unwrap();
    Mock::given(method("POST"))
        .and(path("/api/chat"))
        .respond_with(LongHaulResponder {
            path: file,
            log: log.clone(),
        })
        .mount(&server)
        .await;
    let workspace = ws.path().to_string_lossy().to_string();
    let caveats = Caveats::top();
    let uri = server.uri();
    let mem_messages = msgs();
    let mut compress_state = CompressState::new();
    let mut events: Vec<crate::ToolEvent> = Vec::new();
    let mut c = ctx(&uri, &mem_messages, &caveats, &workspace);
    c.no_progress = DISABLED_BRAKE;
    c.max_tool_rounds = rounds;
    c.mid_loop_trim_threshold = threshold;
    c.mid_loop_trim_tokens = None;
    c.summarizer = Some(&*summarizer);
    c.compress_state = Some(&mut compress_state);
    c.tool_events = Some(&mut events);
    let (reply, _, _, _) = chat_complete(c, &mut NoMcp)
        .await
        .expect("the long haul must complete");
    assert_eq!(crate::agentic::model_explanation(&reply), "long haul done");

    // Every dispatched round's `read_file` produces exactly one ToolEvent
    // (interleaved with the hallucinated `apply_patch`'s "unknown tool"
    // event, which is not `read_file`). `summarizer_calls` (the number of
    // prompts the canned summarizer recorded) is the number of committed
    // compactions this run.
    let summarizer_calls = prompts.lock().unwrap().len();
    assert!(
        summarizer_calls >= 2,
        "the long haul must trigger at least one committed compaction \
         (got {summarizer_calls} summarizer calls)"
    );
    let read_events: Vec<&crate::ToolEvent> =
        events.iter().filter(|e| e.tool == "read_file").collect();
    // `log` (one entry per dispatched tool-offering round) and `read_events`
    // (one `read_file` ToolEvent per round, per the doc comment above) are
    // index-aligned — required so the per-round pairing below lines up.
    assert_eq!(
        read_events.len(),
        log.lock().unwrap().len(),
        "one read_file ToolEvent must exist per dispatched round"
    );
    // `log[r].0` is the dispatched message COUNT for round r's request — a
    // drop from round r-1 to r means a compaction committed between them
    // (mid-loop compression shrinks the dispatched history; nothing else in
    // this fixture ever shrinks it). That is the per-round commit signal,
    // independent of `tool_events` entirely. Round 0 is excluded (nothing
    // memoized yet, so it proves nothing about the release hook).
    let log = log.lock().unwrap();
    let commits: usize = (1..log.len()).filter(|&r| log[r].0 < log[r - 1].0).count();
    assert_eq!(
        commits, summarizer_calls,
        "the dispatched-length-drop signal must count exactly one commit per \
         summarizer call (got {commits} drops for {summarizer_calls} calls)"
    );
    for round in 1..log.len() {
        let just_committed = log[round].0 < log[round - 1].0;
        let served_from_cache = read_events[round].from_cache;
        assert_eq!(
            served_from_cache,
            !just_committed,
            "round {round}: {}, so its read_file must be {} \
             (from_cache={served_from_cache})",
            if just_committed {
                "a compaction just committed"
            } else {
                "no compaction committed since the previous round"
            },
            if just_committed { "real" } else { "cached" }
        );
    }
}

/// F2 regression — the reviewer's 600-char-results multi-turn shape:
/// count-only compressions whose per-pass reclaim is small must neither
/// latch anti-thrash (silently killing the VRAM guard) nor escalate to
/// the Refused bail — pre-fix this errored the whole turn at round 25
/// with "context exceeds the model's input budget" while the actual
/// context was ~3-5k tokens and NO token threshold was configured.
#[tokio::test]
async fn count_only_low_reclaim_never_latches_or_bails() {
    let (log, _calls, reply, latched) =
        run_long_haul(multi_turn_msgs(), 30, 15, "small.txt", &"x".repeat(600)).await;
    assert_eq!(
        crate::agentic::model_explanation(&reply),
        "long haul done",
        "the turn must complete — no bail"
    );
    assert!(
        !latched,
        "count-only passes must never latch the disable switch"
    );
    assert_eq!(log.len(), 30, "all 30 rounds ran (no Refused early-exit)");
}

// -----------------------------------------------------------------------
// Trailing-group long-hauls (#270 / #285): the read-only-nudge regime the
// #267 re-verifier flagged as untested, and the oversized-single-round
// residual #284's gauntlet measured.
// -----------------------------------------------------------------------

/// Per-request observations for the nudged haul: `(message count, nudge
/// text present, per-result content lengths of the trailing tool group)`.
type NudgedLog = Arc<Mutex<Vec<(usize, bool, Vec<usize>)>>>;

/// Read-only-only responder: every round reads big1 + big2 + small (three
/// read-only calls, no writes), so the loop's read-only nudge fires every
/// few rounds — the regime #270's probe ran in. The #267 long-haul
/// responder deliberately added a write-ish call to keep that nudge quiet
/// and hand the boundary no fresh anchors; this one deliberately does the
/// opposite. Logs, per tool-offering request, the content length of every
/// tool result in the trailing group (everything after the last
/// assistant-with-`tool_calls`).
struct NudgedHaulResponder {
    log: NudgedLog,
    /// The three calls the model issues every round.
    calls: serde_json::Value,
}

impl Respond for NudgedHaulResponder {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let body = body_json(req);
        if body.get("tools").is_some() {
            let empty = Vec::new();
            let msgs = body["messages"].as_array().unwrap_or(&empty);
            let group_start = msgs
                .iter()
                .rposition(|m| m["tool_calls"].as_array().is_some_and(|t| !t.is_empty()))
                .map(|i| i + 1)
                .unwrap_or(msgs.len());
            let group_lens: Vec<usize> = msgs[group_start..]
                .iter()
                .filter(|m| m["role"].as_str() == Some("tool"))
                .filter_map(|m| m["content"].as_str())
                .map(|c| c.chars().count())
                .collect();
            let nudged = messages_contain(&body, "read-only rounds so far");
            self.log
                .lock()
                .unwrap()
                .push((msgs.len(), nudged, group_lens));
            // `role` present like a real Ollama reply — the loop appends
            // this object verbatim and the prune pairing reads the role.
            ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "message": { "role": "assistant", "content": "", "tool_calls": self.calls.clone() }
            }))
        } else {
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({ "message": { "content": "nudged haul done" } }))
        }
    }
}

fn search_calls() -> serde_json::Value {
    let search = |path: &str| {
        serde_json::json!({ "function": { "name": "text_search",
        "arguments": { "query": "fixture", "path": path } } })
    };
    serde_json::json!([search("big1.txt"), search("big2.txt"), search("small.txt")])
}

/// #270 e2e — the test the #267 re-verifier said was missing: a
/// nudge-active long session (read-only rounds only, so the loop injects
/// its stop-exploring user message right before the compression call
/// site every few rounds) under a hard token trigger. Pre-fix, the
/// nudge zeroed the trailing `role == "tool"` count, `keep_last`
/// floored at 2, and BOTH big fresh results were one-lined pre-dispatch
/// on every nudge round. Post-fix the group derives from the assistant
/// turn that issued the calls: the newest member is always whole and
/// the middle member survives every round (#285's within-group reclaim
/// may one-line only the oldest, oldest-first, and only while over
/// budget).
#[tokio::test]
async fn nudged_long_haul_keeps_fresh_group_results_intact() {
    let _settings = super::http_loop_tests::default_loop_settings();
    let server = MockServer::start().await;
    let log: NudgedLog = Arc::new(Mutex::new(Vec::new()));
    Mock::given(method("POST"))
        .and(path("/api/chat"))
        .respond_with(NudgedHaulResponder {
            log: log.clone(),
            calls: search_calls(),
        })
        .mount(&server)
        .await;
    // Distinct contents per file: identical results would engage the
    // dedupe pass, which is not what this test pins.
    let ws = tempfile::TempDir::new().unwrap();
    // #1761: the group comes from text_search, a read-only source that is not
    // sized to the room (read_file is), so the compressor still meets an
    // over-budget fresh group here. 25 hits of ~380-char lines per file, sized like the reads this test was written with.
    std::fs::write(
        ws.path().join("big1.txt"),
        format!(
            "{}\n",
            "the first big fixture keeps unseen results intact ".repeat(7)
        )
        .repeat(25),
    )
    .unwrap();
    std::fs::write(
        ws.path().join("big2.txt"),
        format!(
            "{}\n",
            "the second big fixture must survive every nudge round ".repeat(7)
        )
        .repeat(25),
    )
    .unwrap();
    std::fs::write(
        ws.path().join("small.txt"),
        "the small newest fixture stays whole\n".repeat(5),
    )
    .unwrap();
    let workspace = ws.path().to_string_lossy().to_string();
    let messages = msgs();
    let caveats = Caveats::top();
    let uri = server.uri();
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let summarizer = canned_summarizer(prompts.clone());
    let mut compress_state = CompressState::new();
    let mut c = ctx(&uri, &messages, &caveats, &workspace);
    c.max_tool_rounds = 12;
    // Derive the trigger from the live Always-on catalog (#1387 grew it)
    // plus a catalog-independent headroom for one complete fresh result
    // group — same shape as the other compression-loop fixtures.
    c.mid_loop_trim_tokens = Some(
        builtin_catalog_tokens(PromptDisposition::Act)
            + prompt_read::response_repository_policy_tokens()
            + 4_600,
    );
    c.summarizer = Some(&*summarizer);
    c.compress_state = Some(&mut compress_state);
    let (reply, _, _, _) = chat_complete(c, &mut NoMcp)
        .await
        .expect("the nudged haul must complete");

    assert_eq!(
        crate::agentic::model_explanation(&reply),
        "nudged haul done"
    );
    assert!(
        !compress_state.is_disabled(),
        "real reclaims every round must never latch anti-thrash"
    );
    let log = log.lock().unwrap();
    for (round, entry) in log.iter().enumerate() {
        println!("nudged haul round {round}: {entry:?}");
    }
    assert_eq!(log.len(), 12, "all 12 tool rounds dispatched");
    let nudged_rounds = log.iter().filter(|(_, n, _)| *n).count();
    assert!(
        nudged_rounds >= 2,
        "the read-only nudge regime must actually be active \
             (got {nudged_rounds} nudged requests)"
    );
    for (round, (len, nudged, group_lens)) in log.iter().enumerate() {
        if group_lens.is_empty() {
            continue; // round 0: no tool group yet
        }
        assert_eq!(group_lens.len(), 3, "round {round}: pairing intact");
        // The newest member is ALWAYS whole.
        assert!(
            group_lens[2] > 150,
            "round {round} (nudged={nudged}): the newest fresh result \
                 was destroyed pre-dispatch ({} chars)",
            group_lens[2]
        );
        // The middle member survives too: within-group reclaim is
        // oldest-first and stops at the budget — pre-#270 every nudge
        // round one-lined it ({len} msgs dispatched).
        assert!(
            group_lens[1] > 1_000,
            "round {round} (nudged={nudged}, {len} msgs): the middle \
                 fresh result was destroyed pre-dispatch ({} chars)",
            group_lens[1]
        );
    }
    let max_tokens = log.iter().map(|(l, _, _)| *l).max().unwrap();
    println!(
        "nudged haul trace: {nudged_rounds} nudged rounds, \
             max dispatched len {max_tokens}, group lens e.g. {:?}",
        log.last().unwrap().2
    );
}

/// #1761: the same group and budget as
/// [`nudged_long_haul_keeps_fresh_group_results_intact`], read with read_file.
/// big2 does not fit the room left after big1 when it is read, so it is cut
/// to a page with a footer, and the request after the round fits without the
/// within-group reclaim: big1, the start of big2 and small all arrive. On
/// main big2 was served whole and big1 one-lined afterwards.
#[tokio::test]
async fn a_read_file_group_that_overflows_cuts_the_later_read() {
    let _settings = super::http_loop_tests::default_loop_settings();
    let server = MockServer::start().await;
    let log: NudgedLog = Arc::new(Mutex::new(Vec::new()));
    let read = |path: &str| {
        serde_json::json!({ "function": { "name": "read_file",
        "arguments": { "path": path } } })
    };
    Mock::given(method("POST"))
        .and(path("/api/chat"))
        .respond_with(NudgedHaulResponder {
            log: log.clone(),
            calls: serde_json::json!([read("big1.txt"), read("big2.txt"), read("small.txt")]),
        })
        .mount(&server)
        .await;
    let ws = tempfile::TempDir::new().unwrap();
    std::fs::write(
        ws.path().join("big1.txt"),
        "the first big fixture keeps unseen results intact\n".repeat(200),
    )
    .unwrap();
    std::fs::write(
        ws.path().join("big2.txt"),
        "the second big fixture must survive every nudge round\n".repeat(200),
    )
    .unwrap();
    std::fs::write(
        ws.path().join("small.txt"),
        "the small newest fixture stays whole\n".repeat(5),
    )
    .unwrap();
    let workspace = ws.path().to_string_lossy().to_string();
    let messages = msgs();
    let caveats = Caveats::top();
    let uri = server.uri();
    let mut c = ctx(&uri, &messages, &caveats, &workspace);
    c.max_tool_rounds = 2;
    c.mid_loop_trim_tokens = Some(
        builtin_catalog_tokens(PromptDisposition::Act)
            + prompt_read::response_repository_policy_tokens()
            + 4_600,
    );
    let (reply, _, _, _) = chat_complete(c, &mut NoMcp)
        .await
        .expect("#1761: the request after an overflowing read group must not be refused");
    assert_eq!(
        crate::agentic::model_explanation(&reply),
        "nudged haul done"
    );
    let group = log.lock().unwrap()[1].2.clone();
    println!("read_file group after round 1: {group:?}");
    assert_eq!(group.len(), 3, "pairing intact");
    assert!(
        group[0] >= 10_000,
        "big1 arrives whole, not one-lined: {group:?}"
    );
    assert!(
        group[1] < 10_800 && group[1] > 150,
        "big2 is a cut page: {group:?}"
    );
    assert!(group[2] >= 185, "small arrives whole: {group:?}");
    let requests = server.received_requests().await.unwrap();
    let after_round = body_json(&requests[1]);
    let big2 = after_round["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "tool")
        .nth(1)
        .and_then(|m| m["content"].as_str())
        .unwrap()
        .to_string();
    assert!(
        big2.starts_with("the second big fixture") && big2.contains("call read_file with offset="),
        "big2 is the start of the file with a footer naming the next offset: {big2}"
    );
}

/// Per-request observations for the oversized-round haul: `(est message
/// tokens, a one-lined, b one-lined, c payload intact, task present)`.
type OversizedLog = Arc<Mutex<Vec<(usize, bool, bool, bool, bool)>>>;

/// One round reads three files whose results TOGETHER exceed the model
/// window; answers as soon as the dispatch shows a.txt one-lined.
struct OversizedRoundResponder {
    log: OversizedLog,
}

impl Respond for OversizedRoundResponder {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let body = body_json(req);
        // #1761: the group comes from text_search (read_file is sized to the
        // room now), whose one-liner does not name the file. A member counts
        // as one-lined only when its tool message is present as that
        // one-liner AND its own text is gone, so an empty or missing search
        // result cannot pass for a reclaim.
        let tools: Vec<&str> = body["messages"]
            .as_array()
            .map(|m| {
                m.iter()
                    .filter(|m| m["role"] == "tool")
                    .filter_map(|m| m["content"].as_str())
                    .collect()
            })
            .unwrap_or_default();
        let one_lined = |i: usize, text: &str| {
            tools.len() == 3
                && tools[i].starts_with("[text_search] result elided")
                && !messages_contain(&body, text)
        };
        let a_onelined = one_lined(0, "fixture a arrives first");
        if !body["stream"].as_bool().unwrap_or(false) {
            self.log.lock().unwrap().push((
                body_request_tokens(&body),
                a_onelined,
                one_lined(1, "fixture b arrives second"),
                messages_contain(&body, "NEWEST-PAYLOAD-C-INTACT"),
                messages_contain(&body, TASK),
            ));
        }
        if a_onelined {
            return ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "message": { "content": "the three files are summarized" }
            }));
        }
        if body.get("tools").is_some() {
            // `role` present like a real Ollama reply — the prune
            // pairing needs it to name the file in each one-liner.
            ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "message": { "role": "assistant", "content": "", "tool_calls": [
                    { "function": { "name": "text_search", "arguments": { "query": "fixture|NEWEST", "path": "a.txt" } } },
                    { "function": { "name": "text_search", "arguments": { "query": "fixture|NEWEST", "path": "b.txt" } } },
                    { "function": { "name": "text_search", "arguments": { "query": "fixture|NEWEST", "path": "c.txt" } } }
                ]}
            }))
        } else {
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({ "message": { "content": "cap exit" } }))
        }
    }
}

/// #285 e2e — the B6 residual measured in #284's gauntlet: ONE round's
/// tool group alone exceeds the `num_ctx` ceiling (the only budget in
/// play on a fresh capability cache, #282/#284 wiring untouched).
/// Pre-fix the F1c protection made the group unreclaimable: compression
/// honestly reported "still over budget" and the dispatch shipped
/// over-window into a silent backend truncation. Post-fix the dispatch
/// fits the ceiling: a.txt / b.txt one-lined, c.txt — the newest — intact,
/// the task still present, and the model returns the real answer.
#[tokio::test]
async fn oversized_single_round_dispatches_within_the_window() {
    let _settings = super::http_loop_tests::default_loop_settings();
    let server = MockServer::start().await;
    let log: OversizedLog = Arc::new(Mutex::new(Vec::new()));
    Mock::given(method("POST"))
        .and(path("/api/chat"))
        .respond_with(OversizedRoundResponder { log: log.clone() })
        .mount(&server)
        .await;
    // Three ~7 KB results plus Always-on schemas must exceed the input
    // ceiling before reclaim (B6's shape). Derive num_ctx from the live
    // catalog (#1387 grew Always-on tools) plus fixed headroom so the
    // relative property stays stable as the catalog changes.
    // Distinct contents per file: identical results would engage the
    // dedupe pass, which is not what this test pins.
    let catalog = builtin_catalog_tokens(PromptDisposition::Act);
    // ~3.2k tokens of message/result headroom after reclaim (matches the
    // pre-#1387 6,553 − ~3.4k catalog gap).
    let input_ceiling = catalog + prompt_read::response_repository_policy_tokens() + 3_200;
    let num_ctx = ((input_ceiling as f64) / 0.8).ceil() as u32;
    let ws = tempfile::TempDir::new().unwrap();
    // #1761: text_search results (25 hits a page), not read_file, which is
    // sized to the room; ~280-char lines keep each result near 7 KB.
    let line = |text: &str| format!("{}\n", text.repeat(5));
    std::fs::write(
        ws.path().join("a.txt"),
        line("fixture a arrives first in the one giant trailing group ").repeat(25),
    )
    .unwrap();
    std::fs::write(
        ws.path().join("b.txt"),
        line("fixture b arrives second and is older than the newest ").repeat(25),
    )
    .unwrap();
    std::fs::write(
        ws.path().join("c.txt"),
        format!(
            "{}NEWEST-PAYLOAD-C-INTACT\n",
            line("fixture c arrives last and must reach the model whole ").repeat(24)
        ),
    )
    .unwrap();
    let workspace = ws.path().to_string_lossy().to_string();
    let messages = msgs();
    let caveats = Caveats::top();
    let uri = server.uri();
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let summarizer = canned_summarizer(prompts.clone());
    let mut compress_state = CompressState::new();
    let mut c = ctx(&uri, &messages, &caveats, &workspace);
    // Fresh capability cache, no token threshold: the num_ctx the loop
    // itself sends is the only ceiling (#284's regime, untouched).
    c.max_ok_input = None;
    c.safe_context = None;
    c.mid_loop_trim_tokens = None;
    c.num_ctx = Some(num_ctx);
    c.summarizer = Some(&*summarizer);
    c.compress_state = Some(&mut compress_state);
    let (reply, _, _, _) = chat_complete(c, &mut NoMcp)
        .await
        .expect("the oversized round must complete");

    let log = log.lock().unwrap();
    for (i, entry) in log.iter().enumerate() {
        println!("oversized round request {i}: {entry:?}");
    }
    // Never a silent wrong answer: the model answered from real data.
    assert_eq!(
        crate::agentic::model_explanation(&reply),
        "the three files are summarized"
    );

    // THE #285 property: no dispatch ships over the window.
    for (i, &(tokens, ..)) in log.iter().enumerate() {
        assert!(
            tokens <= input_ceiling,
            "request {i} dispatched over the window: ~{tokens} est. \
                 full-request tokens > {input_ceiling}"
        );
    }

    let (tokens, _, b_onelined, c_intact, task_present) = *log
        .iter()
        .find(|(_, a, ..)| *a)
        .expect("a dispatch with a.txt one-lined must have happened");
    assert!(
        b_onelined,
        "older members one-lined in order: b.txt one-liner missing"
    );
    assert!(
        c_intact,
        "#285: the NEWEST result must reach the model whole"
    );
    assert!(task_present, "the task survives the within-group reclaim");
    assert!(
        tokens <= input_ceiling,
        "#285: the reclaimed dispatch must fit the window \
             (got ~{tokens} est. full-request tokens > {input_ceiling})"
    );
    println!(
        "#285 e2e trace: reclaimed dispatch ~{tokens} est. tokens \
             (full-request ceiling {input_ceiling}, num_ctx {num_ctx}), \
             a/b one-lined, c intact"
    );
}

/// A backend-reported prompt count can be lower than Newt's calibrated
/// whole-request estimate. The tracker anchors the next round on that real
/// count, but the authoritative preflight prices the complete request from
/// scratch. Before this regression, that disagreement could skip the
/// compression trigger and then fail at preflight even though older history
/// was reclaimable. The loop must compact and dispatch the healed request.
struct UnderreportedAnchorResponder {
    log: Arc<Mutex<Vec<(bool, usize)>>>,
}

impl Respond for UnderreportedAnchorResponder {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let body = body_json(req);
        let has_marker = messages_contain(&body, SUMMARY_PREFIX);
        if !body["stream"].as_bool().unwrap_or(false) {
            self.log
                .lock()
                .unwrap()
                .push((has_marker, body_request_tokens(&body)));
        }
        if has_marker {
            return ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "message": { "content": "recovered after exact-request compaction" },
                "prompt_eval_count": 100,
                "eval_count": 5
            }));
        }
        ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "message": { "content": "", "tool_calls": [{
                "function": { "name": "read_file", "arguments": { "path": "big.txt" } }
            }]},
            // Deliberately below Newt's full-request estimate. This grounds
            // the production seam: the anchor and preflight currencies are
            // both valid observations, but only the latter controls dispatch.
            "prompt_eval_count": 1,
            "eval_count": 1
        }))
    }
}

/// The real temp-file read grounds the mocked backend call: the healed
/// request contains actual `read_file` output, not a hand-built tool result.
#[tokio::test]
async fn exact_request_pressure_self_compacts_after_tracker_underreport() {
    let _settings = super::http_loop_tests::default_loop_settings();
    let server = MockServer::start().await;
    let log = Arc::new(Mutex::new(Vec::new()));
    Mock::given(method("POST"))
        .and(path("/api/chat"))
        .respond_with(UnderreportedAnchorResponder { log: log.clone() })
        .mount(&server)
        .await;

    let ws = gauntlet_workspace();
    let workspace = ws.path().to_string_lossy().to_string();
    // A large OLD assistant turn is reclaimable; the active task and fresh
    // read_file result remain protected. The initial request fits by one
    // token, while the follow-up requires compaction.
    let messages = vec![
        MemMessage::system("you are a test"),
        MemMessage::user("summarize this old investigation later"),
        MemMessage::assistant("old reclaimable evidence\n".repeat(600)),
        MemMessage::user(TASK),
    ];
    let budget = initial_request_budget(&messages, TASK, &workspace);
    let caveats = Caveats::top();
    let uri = server.uri();
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let summarizer = canned_summarizer(prompts.clone());
    let mut compress_state = CompressState::new();
    let mut c = ctx(&uri, &messages, &caveats, &workspace);
    c.mid_loop_trim_tokens = Some(budget);
    c.summarizer = Some(&*summarizer);
    c.compress_state = Some(&mut compress_state);

    let (reply, _, _, _) = chat_complete(c, &mut NoMcp)
        .await
        .expect("exact-request pressure should compact and retry quietly");

    assert_eq!(
        crate::agentic::model_explanation(&reply),
        "recovered after exact-request compaction"
    );
    assert!(
        !prompts.lock().unwrap().is_empty(),
        "self-healing must run the real compression pipeline"
    );
    let log = log.lock().unwrap();
    assert_eq!(log.first().map(|entry| entry.0), Some(false));
    assert!(
        log.iter()
            .skip(1)
            .any(|(marker, tokens)| *marker && *tokens <= budget),
        "a compacted request must be dispatched within the authoritative budget: {log:?}"
    );
}

/// N3 — the loop-level hard-budget refusal path end-to-end. The older
/// regression intentionally dispatched repeated known-over-budget
/// requests until anti-thrash latched. The authoritative full-request
/// gate now supersedes that unsafe route: after one valid tool round, an
/// incompressible follow-up is refused before its wire dispatch.
#[tokio::test]
async fn hard_budget_thrash_latches_then_bails_with_named_error() {
    let _settings = super::http_loop_tests::default_loop_settings();
    let server = MockServer::start().await;
    let log = Arc::new(Mutex::new(Vec::new()));
    Mock::given(method("POST"))
        .and(path("/api/chat"))
        .respond_with(LongHaulResponder {
            path: "tiny.txt",
            log: log.clone(),
        })
        .mount(&server)
        .await;
    let ws = tempfile::TempDir::new().unwrap();
    // The protected prompt + catalog fits the configured budget, so the
    // first request is valid. The newest tool result does not fit in the
    // remaining message budget and cannot be discarded.
    std::fs::write(ws.path().join("tiny.txt"), "ok").unwrap();
    let workspace = ws.path().to_string_lossy().to_string();
    // Incompressible: the system prompt dominates and no structural
    // pass or boundary can reduce it.
    let messages = vec![
        MemMessage::system(format!("you are a test. {}", "rule. ".repeat(7_000))),
        MemMessage::user(TASK),
    ];
    let caveats = Caveats::top();
    let uri = server.uri();
    let mut compress_state = CompressState::new();
    let mut c = ctx(&uri, &messages, &caveats, &workspace);
    c.mid_loop_trim_tokens = Some(initial_request_budget(&messages, TASK, &workspace));
    c.compress_state = Some(&mut compress_state);
    let err = chat_complete(c, &mut NoMcp)
        .await
        .expect_err("the first known-over-budget follow-up must refuse the send");
    let msg = err.to_string();
    assert!(msg.contains("complete inference request needs"), "{msg}");
    assert!(msg.contains("tool results were not truncated"), "{msg}");
    assert!(
        !compress_state.is_disabled(),
        "preflight refuses before thrashing"
    );
    assert_eq!(
        log.lock().unwrap().len(),
        1,
        "no known-over-budget follow-up may reach the wire"
    );
}

/// Step 20.3 — the loop-level fail-open path (the gpt-4.1 bug). Same
/// incompressible over-budget shape as the bail test, but the budget rests
/// on the proven-good high-water mark ALONE (`max_ok_input`, no
/// `safe_context`, no `num_ctx`, no token threshold) — the cloud /
/// no-`/api/show` case. Anti-thrash still latches, but the latched
/// over-budget rounds must NOT refuse: refusing here is the death spiral
/// the user hit. The loop keeps dispatching (fails open) and never bails
/// with the named error.
#[tokio::test]
async fn lone_hwm_budget_fails_open_and_does_not_bail() {
    let _settings = super::http_loop_tests::default_loop_settings();
    let server = MockServer::start().await;
    let log = Arc::new(Mutex::new(Vec::new()));
    Mock::given(method("POST"))
        .and(path("/api/chat"))
        .respond_with(LongHaulResponder {
            path: "tiny.txt",
            log: log.clone(),
        })
        .mount(&server)
        .await;
    let ws = tempfile::TempDir::new().unwrap();
    std::fs::write(ws.path().join("tiny.txt"), "ok").unwrap();
    let workspace = ws.path().to_string_lossy().to_string();
    let messages = vec![
        MemMessage::system(format!("you are a test. {}", "rule. ".repeat(700))),
        MemMessage::user(TASK),
    ];
    let caveats = Caveats::top();
    let uri = server.uri();
    let mut compress_state = CompressState::new();
    let mut c = ctx(&uri, &messages, &caveats, &workspace);
    // The cloud shape: a starved proven-good HWM and NOTHING authoritative.
    c.mid_loop_trim_tokens = None;
    c.max_ok_input = Some(50); // largest prompt "seen" — a floor, not a cap
    c.safe_context = None; // no /api/show seed
    c.num_ctx = None; // no per-request window ceiling
    c.compress_state = Some(&mut compress_state);
    let result = chat_complete(c, &mut NoMcp).await;
    // The session must NOT die on the budget bail — it fails open.
    if let Err(e) = &result {
        let msg = e.to_string();
        assert!(
            !msg.contains("exceeds the model's input budget"),
            "a lone-HWM budget must never refuse the send: {msg}"
        );
    }
    assert!(
        compress_state.is_disabled(),
        "anti-thrash still latches on the poor passes"
    );
    assert!(
        log.lock().unwrap().len() > 3,
        "the loop kept dispatching past the latch instead of bailing"
    );
}

/// PR #2799 finding 3: a committed real-loop compaction releases use_skill
/// evidence; an identical load must execute again, never claim missing context
/// is still present. In-context repeats remain successful cheap reuse.
#[serial_test::serial(real_fs)]
#[tokio::test]
async fn compaction_2799_releases_skill_reuse_in_real_loop() {
    use crate::agentic::tools::disable_ocap_tests::EnvVar;
    let _settings = crate::test_guard::GlobalSettingsGuard::acquire();
    let ws = tempfile::tempdir().unwrap();
    let skill = ws.path().join("skills/compaction-fixture-2799");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        format!(
            "---\nname: compaction-fixture-2799\ndescription: Test context reuse\n---\n{}",
            "Skill content marker: inspect the fixture before modifying it.\n".repeat(64)
        ),
    )
    .unwrap();
    std::fs::write(
        ws.path().join("config.toml"),
        format!(
            "[skills]\nsearch = [{}]\n",
            serde_json::to_string(&ws.path().join("skills").to_string_lossy()).unwrap()
        ),
    )
    .unwrap();
    let _config = EnvVar::set("NEWT_CONFIG_DIR", ws.path().to_str().unwrap());
    let server = MockServer::start().await;
    let log = Arc::new(Mutex::new(Vec::new()));
    let observed = log.clone();
    Mock::given(method("POST")).and(path("/api/chat"))
        .respond_with(move |req: &Request| {
            let body = body_json(req);
            if body.get("tools").is_some() {
                observed.lock().unwrap().push(body["messages"].as_array().unwrap().len());
                ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "message": {"content":"", "tool_calls":[
                        {"function":{"name":"apply_patch","arguments":{}}},
                        {"function":{"name":"use_skill","arguments":{"name":"compaction-fixture-2799"}}}
                    ]}
                }))
            } else {
                ResponseTemplate::new(200).set_body_json(serde_json::json!({"message":{"content":"skill haul done"}}))
            }
        }).mount(&server).await;
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let summarizer = canned_summarizer(prompts.clone());
    let workspace = ws.path().to_string_lossy().to_string();
    let caveats = Caveats::top();
    let uri = server.uri();
    let messages = msgs();
    let mut state = CompressState::new();
    let mut events = Vec::new();
    let mut c = ctx(&uri, &messages, &caveats, &workspace);
    c.no_progress = DISABLED_BRAKE;
    c.max_tool_rounds = 30;
    c.mid_loop_trim_threshold = 15;
    c.mid_loop_trim_tokens = None;
    c.summarizer = Some(&*summarizer);
    c.compress_state = Some(&mut state);
    c.tool_events = Some(&mut events);
    let (reply, _, _, _) = chat_complete(c, &mut NoMcp).await.unwrap();
    assert_eq!(crate::agentic::model_explanation(&reply), "skill haul done");
    let events: Vec<_> = events.iter().filter(|e| e.tool == "use_skill").collect();
    assert!(
        events[0].ok,
        "the fixture must genuinely load first: {:?}",
        events[0]
    );
    let log = log.lock().unwrap();
    assert_eq!(events.len(), log.len());
    let committed: Vec<_> = (1..log.len()).filter(|&r| log[r] < log[r - 1]).collect();
    assert!(
        committed.len() >= 2,
        "exercise repeated committed compaction"
    );
    assert_eq!(committed.len(), prompts.lock().unwrap().len());
    for &round in &committed {
        assert!(
            events[round].ok,
            "post-compaction skill load was refused in round {round}: {:?}",
            events[round]
        );
        assert!(
            !events[round].from_cache,
            "post-compaction skill must load again"
        );
    }
    for (round, event) in events.iter().enumerate().skip(1) {
        assert!(event.ok, "skill reuse is success, not a refusal");
        assert_eq!(
            event.from_cache,
            !committed.contains(&round),
            "round {round}"
        );
    }
}

/// #3677, the issue's reproduction: four identical broad searches whose first
/// 100 hits are decoys, then the same search with a `path`. The real tool runs
/// over real files. Only the first broad search and the narrowed one walk.
#[serial_test::serial(real_fs)]
#[tokio::test]
async fn identical_searches_walk_once_and_a_narrowed_one_runs() {
    use crate::agentic::tools::grep_tool::{InterruptProbe, INTERRUPT_AFTER_READ};
    let ws = tempfile::tempdir().unwrap();
    for (file, text) in [
        ("a-decoy/list.txt", "needle placeholder\n".repeat(101)),
        ("z-target/record.rs", "fn needle() {}\n".to_string()),
    ] {
        let file = ws.path().join(file);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    }
    let server = MockServer::start().await;
    let last = Arc::new(Mutex::new(Vec::new()));
    let observed = last.clone();
    let round = std::sync::atomic::AtomicUsize::new(0);
    Mock::given(method("POST"))
        .and(path("/api/chat"))
        .respond_with(move |req: &Request| {
            *observed.lock().unwrap() = body_json(req)["messages"].as_array().unwrap().clone();
            let args = match round.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
                0..4 => serde_json::json!({"pattern": "needle"}),
                4 => serde_json::json!({"pattern": "needle", "path": "z-target"}),
                _ => {
                    return ResponseTemplate::new(200)
                        .set_body_json(serde_json::json!({"message": {"content": "found it"}}))
                }
            };
            ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "message": {"content": "", "tool_calls": [
                    {"function": {"name": "grep", "arguments": args}}
                ]}
            }))
        })
        .mount(&server)
        .await;
    let workspace = ws.path().to_string_lossy().to_string();
    let caveats = Caveats::top();
    let uri = server.uri();
    let messages = msgs();
    let mut events = Vec::new();
    let mut c = ctx(&uri, &messages, &caveats, &workspace);
    c.max_tool_rounds = 10;
    // Room for every result: compaction would rightly let a search run again.
    c.mid_loop_trim_tokens = None;
    c.tool_events = Some(&mut events);
    let probe = Arc::new(InterruptProbe::default());
    INTERRUPT_AFTER_READ
        .scope(probe.clone(), chat_complete(c, &mut NoMcp))
        .await
        .unwrap();

    let cached: Vec<_> = events.iter().map(|e| e.from_cache).collect();
    assert_eq!(cached, [false, true, true, true, false]);
    // One file for the capped broad walk, one for the narrowed walk.
    assert_eq!(probe.files.load(std::sync::atomic::Ordering::Relaxed), 2);
    let last = last.lock().unwrap();
    let results: Vec<_> = last
        .iter()
        .filter(|m| m["role"] == "tool")
        .map(|m| m["content"].as_str().unwrap())
        .collect();
    assert!(results[1].contains("narrower `path`"), "{}", results[1]);
    assert!(
        results[4].contains("z-target/record.rs:1:fn needle"),
        "{}",
        results[4]
    );
}
