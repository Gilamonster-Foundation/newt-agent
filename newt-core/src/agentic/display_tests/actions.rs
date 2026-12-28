//! #3792. The ordinary display still owns stdout unless the host
//! accepted one particular call, including calls with identical text.
use super::{ToolDisplay, ToolPresentation};
use crate::agentic::{
    ActionOutcome, CompletedSpillRenderer, LiveOutput, LiveOutputStream, ToolActivity,
};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Observer {
    events: Arc<Mutex<Vec<String>>>,
}
struct Call {
    started: String,
    events: Arc<Mutex<Vec<String>>>,
}
impl LiveOutput for Call {
    fn start(&self, _: u64) {}
    fn write(&self, _: u64, _: LiveOutputStream, _: &[u8]) {}
    fn finish(&self, _: u64) {}
    fn abandon(&self, _: u64) {}
}
impl ToolActivity for Call {
    fn complete(&self, outcome: ActionOutcome, body: &str, changes: Option<(usize, usize)>) {
        self.events
            .lock()
            .unwrap()
            .push(format!("{} {outcome:?} {body} {changes:?}", self.started));
    }
}
impl CompletedSpillRenderer for Observer {
    fn begin_action(
        &self,
        _: Option<&content_addressable::ContentId>,
        name: &str,
        detail: &str,
    ) -> Option<Arc<dyn ToolActivity>> {
        if name == "plain" {
            return None;
        }
        let mut log = self.events.lock().unwrap();
        let started = format!("{} {name} {detail}", log.len());
        log.push(started.clone());
        Some(Arc::new(Call {
            started,
            events: self.events.clone(),
        }))
    }
    fn record_thought(&self, elapsed: std::time::Duration) -> bool {
        self.events
            .lock()
            .unwrap()
            .push(format!("{} seconds", elapsed.as_secs()));
        true
    }
    fn render_completed(&self, _: &str, _: usize, _: usize) -> usize {
        panic!("another renderer cannot repaint a claimed occurrence")
    }
    fn erase(&self) {}
    fn is_active(&self) -> bool {
        false
    }
}

#[test]
fn one_owner_receives_the_authorized_view_and_structured_outcome() {
    let host = Arc::new(Observer::default());
    let mut pair = [0, 1].map(|_| {
        let mut d = ToolDisplay::new(Vec::new(), false, 80, 3, false);
        d.set_completed_spill_renderer(host.clone());
        d.call("run_command", "cargo test");
        assert!(d.activity_stream().is_some());
        d
    });
    pair[1].execution_result(&serde_json::json!({"exit_code":0}));
    pair[1].execution(Some(crate::ExecOutcome::Passed));
    pair[1].result("error: an example in a passing test");
    pair[0].execution_result(&serde_json::json!({"exit_code":101}));
    pair[0].execution(Some(crate::ExecOutcome::Failed));
    pair[0].override_result("operator view".to_owned());
    pair[0].result("private model view");
    for d in pair {
        assert!(d.into_inner().is_empty());
    }
    let log = host.events.lock().unwrap();
    assert_eq!(log.len(), 4);
    assert!(log[2].starts_with("1 run_command cargo test") && log[2].contains("Passed"));
    assert!(log[3].starts_with("0 run_command cargo test") && log[3].contains("Failed"));
    assert!(log[3].contains("101") && log[3].contains("operator view"));
    assert!(!log[3].contains("private model view"));
}

#[test]
fn interrupted_frame_does_not_repaint_a_committed_excerpt() {
    let host = Arc::new(Observer::default());
    let mut d = ToolDisplay::new(Vec::new(), false, 80, 3, false);
    d.set_completed_spill_renderer(host.clone());
    d.call("read_file", "source.rs");
    d.interrupt(false);
    d.drop_completed_spill_renderer();
    d.result("stopped");
    assert!(d.into_inner().is_empty());
    assert!(host.events.lock().unwrap()[1].contains("Interrupted"));
}

#[test]
fn regular_output_remains_line_oriented_without_a_claim() {
    let mut d = ToolDisplay::new(Vec::new(), false, 80, 3, false);
    d.call("read_file", "source.rs");
    d.result("visible body");
    let text = String::from_utf8(d.into_inner()).unwrap();
    assert_eq!(text.matches("source.rs").count(), 1);
    assert_eq!(text.matches("visible body").count(), 1);
}

#[test]
fn timing_never_needs_the_reasoning_bytes() {
    let host = Observer::default();
    crate::agentic::commit_reasoning_fold(
        None,
        std::time::Duration::from_secs(3),
        Some(&host),
        false,
    );
    assert_eq!(*host.events.lock().unwrap(), ["3 seconds"]);
}

/// #3792. A cancellation already visible to dispatch closes the activity
/// exactly once, even when there was never a stream or a tool result.
#[tokio::test]
async fn cancellation_before_dispatch_closes_the_original_activity() {
    use crate::agentic::tools::{execute_tool_with_collaborators, ToolCollaborators};
    let host = Arc::new(Observer::default());
    let result = execute_tool_with_collaborators(
        "read_file",
        &serde_json::json!({"path":"unused"}),
        ".",
        false,
        20,
        &crate::Caveats::top(),
        &mut crate::agentic::NoMcp,
        ToolCollaborators {
            completed_spill_renderer: Some(host.clone()),
            ..Default::default()
        },
        false,
        crate::agentic::prompt_intake::PromptDisposition::Act,
        Some(&std::sync::atomic::AtomicBool::new(true)),
    )
    .await
    .unwrap();
    assert!(result.is_none());
    let events = host.events.lock().unwrap();
    assert_eq!(events.len(), 2);
    assert!(events[1].starts_with(&events[0]) && events[1].contains("Cancelled"));
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:03 EST | Date: 2026-12-25
