//! The inference adapter for the reusable, content-addressed harness policy.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
// tokio's `Instant`, not std's: identical in production, but it follows the
// paused test clock (`tokio::time::pause`), so the auxiliary and navigation
// timers below are exercised without a test waiting on real time.
use tokio::time::Instant;

use agent_harness::{Session, Verdict};
use content_addressable::ContentId;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::compress::SummarizeFn;

#[path = "context_composition.rs"]
mod context_composition;
#[path = "smart_tool_completion.rs"]
mod tool_completion;
pub(crate) use tool_completion::{
    push_tool_resolution, push_tool_return, ToolBatch, ToolInvocation,
};

/// Operator-overridable auxiliary protocol and per-turn bounds.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AdjudicationSettings {
    /// Opt-in model proposals; never enabled by merely enabling smart harness.
    pub composition_enabled: bool,
    /// Complete request byte ceiling for model composition.
    pub composition_max_bytes: usize,
    pub timeout_ms: u64,
    pub max_calls: usize,
    pub total_timeout_ms: u64,
    pub max_input_bytes: usize,
    pub max_output_bytes: usize,
    pub max_output_tokens: u32,
    pub initial_tool_bytes: usize,
    /// #2905: optional commit-message content review gets its own bounded
    /// budget so it cannot consume the auxiliary calls needed for mandatory
    /// adjudication.
    pub review_timeout_ms: u64,
    pub review_max_calls: usize,
    pub review_total_timeout_ms: u64,
    pub review_max_input_bytes: usize,
    pub review_max_output_bytes: usize,
    /// Optional shared system-role guidance for both auxiliary tasks.
    pub system_instruction: String,
    pub instruction: String,
    pub navigation_instruction: String,
    pub nudge: String,
}

impl AdjudicationSettings {
    /// The production evidence envelope, also used by fixture-based evaluations.
    pub fn classification_prompt(
        &self,
        reply: ContentId,
        text: &str,
        antecedent: Option<&str>,
        task: Option<&str>,
        tool_evidence: Option<&Value>,
    ) -> String {
        let evidence = serde_json::json!({"reply_cid":reply.to_string(),"reply":text,"harness_antecedent":antecedent,"operator_task":task,"host_tool_evidence":tool_evidence});
        format!("{}\n{}", self.instruction, evidence)
    }

    pub fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.timeout_ms > 0 && self.max_calls > 0 && self.composition_max_bytes > 0,
            "adjudication bounds must be positive"
        );
        anyhow::ensure!(
            self.total_timeout_ms > 0
                && self.max_input_bytes > 0
                && self.max_output_bytes > 0
                && self.max_output_tokens > 0
                && self.initial_tool_bytes > 0,
            "auxiliary bounds must be positive"
        );
        anyhow::ensure!(
            self.review_timeout_ms > 0
                && self.review_max_calls > 0
                && self.review_total_timeout_ms > 0
                && self.review_max_input_bytes > 0
                && self.review_max_output_bytes > 0,
            "review bounds must be positive"
        );
        anyhow::ensure!(
            !self.instruction.trim().is_empty()
                && !self.navigation_instruction.trim().is_empty()
                && !self.nudge.trim().is_empty(),
            "adjudication protocol must not be empty"
        );
        Ok(())
    }
}

impl Default for AdjudicationSettings {
    fn default() -> Self {
        #[derive(Deserialize)]
        struct Defaults {
            timeout_ms: u64,
            max_calls: usize,
            total_timeout_ms: u64,
            max_input_bytes: usize,
            max_output_bytes: usize,
            max_output_tokens: u32,
            initial_tool_bytes: usize,
            review_timeout_ms: u64,
            review_max_calls: usize,
            review_total_timeout_ms: u64,
            review_max_input_bytes: usize,
            review_max_output_bytes: usize,
            #[serde(default)]
            system_instruction: String,
            instruction: String,
            navigation_instruction: String,
            nudge: String,
        }
        let d: Defaults = toml::from_str(include_str!("smart_harness.toml"))
            .expect("bundled adjudication protocol is valid TOML");
        Self {
            composition_enabled: false,
            composition_max_bytes: 262_144,
            timeout_ms: d.timeout_ms,
            max_calls: d.max_calls,
            total_timeout_ms: d.total_timeout_ms,
            max_input_bytes: d.max_input_bytes,
            max_output_bytes: d.max_output_bytes,
            max_output_tokens: d.max_output_tokens,
            initial_tool_bytes: d.initial_tool_bytes,
            review_timeout_ms: d.review_timeout_ms,
            review_max_calls: d.review_max_calls,
            review_total_timeout_ms: d.review_total_timeout_ms,
            review_max_input_bytes: d.review_max_input_bytes,
            review_max_output_bytes: d.review_max_output_bytes,
            system_instruction: d.system_instruction,
            instruction: d.instruction,
            navigation_instruction: d.navigation_instruction,
            nudge: d.nudge,
        }
    }
}

struct State {
    session: Session,
    request: Option<ContentId>,
    primary_model: String,
    reply: Option<ContentId>,
    admission_rejection: Option<ContentId>,
    antecedent: Option<String>,
    operator_task: Option<String>,
    calls: usize,
    nudges: usize,
    verified: bool,
    /// #2315: result-aware verification nudges spent this turn.
    verify_repairs: usize,
    auxiliary_elapsed: Duration,
    /// #2905: commit-message content review spends its own time budget.
    review_elapsed: Duration,
    review_calls: usize,
    initial: Option<Vec<Value>>,
    deferred_failure: Option<String>,
}

/// Require the existing filesystem boundary before exposing a durable frame.
pub fn validate_isolation_runtime() -> anyhow::Result<()> {
    anyhow::ensure!(
        !super::tools::ocap_disabled() && !super::tools::full_access_requested(),
        "durable smart harness requires confined launch authority"
    );
    anyhow::ensure!(
        cfg!(any(target_os = "linux", target_os = "macos")) && crate::ocap_l3_backend().1,
        "durable smart harness requires object-bound filesystem tools and a supported kernel sandbox (Landlock or Seatbelt)"
    );
    Ok(())
}

pub(super) struct FramePermissionGate<'a> {
    pub harness: &'a SmartHarness,
    pub workspace: &'a std::path::Path,
    pub inner: &'a mut dyn newt_policy::permissions::PermissionGate,
    pub refusal: Option<String>,
}

impl FramePermissionGate<'_> {
    fn validate_decision(
        &mut self,
        decision: newt_policy::permissions::PermissionDecision,
    ) -> newt_policy::permissions::PermissionDecision {
        use newt_policy::permissions::PermissionDecision;
        match decision {
            PermissionDecision::Allow(caveats) => {
                match self
                    .harness
                    .validate_tool_authority(&caveats, self.workspace)
                {
                    Ok(()) => PermissionDecision::Allow(caveats),
                    Err(error) => {
                        self.refusal = Some(error.to_string());
                        PermissionDecision::Deny
                    }
                }
            }
            PermissionDecision::Deny => PermissionDecision::Deny,
        }
    }
}

impl newt_policy::permissions::PermissionGate for FramePermissionGate<'_> {
    fn session_clock(&self) -> Option<newt_policy::generation::SessionClock> {
        self.inner.session_clock()
    }

    fn take_refusal_cause(&mut self) -> Option<&'static str> {
        self.inner.take_refusal_cause()
    }

    fn refresh_caveats(
        &mut self,
        baseline: &newt_policy::caveats::Caveats,
    ) -> newt_policy::permissions::PermissionDecision {
        let decision = self.inner.refresh_caveats(baseline);
        self.validate_decision(decision)
    }

    fn ask(
        &mut self,
        requests: &[newt_policy::permissions::PermissionRequest],
    ) -> newt_policy::permissions::PermissionDecision {
        let decision = self.inner.ask(requests);
        self.validate_decision(decision)
    }

    fn ask_question(&mut self, question: &str) -> newt_policy::permissions::HumanQuestionOutcome {
        self.inner.ask_question(question)
    }

    fn requires_publication_review(&self) -> bool {
        self.inner.requires_publication_review()
    }

    fn ask_choice(
        &mut self,
        question: &str,
        options: &[newt_policy::permissions::ChoiceSpec],
    ) -> newt_policy::permissions::HumanQuestionOutcome {
        self.inner.ask_choice(question, options)
    }

    fn confirm_git_read_loop(&mut self, source: &str, cwd: &str) -> bool {
        self.inner.confirm_git_read_loop(source, cwd)
    }

    fn ask_with_caveats(
        &mut self,
        baseline: &newt_policy::caveats::Caveats,
        requests: &[newt_policy::permissions::PermissionRequest],
    ) -> newt_policy::permissions::PermissionDecision {
        self.ask_with_command_review(baseline, requests, None)
    }

    fn ask_with_command_review(
        &mut self,
        baseline: &newt_policy::caveats::Caveats,
        requests: &[newt_policy::permissions::PermissionRequest],
        review: Option<newt_policy::permissions::ShellReview<'_>>,
    ) -> newt_policy::permissions::PermissionDecision {
        use newt_policy::permissions::{widen_caveats, PermissionDecision};
        let grants: Vec<_> = requests
            .iter()
            .map(|request| (request.kind, request.target.clone()))
            .collect();
        // Refuse known frame exposure before consuming a pending grant or
        // asking the operator. Validate the actual returned decision as well.
        if matches!(
            self.validate_decision(PermissionDecision::Allow(widen_caveats(baseline, &grants))),
            PermissionDecision::Deny
        ) {
            return PermissionDecision::Deny;
        }
        let decision = self
            .inner
            .ask_with_command_review(baseline, requests, review);
        self.validate_decision(decision)
    }

    fn ask_dependency_fetch(
        &mut self,
        prepared: &newt_policy::caveats::Caveats,
        request: &newt_policy::permissions::PermissionRequest,
    ) -> newt_policy::permissions::PermissionDecision {
        use newt_policy::permissions::PermissionDecision;
        if matches!(
            self.validate_decision(PermissionDecision::Allow(prepared.clone())),
            PermissionDecision::Deny
        ) {
            return PermissionDecision::Deny;
        }
        let decision = self.inner.ask_dependency_fetch(prepared, request);
        self.validate_decision(decision)
    }

    fn consume_pending_once(&mut self, kind: newt_policy::permissions::DenialKind, target: &str) {
        self.inner.consume_pending_once(kind, target);
    }

    fn queue_pending_once(&mut self, kind: newt_policy::permissions::DenialKind, target: &str) {
        self.inner.queue_pending_once(kind, target);
    }

    fn queue_command_retry(
        &mut self,
        command: &str,
        cwd: &str,
        requests: &[newt_policy::permissions::PermissionRequest],
    ) {
        self.inner.queue_command_retry(command, cwd, requests);
    }
    fn apply_command_retry(
        &mut self,
        command: &str,
        cwd: &str,
        baseline: &newt_policy::caveats::Caveats,
    ) -> newt_policy::caveats::Caveats {
        use newt_policy::permissions::PermissionDecision;
        let widened = self.inner.apply_command_retry(command, cwd, baseline);
        match self.validate_decision(PermissionDecision::Allow(widened)) {
            PermissionDecision::Allow(validated) => validated,
            PermissionDecision::Deny => baseline.clone(),
        }
    }
    fn apply_pending_once(
        &mut self,
        kind: newt_policy::permissions::DenialKind,
        target: &str,
        baseline: &newt_policy::caveats::Caveats,
    ) -> newt_policy::caveats::Caveats {
        use newt_policy::permissions::PermissionDecision;
        let widened = self.inner.apply_pending_once(kind, target, baseline);
        match self.validate_decision(PermissionDecision::Allow(widened)) {
            PermissionDecision::Allow(validated) => validated,
            PermissionDecision::Deny => baseline.clone(),
        }
    }
}

/// Transport-free session plus a bounded, tool-less inference callback.
/// No mutex is held while the auxiliary model is running.
pub struct SmartHarness {
    state: Mutex<State>,
    complete: Arc<SummarizeFn>,
    spill: super::content_spill::SessionSpillStore,
    settings: AdjudicationSettings,
}

impl std::fmt::Debug for SmartHarness {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SmartHarness").finish_non_exhaustive()
    }
}

impl SmartHarness {
    pub fn new(
        session: Session,
        complete: Arc<SummarizeFn>,
        settings: AdjudicationSettings,
    ) -> anyhow::Result<Self> {
        settings.validate()?;
        let initial = session.restored_messages()?;
        let initial = (!initial.is_empty()).then_some(initial);
        Ok(Self {
            state: Mutex::new(State {
                session,
                request: None,
                primary_model: "unknown primary".into(),
                reply: None,
                admission_rejection: None,
                antecedent: None,
                operator_task: None,
                calls: 0,
                nudges: 0,
                verified: false,
                verify_repairs: 0,
                auxiliary_elapsed: Duration::ZERO,
                review_elapsed: Duration::ZERO,
                review_calls: 0,
                initial,
                deferred_failure: None,
            }),
            complete,
            spill: super::content_spill::SessionSpillStore::new(*uuid::Uuid::new_v4().as_bytes()),
            settings,
        })
    }

    pub(crate) fn register_semantic_pins(
        &self,
        objective: &str,
        messages: &mut Vec<Value>,
        pins: &[agent_harness::composition::HostPin],
    ) -> anyhow::Result<()> {
        let mut s = self.state()?;
        s.session
            .register_semantic_pins(objective, messages, pins)?;
        if self.settings.composition_enabled && s.session.has_pending_composition() {
            s.session
                .composition_context(messages, self.settings.composition_max_bytes)?;
            *messages = self.preview_composition(&mut s)?;
        }
        Ok(())
    }

    fn state(&self) -> anyhow::Result<MutexGuard<'_, State>> {
        let state = self
            .state
            .lock()
            .map_err(|_| anyhow::anyhow!("smart harness storage lock poisoned"))?;
        if let Some(error) = &state.deferred_failure {
            anyhow::bail!("{error}");
        }
        Ok(state)
    }

    pub(super) fn validate_tool_authority(
        &self,
        caveats: &crate::Caveats,
        workspace: &std::path::Path,
    ) -> anyhow::Result<()> {
        if let Some(checkpoint) = self.state()?.session.checkpoint_path() {
            validate_isolation_runtime()?;
            let directory = checkpoint
                .parent()
                .and_then(std::path::Path::parent)
                .ok_or_else(|| anyhow::anyhow!("frame checkpoint has no storage directory"))?;
            crate::config::SmartHarnessConfig::validate_frame_directory(
                directory, caveats, workspace,
            )?;
        }
        Ok(())
    }

    /// Start one primary turn without discarding its retained session graph.
    pub fn start_turn(&self) -> anyhow::Result<()> {
        let mut s = self.state()?;
        s.session
            .interrupt_tool_batch("previous turn ended before tool completion")?;
        s.session.start_turn();
        if s.initial.is_none() {
            let history = s.session.restored_messages()?;
            s.initial = (!history.is_empty()).then_some(history);
        }
        s.calls = 0;
        s.nudges = 0;
        s.verified = false;
        s.verify_repairs = 0;
        s.auxiliary_elapsed = Duration::ZERO;
        s.antecedent = None;
        s.request = None;
        s.reply = None;
        s.admission_rejection = None;
        Ok(())
    }

    pub fn head(&self) -> anyhow::Result<ContentId> {
        Ok(self.state()?.session.head())
    }

    pub fn settings(&self) -> &AdjudicationSettings {
        &self.settings
    }

    pub(crate) fn spill_store(&self) -> &dyn super::content_spill::SpillStore {
        &self.spill
    }

    fn tool_slice(&self, cid: ContentId) -> anyhow::Result<Value> {
        let mut s = self.state()?;
        let max_bytes = self
            .settings
            .initial_tool_bytes
            .min(s.session.config().max_slice_bytes);
        let slice = s.session.re_read(&cid.to_string(), 0, max_bytes)?;
        Ok(serde_json::json!({"source_cid":cid,"slice":slice}))
    }

    /// Restore rich tool exchanges once, before the provider's wire conversion.
    pub(crate) fn initial_messages(&self, current: Vec<Value>) -> anyhow::Result<Vec<Value>> {
        let mut s = self.state()?;
        s.operator_task = current
            .last()
            .filter(|m| m["role"] == "user")
            .and_then(|m| m["content"].as_str())
            .map(str::to_owned);
        let messages = match s.initial.take() {
            Some(history) => {
                let mut messages = current
                    .iter()
                    .take_while(|m| matches!(m["role"].as_str(), Some("system" | "developer")))
                    .cloned()
                    .collect::<Vec<_>>();
                messages.extend(
                    history
                        .into_iter()
                        .filter(|m| !matches!(m["role"].as_str(), Some("system" | "developer"))),
                );
                if let Some(task) = current.last().filter(|m| m["role"] == "user") {
                    messages.push(task.clone());
                }
                messages
            }
            None => current,
        };
        s.session.record_messages(&messages)?;
        Ok(messages)
    }

    #[cfg(test)]
    pub(super) fn replay_last_request(&self) -> anyhow::Result<Vec<u8>> {
        let s = self.state()?;
        Ok(s.session.replay(
            s.request
                .ok_or_else(|| anyhow::anyhow!("no request recorded"))?,
        )?)
    }

    /// Record the complete final request before a byte can be sent.
    pub(crate) fn request(&self, body: &Value, format: &str) -> anyhow::Result<Vec<u8>> {
        let mut s = self.state()?;
        let request = self.composition_request(&mut s, body, format, None)?;
        s.request = Some(request.id);
        s.reply = None;
        s.admission_rejection = None;
        Ok(request.bytes)
    }

    pub(crate) fn prepare_with_messages(
        &self,
        body: &Value,
        format: &str,
        messages: &[Value],
    ) -> anyhow::Result<Vec<u8>> {
        let mut s = self.state()?;
        let request = self.composition_request(&mut s, body, format, Some(messages))?;
        s.request = Some(request.id);
        s.reply = None;
        s.admission_rejection = None;
        Ok(request.bytes)
    }

    /// Admit the exact counter response as harness metadata for the prepared
    /// generation request. Counting never creates a primary-model observation.
    pub(crate) fn record_token_count(
        &self,
        result: Result<&crate::backend_probe::TokenCount, &anyhow::Error>,
        budget: usize,
    ) -> anyhow::Result<()> {
        let diagnostic = match result {
            Ok(count) => format!(
                "{} tokens, budget {budget}, method {}",
                count.tokens, count.method
            ),
            Err(error) => format!("{error:#}"),
        };
        let committed = (|| -> anyhow::Result<()> {
            let mut s = self.state()?;
            // A failed new observation must not reuse an earlier admission.
            s.admission_rejection = None;
            let request = s
                .request
                .ok_or_else(|| anyhow::anyhow!("token count has no recorded request"))?;
            let (payload, rejected) = match result {
                Ok(count) => (
                    serde_json::json!({
                        "kind": "token_count",
                        "tokens": count.tokens,
                        "budget": budget,
                        "method": count.method,
                        "response_body": std::str::from_utf8(&count.response_bytes)?,
                    }),
                    count.tokens > budget,
                ),
                Err(error) => (
                    serde_json::json!({
                        "kind": "token_count_error",
                        "budget": budget,
                        "error": format!("{error:#}"),
                    }),
                    crate::retry::classify(error) == crate::retry::Retryability::ContextExceeded,
                ),
            };
            let event = s
                .session
                .record_request_intervention(request, &serde_json::to_vec(&payload)?)?;
            s.admission_rejection = rejected.then_some(event);
            Ok(())
        })();
        committed.map_err(|error| {
            let message =
                format!("token-count evidence could not be committed ({diagnostic}): {error}");
            error.context(message)
        })
    }

    /// Even malformed, refused, or interrupted responses remain observations.
    pub(crate) fn observe(&self, bytes: &[u8]) -> anyhow::Result<()> {
        let mut s = self.state()?;
        Self::record_observation(&mut s, bytes)
    }

    fn record_observation(s: &mut State, bytes: &[u8]) -> anyhow::Result<()> {
        let request = s
            .request
            .ok_or_else(|| anyhow::anyhow!("reply has no recorded request"))?;
        s.reply = Some(s.session.record_reply(request, bytes)?);
        s.admission_rejection = None;
        Ok(())
    }

    /// A dropped transport future cannot return a persistence error directly.
    /// Retain it so the cancellation path fails closed instead of reporting a
    /// clean interruption without its already observed response bytes.
    fn observe_on_drop(&self, bytes: &[u8]) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        if state.deferred_failure.is_some() {
            return;
        }
        if let Err(error) = Self::record_observation(&mut state, bytes) {
            state.deferred_failure = Some(format!(
                "interrupted response observation could not be recorded: {error}"
            ));
        }
    }

    pub(crate) async fn project(
        &self,
        messages: &[Value],
        max_bytes: usize,
    ) -> anyhow::Result<Vec<Value>> {
        if serde_json::to_vec(messages)?.len() <= max_bytes {
            return Ok(messages.to_vec());
        }
        if self.settings.composition_enabled {
            return self.project_composition(messages, max_bytes).await;
        }
        let (request, prompt) = {
            let mut s = self.state()?;
            let catalog = s.session.catalog(messages, max_bytes)?;
            let prompt = format!("{}\n{}", self.settings.navigation_instruction, catalog);
            (
                s.session.record_navigation_request(&catalog, &prompt)?,
                prompt,
            )
        };
        let completion = {
            let mut elapsed = NavigationTimer {
                harness: self,
                started: Instant::now(),
                pending: Some(request),
            };
            let result = self.complete_bounded(prompt).await;
            elapsed.pending = None;
            result
        };
        let raw = match completion {
            Ok(raw) => raw,
            Err(error) => {
                self.state()?
                    .session
                    .record_navigation_failure(request, &error.to_string())?;
                return Err(error.context("AdjudicationFailure: navigation auxiliary failed"));
            }
        };
        let mut s = self.state()?;
        s.session.record_navigation_reply(request, &raw)?;
        let selection = self
            .admit_output(&raw)
            .and_then(|()| {
                Ok(serde_json::from_str::<Vec<String>>(
                    super::adjudicate::strip_code_fence(&raw),
                )?)
            })
            .and_then(|selected| {
                Ok(s.session
                    .project_selection(messages, &selected, max_bytes)?)
            });
        match selection {
            Ok(messages) => Ok(messages),
            Err(error) => {
                s.session
                    .record_navigation_failure(request, &error.to_string())?;
                Err(error.context("AdjudicationFailure: inadmissible navigation proposal"))
            }
        }
    }

    pub(crate) fn record_messages(&self, messages: &[Value]) -> anyhow::Result<()> {
        let mut state = self.state()?;
        let messages = if self.settings.composition_enabled {
            state.session.expand_composition_preflight(messages)?
        } else {
            messages.to_vec()
        };
        Ok(state.session.record_messages(&messages)?)
    }

    pub(crate) fn tool_batch(
        &self,
        calls: &[super::tools::ValidatedCall],
        messages: &[Value],
    ) -> anyhow::Result<ToolBatch<'_>> {
        let mut s = self.state()?;
        let reply = s
            .reply
            .ok_or_else(|| anyhow::anyhow!("tool dispatch has no observation"))?;
        let calls = calls
            .iter()
            .map(|call| {
                serde_json::json!({
                    "id":call.call_id, "function":{"name":call.name,"arguments":call.args}
                })
            })
            .collect::<Vec<_>>();
        let ids = s.session.begin_tool_batch(reply, &calls, messages)?;
        Ok(ToolBatch::new(self, ids))
    }

    pub(crate) fn reject_tools(&self, reason: &str, recoverable: bool) -> anyhow::Result<()> {
        let mut s = self.state()?;
        let reply = s
            .reply
            .ok_or_else(|| anyhow::anyhow!("tool rejection has no observation"))?;
        let text = format!("tool-call batch rejected before execution: {reason}");
        s.session.record_failure(reply, &text)?;
        s.session.record_intervention(&text, reply)?;
        s.session.record_outcome(
            reply,
            if recoverable { "continue" } else { "failed" },
            &text,
        )?;
        Ok(())
    }

    pub(crate) fn record_responses_messages(
        &self,
        instructions: Option<&str>,
        input: &[Value],
    ) -> anyhow::Result<()> {
        if self.settings.composition_enabled {
            return self.record_messages(input);
        }
        let mut messages = Vec::with_capacity(input.len() + 1);
        if let Some(text) = instructions {
            messages.push(serde_json::json!({"role":"system","content":text}));
        }
        messages.extend_from_slice(input);
        self.record_messages(&messages)
    }

    pub(crate) fn outcome(&self, reason: crate::TurnEndReason, text: &str) -> anyhow::Result<()> {
        let control = match reason {
            crate::TurnEndReason::Completed => "deliver",
            crate::TurnEndReason::AwaitingOperator => "await_operator",
            crate::TurnEndReason::Cancelled => "cancelled",
            crate::TurnEndReason::Failed => "failed",
            _ => "incomplete",
        };
        let mut s = self.state()?;
        s.session.interrupt_tool_batch(control)?;
        if let Some(reply) = s.reply {
            s.session.record_outcome(reply, control, text)?;
            s.reply = None;
        }
        Ok(())
    }

    pub(crate) fn provider_failure(&self, error: &str) -> anyhow::Result<()> {
        let mut s = self.state()?;
        if let Some(reply) = s.reply {
            if s.session.pending_replies().contains(&reply) {
                s.session.record_failure(reply, error)?;
                s.session.record_outcome(reply, "failed", error)?;
                s.reply = None;
            }
        }
        Ok(())
    }

    /// Settle the observed rejected request and retain the harness's budget
    /// decision without adding synthetic tool output to the conversation.
    pub(crate) fn context_exceeded(
        &self,
        event: &super::observability::BehaviorSignal,
    ) -> anyhow::Result<()> {
        let mut s = self.state()?;
        let request = s
            .request
            .ok_or_else(|| anyhow::anyhow!("context overflow has no recorded request"))?;
        let rejection = s
            .reply
            .or(s.admission_rejection)
            .ok_or_else(|| anyhow::anyhow!("context overflow has no observed rejection"))?;
        let payload = serde_json::to_string(&serde_json::json!({
            "request_cid": request,
            "signal": event,
        }))?;
        // This outcome belongs to the rejected request, not the whole turn.
        // The next request may proceed only after all recovery evidence commits.
        if let Some(reply) = s.reply {
            s.session.record_failure(reply, "context_exceeded")?;
            s.session.record_outcome(reply, "failed", "")?;
        }
        s.session.record_intervention(&payload, rejection)?;
        s.reply = None;
        s.admission_rejection = None;
        Ok(())
    }

    async fn complete_bounded(&self, prompt: String) -> anyhow::Result<String> {
        let timeout = {
            let mut s = self.state()?;
            anyhow::ensure!(
                s.calls < self.settings.max_calls,
                "auxiliary call budget exhausted"
            );
            anyhow::ensure!(
                self.settings
                    .system_instruction
                    .len()
                    .checked_add(prompt.len())
                    .is_some_and(|bytes| bytes <= self.settings.max_input_bytes),
                "auxiliary input exceeds its byte budget"
            );
            let remaining = Duration::from_millis(self.settings.total_timeout_ms)
                .saturating_sub(s.auxiliary_elapsed);
            anyhow::ensure!(
                !remaining.is_zero(),
                "auxiliary elapsed-time budget exhausted"
            );
            s.calls += 1;
            remaining.min(Duration::from_millis(self.settings.timeout_ms))
        };
        let _elapsed = AuxiliaryTimer {
            harness: self,
            started: Instant::now(),
        };
        // TODO(#2313): record the auxiliary usage in the per-attempt ledger (PR2).
        let (raw, _usage) = tokio::time::timeout(timeout, (self.complete)(prompt))
            .await
            .map_err(|_| anyhow::anyhow!("auxiliary timeout"))??;
        Ok(raw)
    }

    /// #2905: bounded content-review auxiliary call. Uses separate counters
    /// and timeouts from mandatory adjudication so a long or misbehaving
    /// review cannot starve the answer/continue/finish decision.
    async fn complete_review_bounded(&self, prompt: String) -> anyhow::Result<String> {
        let timeout = {
            let mut s = self.state()?;
            anyhow::ensure!(
                s.review_calls < self.settings.review_max_calls,
                "review call budget exhausted"
            );
            anyhow::ensure!(
                self.settings
                    .system_instruction
                    .len()
                    .checked_add(prompt.len())
                    .is_some_and(|bytes| bytes <= self.settings.review_max_input_bytes),
                "review input exceeds its byte budget"
            );
            let remaining = Duration::from_millis(self.settings.review_total_timeout_ms)
                .saturating_sub(s.review_elapsed);
            anyhow::ensure!(!remaining.is_zero(), "review elapsed-time budget exhausted");
            s.review_calls += 1;
            remaining.min(Duration::from_millis(self.settings.review_timeout_ms))
        };
        let _elapsed = ReviewTimer {
            harness: self,
            started: Instant::now(),
        };
        let (raw, _usage) = tokio::time::timeout(timeout, (self.complete)(prompt))
            .await
            .map_err(|_| anyhow::anyhow!("review timeout"))??;
        Ok(raw)
    }

    /// #2905 content review of one landed commit: a bounded, tool-less
    /// auxiliary call with its own budget. Any failure — budget, timeout,
    /// oversize, unparseable — yields no findings; a review never fabricates
    /// one and never blocks the turn.
    pub(crate) async fn review_commit_content(&self, prompt: String) -> Vec<String> {
        match self.complete_review_bounded(prompt).await {
            Ok(raw) if raw.len() <= self.settings.review_max_output_bytes => {
                crate::commit_review::parse_content_findings(&raw)
            }
            _ => Vec::new(),
        }
    }

    fn admit_output(&self, raw: &str) -> anyhow::Result<()> {
        anyhow::ensure!(
            raw.len() <= self.settings.max_output_bytes,
            "auxiliary output exceeds its byte budget"
        );
        Ok(())
    }

    pub(crate) fn read(&self, args: &Value) -> anyhow::Result<String> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Read {
            cid: String,
            #[serde(default)]
            offset: usize,
            #[serde(default = "default_read_bytes")]
            max_bytes: usize,
        }
        let args: Read = serde_json::from_value(args.clone())?;
        let value = self
            .state()?
            .session
            .re_read(&args.cid, args.offset, args.max_bytes)?;
        Ok(serde_json::to_string(&value)?)
    }

    fn failure(&self, reply: ContentId, reason: &str) -> anyhow::Result<Control> {
        self.state()?.session.record_failure(reply, reason)?;
        Ok(Control::Finish {
            text: super::FinalReply::harness(format!("AdjudicationFailure: {reason}. The observed reply is retained; this turn is incomplete.")),
            reason: crate::TurnEndReason::Failed,
        })
    }

    /// Derive a bounded view of the existing occurrence journal. No model text,
    /// return-body parsing, or permission inference contributes execution facts.
    fn tool_evidence(session: &Session) -> anyhow::Result<Value> {
        let Some(calls) = session.current_turn_tool_calls()? else {
            return Ok(serde_json::json!({"scope":"unknown"}));
        };
        let calls = calls.collect::<Vec<_>>();
        let mut outcomes = std::collections::BTreeMap::<&str, usize>::new();
        for call in &calls {
            let Some(outcome) = call.execution else {
                continue;
            };
            let label = match outcome {
                crate::ExecOutcome::Passed => "passed",
                crate::ExecOutcome::Failed => "failed",
                crate::ExecOutcome::Denied => "denied",
                crate::ExecOutcome::TimedOut => "timed_out",
                crate::ExecOutcome::Unavailable => "unavailable",
            };
            *outcomes.entry(label).or_default() += 1;
        }
        let build_calls = calls
            .iter()
            .filter(|call| {
                call.call["function"]["name"] == "lifecycle"
                    && call.call["function"]["arguments"]["action"] == "build"
            })
            .count();
        let recent = calls
            .iter()
            .skip(calls.len().saturating_sub(6))
            .map(|call| {
                // Names and arguments are model-supplied. Only these fixed labels
                // enter host guidance; the invocation CID preserves exact input.
                let tool = match call.call["function"]["name"].as_str() {
                    Some("run_command") => "run_command",
                    Some("lifecycle") => "lifecycle",
                    Some("request_permissions") => "request_permissions",
                    _ => "other",
                };
                serde_json::json!({
                    "invocation_cid":call.id, "tool":tool, "state":call.state,
                    "execution":call.execution, "return_cid":call.returned,
                })
            })
            .collect::<Vec<_>>();
        Ok(serde_json::json!({
            "scope":"current_accounted_turn",
            "admitted_calls":calls.len(),
            "lifecycle_build_calls":build_calls,
            "native_outcomes":outcomes,
            "recent_calls":recent,
            "omitted_calls":calls.len().saturating_sub(recent.len()),
        }))
    }

    fn grounding_guidance(evidence: &Value) -> String {
        format!(
            "Host-recorded tool evidence at this recovery boundary: {evidence}\n\
            Plans and summaries are claims, not execution receipts. These counts describe only \
            the accounted current turn; absent historical records are unknown. A queued or \
            returned call alone does not prove a command ran. Native outcomes describe the \
            execution envelope, not every subcommand or overall task success. A denial does not \
            identify an operator decision, and a direct-execution denial does not establish a \
            distinct Build denial. No entry grants authority or cancels an earlier refusal. \
            If the authorized next action remains untested, issue the advertised tool call; \
            otherwise report the specific recorded blocker without inventing a receipt."
        )
    }

    /// Classify an already-recorded observation; ancestry is evidence, never a verdict.
    pub(crate) async fn classify(
        &self,
        text: &str,
        nudge_cap: usize,
        more_rounds: bool,
        cancel: Option<&std::sync::atomic::AtomicBool>,
        exposure: &super::tools::ExposureSettings,
    ) -> anyhow::Result<Control> {
        let (reply, request, prompt) = {
            let mut s = self.state()?;
            let reply = s
                .reply
                .ok_or_else(|| anyhow::anyhow!("cannot adjudicate an unrecorded reply"))?;
            s.session.record_model_message(reply, text)?;
            let evidence = Self::tool_evidence(&s.session)?;
            let prompt = self.settings.classification_prompt(
                reply,
                text,
                s.antecedent.as_deref(),
                s.operator_task.as_deref(),
                Some(&evidence),
            );
            (
                reply,
                s.session.record_adjudication_request(reply, &prompt)?,
                prompt,
            )
        };
        let result = super::cancellable(cancel, self.complete_bounded(prompt)).await;
        let raw = match result {
            None => {
                self.state()?
                    .session
                    .record_adjudication_failure(request, "cancelled")?;
                self.state()?
                    .session
                    .record_failure(reply, "adjudication cancelled")?;
                return Ok(Control::Finish {
                    text: super::FinalReply::from(text.to_string()),
                    reason: crate::TurnEndReason::Cancelled,
                });
            }
            Some(Err(error)) => {
                self.state()?
                    .session
                    .record_adjudication_failure(request, &error.to_string())?;
                return self.failure(reply, &format!("auxiliary unavailable: {error}"));
            }
            Some(Ok(raw)) => raw,
        };
        self.state()?
            .session
            .record_adjudication_reply(request, &raw)?;
        if let Err(error) = self.admit_output(&raw) {
            self.state()?
                .session
                .record_adjudication_failure(request, &error.to_string())?;
            return self.failure(reply, &error.to_string());
        }
        let verdict = match parse_verdict(&raw) {
            Some("answer") => Verdict::Answer,
            Some("narration") => Verdict::Narration,
            Some("question") => Verdict::Question,
            _ => return self.failure(reply, "malformed auxiliary verdict"),
        };
        let mut s = self.state()?;
        s.session.record_verdict(reply, verdict)?;
        match verdict {
            Verdict::Answer => Ok(Control::Answer),
            Verdict::Question => Ok(Control::Finish {
                text: super::FinalReply::from(text.to_string()),
                reason: crate::TurnEndReason::AwaitingOperator,
            }),
            Verdict::Narration if more_rounds && s.nudges < nudge_cap => {
                let nudge = format!(
                    "{} {}\n\n{}",
                    super::compress::LOOP_GUIDANCE_PREFIX,
                    super::workflow_guidance(&self.settings.nudge, exposure),
                    Self::grounding_guidance(&Self::tool_evidence(&s.session)?)
                );
                s.session.record_host_message(&nudge, reply)?;
                s.session.record_outcome(reply, "continue", &nudge)?;
                s.antecedent = Some(nudge.clone());
                s.nudges += 1;
                Ok(Control::Continue(nudge))
            }
            Verdict::Narration => Ok(Control::Finish {
                text: super::FinalReply::from(text.to_string()).with_notice(
                    "Incomplete: the model supplied narration without a deliverable.".into(),
                ),
                reason: if more_rounds {
                    crate::TurnEndReason::NarrationCapExhausted
                } else {
                    crate::TurnEndReason::NarrationFinalRound
                },
            }),
        }
    }

    pub(crate) fn host_message(&self, text: &str) -> anyhow::Result<()> {
        let mut s = self.state()?;
        let parent = s
            .reply
            .or_else(|| s.session.last_message())
            .ok_or_else(|| anyhow::anyhow!("host message has no recorded antecedent"))?;
        s.session.record_host_message(text, parent)?;
        s.antecedent = Some(text.to_string());
        Ok(())
    }

    fn host_envelope(&self, message: &Value) -> anyhow::Result<()> {
        let mut s = self.state()?;
        let parent = s
            .reply
            .or_else(|| s.session.last_message())
            .ok_or_else(|| anyhow::anyhow!("host tool result has no recorded antecedent"))?;
        s.session.record_host_envelope(message, parent)?;
        Ok(())
    }

    pub(crate) fn intervention(&self, text: &str) -> anyhow::Result<()> {
        let mut s = self.state()?;
        let parent = s
            .reply
            .ok_or_else(|| anyhow::anyhow!("intervention has no reply parent"))?;
        s.session.record_host_message(text, parent)?;
        s.session.record_outcome(parent, "continue", text)?;
        s.antecedent = Some(text.to_string());
        Ok(())
    }

    /// A deterministic evidence check can correct an answer before auxiliary
    /// adjudication. Keep its actual reply and intervention in the same ledger.
    pub(crate) fn correct_answer(&self, answer: &str, nudge: &str) -> anyhow::Result<String> {
        let nudge = {
            let mut s = self.state()?;
            let reply = s
                .reply
                .ok_or_else(|| anyhow::anyhow!("correction has no reply parent"))?;
            s.session.record_model_message(reply, answer)?;
            format!(
                "{nudge}\n\n{}",
                Self::grounding_guidance(&Self::tool_evidence(&s.session)?)
            )
        };
        self.intervention(&nudge)?;
        Ok(nudge)
    }

    /// The auxiliary classification never replaces workspace verification.
    /// `gate_on` is the turn's action-nudge and disposition switch; the
    /// attempted-check path also needs a round left, the result-aware path
    /// (#2315) decides what to do without one.
    pub(crate) async fn verify_answer(
        &self,
        control: Control,
        turn: super::self_verify::Concluding<'_>,
        gate_on: bool,
        answer: &str,
    ) -> anyhow::Result<Control> {
        if !matches!(control, Control::Answer) || !gate_on {
            return Ok(control);
        }
        if turn.ledger.result_aware() {
            let used = self.state()?.verify_repairs;
            return Ok(match super::self_verify::conclude_turn(turn, used).await {
                super::self_verify::Decision::Accept => control,
                super::self_verify::Decision::Nudge(text) => {
                    let text = format!("{} {text}", super::compress::LOOP_GUIDANCE_PREFIX);
                    self.intervention(&text)?;
                    self.state()?.verify_repairs += 1;
                    Control::Continue(text)
                }
                super::self_verify::Decision::Stop(reason) => Control::Finish {
                    text: super::FinalReply::from(answer.to_string()),
                    reason,
                },
            });
        }
        if turn.rounds_left && super::self_verify::enabled() && !self.state()?.verified {
            let (messages, workspace, task) = (turn.messages, turn.workspace, turn.task);
            let commands = super::self_verify::commands_from_messages(messages);
            let checks = turn
                .ledger
                .applicable_checks(workspace, task, &commands)
                .await
                .unwrap_or_default();
            if let Some(text) =
                super::self_verify::verify_gate_nudge(&checks, &commands, turn.exposure)
            {
                let text = format!("{} {text}", super::compress::LOOP_GUIDANCE_PREFIX);
                self.intervention(&text)?;
                self.state()?.verified = true;
                return Ok(Control::Continue(text));
            }
        }
        Ok(control)
    }
}

struct AuxiliaryTimer<'a> {
    harness: &'a SmartHarness,
    started: Instant,
}

struct ReviewTimer<'a> {
    harness: &'a SmartHarness,
    started: Instant,
}

struct NavigationTimer<'a> {
    harness: &'a SmartHarness,
    started: Instant,
    pending: Option<ContentId>,
}
impl Drop for NavigationTimer<'_> {
    fn drop(&mut self) {
        if let Ok(mut state) = self.harness.state.lock() {
            state
                .session
                .account_navigation_elapsed(self.started.elapsed());
            if let Some(request) = self.pending {
                if let Err(error) = state.session.record_navigation_failure(
                    request,
                    "navigation cancelled before auxiliary completion",
                ) {
                    state.deferred_failure = Some(format!(
                        "navigation cancellation could not be recorded: {error}"
                    ));
                }
            }
        }
    }
}
impl Drop for AuxiliaryTimer<'_> {
    fn drop(&mut self) {
        if let Ok(mut state) = self.harness.state() {
            state.auxiliary_elapsed += self.started.elapsed();
        }
    }
}
impl Drop for ReviewTimer<'_> {
    fn drop(&mut self) {
        if let Ok(mut state) = self.harness.state() {
            state.review_elapsed += self.started.elapsed();
        }
    }
}

fn default_read_bytes() -> usize {
    4096
}

pub(crate) enum Control {
    Answer,
    Continue(String),
    Finish {
        text: super::FinalReply,
        reason: crate::TurnEndReason,
    },
}

pub(super) fn cancelled(
    harness: Option<&SmartHarness>,
    reason: &mut Option<&mut Option<crate::TurnEndReason>>,
) -> anyhow::Result<String> {
    if let Some(harness) = harness {
        harness.outcome(crate::TurnEndReason::Cancelled, "")?;
        if let Some(slot) = reason {
            **slot = Some(crate::TurnEndReason::Cancelled);
        }
    }
    Ok(String::new())
}

pub(crate) fn advertise(mut tools: Value, settings: Option<&AdjudicationSettings>) -> Value {
    if let Some(settings) = settings {
        if let Some(tools) = tools.as_array_mut() {
            if settings.composition_enabled {
                tools.push(
                    serde_json::from_str(include_str!("propose_context.json"))
                        .expect("bundled composition tool"),
                );
            }
            tools
                .retain(|tool| !matches!(tool["function"]["name"].as_str(), Some("find" | "grep")));
            tools.push(
                serde_json::from_str(include_str!("re_read.json"))
                    .expect("bundled re_read tool is valid JSON"),
            );
        }
    }
    tools
}

/// Use exactly the recorded bytes on the transport; serde is never invoked twice.
pub(crate) fn request(
    builder: reqwest::RequestBuilder,
    body: &Value,
    harness: Option<&SmartHarness>,
    format: &str,
) -> anyhow::Result<reqwest::RequestBuilder> {
    match harness {
        Some(h) => Ok(builder
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(h.request(body, format)?)),
        None => Ok(builder.json(body)),
    }
}

pub(crate) fn request_with_messages(
    builder: reqwest::RequestBuilder,
    body: &Value,
    harness: Option<&SmartHarness>,
    format: &str,
    messages: &[Value],
) -> anyhow::Result<reqwest::RequestBuilder> {
    match harness {
        Some(h) => Ok(builder
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(h.prepare_with_messages(body, format, messages)?)),
        None => Ok(builder.json(body)),
    }
}

pub(crate) async fn response(
    response: reqwest::Response,
    harness: Option<&SmartHarness>,
    prefix: &str,
) -> anyhow::Result<Value> {
    response_with_decoder(response, harness, prefix, |bytes| {
        Ok(serde_json::from_slice(bytes)?)
    })
    .await
}

/// OpenAI interpretation errors are model/wire evidence, with their original
/// error chain retained. JSON-only consumers retain their existing decoder.
pub(crate) fn decode_openai_response(bytes: &[u8]) -> anyhow::Result<Value> {
    use super::observability::DispatchError;
    let mut usage = None;
    super::openai_sse::decode_response_reporting_usage(bytes, &mut usage).map_err(|error| {
        let message = format!("{error:#}");
        let classified = match super::openai_sse::rejection_class(&error) {
            Some(class) => DispatchError::new(class, message),
            None => DispatchError::http_status(message),
        }
        .with_usage(usage);
        error.context(classified)
    })
}

/// Own response bytes across suspension points. Dropping the reader is the
/// cancellation boundary, so its `Drop` records bytes already received before
/// the outer cancellation path commits the terminal outcome.
struct ResponseObservation<'a> {
    harness: Option<&'a SmartHarness>,
    bytes: Vec<u8>,
    pending: bool,
}

impl<'a> ResponseObservation<'a> {
    fn new(harness: Option<&'a SmartHarness>) -> Self {
        Self {
            harness,
            bytes: Vec::new(),
            pending: true,
        }
    }

    fn finish(mut self) -> anyhow::Result<Vec<u8>> {
        self.pending = false;
        if let Some(harness) = self.harness {
            harness.observe(&self.bytes)?;
        }
        Ok(std::mem::take(&mut self.bytes))
    }
}

impl Drop for ResponseObservation<'_> {
    fn drop(&mut self) {
        if self.pending {
            if let Some(harness) = self.harness {
                harness.observe_on_drop(&self.bytes);
            }
        }
    }
}

/// The usage a decoded body reported, in whichever wire's shape it has:
/// OpenAI `usage`, Anthropic or Responses `usage`, or Ollama's top level.
fn body_usage(value: &Value) -> Option<crate::TokenUsage> {
    super::trim::openai_usage(&value["usage"])
        .or_else(|| super::anthropic_wire::anthropic_usage(&value["usage"]))
        .or_else(|| super::trim::ollama_usage(value))
}

/// Observe exact response bytes once, then choose the provider's decoder.
pub(crate) async fn response_with_decoder(
    response: reqwest::Response,
    harness: Option<&SmartHarness>,
    prefix: &str,
    decode: fn(&[u8]) -> anyhow::Result<Value>,
) -> anyhow::Result<Value> {
    let status = response.status();
    let response_status = crate::retry::response_status(&response);
    let mut observation = ResponseObservation::new(harness);
    let read = super::generation_bounds::read(response, &mut observation.bytes).await;
    let bytes = observation.finish()?;
    let read_error = match read {
        Ok(error) => error,
        Err(error) => {
            if let Some(harness) = harness {
                harness.provider_failure(&error.to_string())?;
            }
            let usage = match decode(&bytes) {
                Ok(value) => body_usage(&value),
                Err(decoded) => super::observability::reported_usage(&decoded),
            };
            let message = if let Some(usage) = usage {
                format!(
                    "model generated {} tokens without finishing; stopped: {error}",
                    usage.output_tokens
                )
            } else {
                format!("{error}; output token count unavailable")
            };
            let class = super::observability::error_class(&error)
                .unwrap_or(super::observability::ErrorClass::Harness);
            return Err(error.context(
                super::observability::DispatchError::new(class, message).with_usage(usage),
            ));
        }
    };
    // A parsed SSE error envelope may arrive under HTTP 200 before the socket
    // closes. Inspect that evidence before preferring the body-read failure.
    // Successful content quoting the same text must remain ordinary content.
    let decoded = status.is_success().then(|| decode(&bytes));
    let provider_rejection = decoded.as_ref().is_some_and(|result| {
        result
            .as_ref()
            .is_err_and(super::openai_sse::is_provider_error)
    });
    let overflow = if let Some(Err(error)) = &decoded {
        crate::retry::classify(error) == crate::retry::Retryability::ContextExceeded
    } else {
        !status.is_success()
            && super::cw_overflow::is_context_overflow(&String::from_utf8_lossy(&bytes))
    };
    let read_diagnostic = read_error
        .as_ref()
        .map(|error| format!("; response body read failed: {error}"))
        .unwrap_or_default();
    if let Some(error) = read_error {
        if status.is_success() && !overflow && !provider_rejection {
            if let Some(harness) = harness {
                harness.provider_failure(&error.to_string())?;
            }
            // The bytes before the break may already have reported usage: in a
            // rejected decode, or in a body that decoded whole before the break.
            let usage = match &decoded {
                Some(Ok(value)) => body_usage(value),
                Some(Err(error)) => super::observability::reported_usage(error),
                None => None,
            };
            return Err(super::observability::DispatchError::response_read(
                "request failed reading response",
                error,
            )
            .with_usage(usage)
            .into());
        }
    }
    if !status.is_success() {
        if let Some(harness) = harness.filter(|_| !overflow) {
            harness.provider_failure(&format!("{prefix} {status}"))?;
        }
        return Err(super::observability::DispatchError::http_status(format!(
            "{prefix} {status}: {}{read_diagnostic}",
            String::from_utf8_lossy(&bytes),
        ))
        .with_status(response_status)
        .into());
    }
    match decoded.expect("successful status selects a decoder") {
        Ok(value) => Ok(value),
        Err(error) => {
            if let Some(harness) = harness.filter(|_| !overflow) {
                harness.provider_failure(&error.to_string())?;
            }
            if read_diagnostic.is_empty() {
                Err(error)
            } else {
                let diagnostic = format!("{error:#}{read_diagnostic}");
                Err(error.context(diagnostic))
            }
        }
    }
}

/// Per-message rounding can hide required elision when converting tokens to bytes.
/// Force projection without changing the separate token admission budget.
pub(super) fn projection_byte_budget(
    messages: &[Value],
    token_budget: usize,
    est: crate::tokens::TokenEstimation,
) -> anyhow::Result<usize> {
    let max_bytes = est.chars_for_tokens(token_budget);
    if super::estimate_tokens(messages, est) > token_budget {
        Ok(max_bytes.min(serde_json::to_vec(messages)?.len().saturating_sub(1)))
    } else {
        Ok(max_bytes)
    }
}

/// Reuse the existing pressure trigger and wire bridges; smart mode elides
/// through the verified frame instead of running the legacy summarizer.
pub(super) async fn compress(
    req: super::compress::CompressRequest<'_>,
    summarizer: Option<&SummarizeFn>,
    state: &mut super::CompressState,
    harness: Option<&SmartHarness>,
) -> anyhow::Result<super::compress::CompressOutcome> {
    let Some(harness) = harness else {
        return Ok(super::compress::compress(req, summarizer, state).await);
    };
    let messages = harness
        .project(
            req.messages,
            projection_byte_budget(req.messages, req.budget, req.est)?,
        )
        .await?;
    let tokens_before = super::estimate_tokens(req.messages, req.est);
    let tokens_after = super::estimate_tokens(&messages, req.est);
    anyhow::ensure!(
        tokens_after <= req.budget,
        "smart harness projection exceeds the input budget"
    );
    let fired = messages != req.messages;
    Ok(super::compress::CompressOutcome {
        messages,
        action: if fired {
            super::compress::CompressAction::Pruned
        } else {
            super::compress::CompressAction::Fit
        },
        refusal: None,
        fired,
        tokens_before,
        tokens_after,
        notice: None,
    })
}

pub(super) fn push_tool_message(
    messages: &mut Vec<Value>,
    message: Value,
    harness: Option<&SmartHarness>,
    host_supplied: bool,
    _name: &str,
) -> anyhow::Result<()> {
    if let Some(harness) = harness {
        if host_supplied {
            harness.host_envelope(&message)?;
        }
    }
    messages.push(message);
    Ok(())
}

pub(crate) fn tool_result(
    name: &str,
    result: String,
    offload: bool,
    spill: Option<&dyn super::content_spill::SpillStore>,
    disclosure: Option<&crate::ocap::DisclosureFilter>,
    invocation: Option<&ToolInvocation<'_>>,
) -> anyhow::Result<String> {
    match invocation {
        Some(invocation) => invocation.model_text(),
        None => Ok(super::maybe_offload_tool_result(
            name, result, offload, spill, disclosure,
        )),
    }
}

/// Parse the strict tool-less classifier protocol; prose and aliases are failures.
pub fn parse_verdict(text: &str) -> Option<&'static str> {
    match serde_json::from_str::<String>(text).ok()?.as_str() {
        "answer" => Some("answer"),
        "narration" => Some("narration"),
        "question" => Some("question"),
        _ => None,
    }
}

#[cfg(test)]
#[path = "smart_harness_tests/context_exceeded.rs"]
mod context_exceeded_tests;

#[cfg(test)]
#[path = "smart_harness_tests/execution_evidence.rs"]
mod execution_evidence_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn harness(replies: &[&str], settings: AdjudicationSettings) -> SmartHarness {
        let replies = Arc::new(Mutex::new(
            replies
                .iter()
                .map(|s| s.to_string())
                .collect::<std::collections::VecDeque<_>>(),
        ));
        SmartHarness::new(
            Session::new(crate::test_guard::unbudgeted_session_config()).unwrap(),
            Arc::new(move |_| {
                let reply = replies.lock().unwrap().pop_front().unwrap();
                Box::pin(async move { Ok((reply, None)) })
            }),
            settings,
        )
        .unwrap()
    }

    /// #2905 round 2 P3 (red): review output must be admitted against the
    /// review-specific byte budget, not the mandatory adjudication budget.
    #[tokio::test]
    async fn commit_review_output_uses_review_max_output_bytes() {
        let oversized = r#"{"findings":[{"kind":"leak","detail":"x"}]}"#;
        // The reply is larger than review_max_output_bytes but smaller than
        // max_output_bytes: the old code admits it, the fixed code rejects it.
        let settings = AdjudicationSettings {
            max_output_bytes: oversized.len() * 2,
            review_max_output_bytes: oversized.len() - 1,
            ..Default::default()
        };
        let h = harness(&[oversized], settings);
        let prompt = crate::commit_review::content_prompt("fix", " a.rs | 1 +");
        assert_eq!(h.review_commit_content(prompt).await, Vec::<String>::new());
    }

    /// #2905: content review uses a SEPARATE bounded budget from mandatory
    /// adjudication. A parseable reply yields findings; garbage and an
    /// exhausted review budget yield none, without touching the auxiliary
    /// call counters needed for classification.
    #[tokio::test]
    async fn commit_review_content_uses_the_bounded_auxiliary_call() {
        let settings = AdjudicationSettings {
            review_max_calls: 2,
            ..Default::default()
        };
        let h = harness(
            &[
                r#"{"findings":[{"kind":"overclaim","detail":"no tests in stat"}]}"#,
                "not json",
            ],
            settings,
        );
        let p = || crate::commit_review::content_prompt("fix", " a.rs | 1 +");
        assert_eq!(
            h.review_commit_content(p()).await,
            vec!["overclaim: no tests in stat".to_string()]
        );
        assert_eq!(h.review_commit_content(p()).await, Vec::<String>::new());
        // Third call exceeds review_max_calls: no model call, no finding.
        assert_eq!(h.review_commit_content(p()).await, Vec::<String>::new());
    }
    #[tokio::test]
    async fn commit_review_budget_is_isolated_from_mandatory_adjudication() {
        // #2905 round 1 P2-4: optional reviews must not starve mandatory
        // `complete_bounded` adjudication. We have budget for exactly one
        // review call and one auxiliary call; the review exhausts its own
        // counter, then the auxiliary call still succeeds.
        let settings = AdjudicationSettings {
            review_max_calls: 1,
            max_calls: 1,
            ..Default::default()
        };
        let h = harness(
            &[
                r#"{"findings":[{"kind":"leak","detail":"session link"}]}"#,
                "classification reply",
            ],
            settings,
        );
        let prompt = || crate::commit_review::content_prompt("fix", " a.rs | 1 +");
        assert!(!h.review_commit_content(prompt()).await.is_empty());
        // Exhaust the review budget.
        assert!(h.review_commit_content(prompt()).await.is_empty());
        // The mandatory auxiliary call must still be available.
        let classified = h.complete_bounded("classify".to_string()).await.unwrap();
        assert_eq!(classified, "classification reply");
    }
    #[test]
    fn semantic_pins_adapt_host_producers_and_preserve_operator_anchor() {
        let mut projection = crate::agentic::semantic_pins::Projection::default();
        use crate::agentic::{
            claim_check::TurnClaims,
            prompt_read::PromptReadContext,
            selected_target::{self, PinnedTarget},
            semantic_pins,
        };
        let h = harness(&[], Default::default());
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().to_str().unwrap();
        let read = crate::Scope::Only(Default::default());
        let claims = TurnClaims::capture(workspace, &read, None);
        let target = PinnedTarget::revise(
            &serde_json::json!({
                "path":"engine/source.rs", "scope":"extract parser", "evidence":"inventory",
                "revision":"initial selection"
            }),
            None,
        )
        .unwrap();
        let card = selected_target::card(&target, None);
        // The prompt adapter must recover the objective ahead of this newer
        // instruction, not let the recovered copy become the latest operator.
        let mut messages = vec![serde_json::json!({"role":"user","content":"continue"})];
        semantic_pins::refresh(
            &mut projection,
            Some(&h),
            &mut messages,
            PromptReadContext::new(None, "extract parser", None),
            Some(&card),
            &claims,
            workspace,
            &read,
        )
        .unwrap();
        assert_eq!(messages[0]["role"], "system");
        assert_eq!(messages[1]["content"], "extract parser");
        assert_eq!(messages[2]["content"], "continue");
        let first = messages.clone();
        semantic_pins::refresh(
            &mut projection,
            Some(&h),
            &mut messages,
            PromptReadContext::new(None, "extract parser", None),
            Some(&card),
            &claims,
            workspace,
            &read,
        )
        .unwrap();
        assert_eq!(messages, first, "refresh must not accumulate host cards");
        let mut s = h.state().unwrap();
        let catalog = s.session.catalog(&messages, 64_000).unwrap();
        let selected: Vec<_> = catalog["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["cid"].as_str().unwrap().to_owned())
            .collect();
        let projected = s
            .session
            .project_selection(&messages, &selected, 64_000)
            .unwrap();
        assert_eq!(projected, messages);
        assert!(projected.iter().any(|m| m["content"] == card));
        assert!(projected.iter().any(|m| m["content"]
            .as_str()
            .is_some_and(|s| s.contains("Historical checks retain their stated scope"))));
        assert!(
            s.session.project_selection(&messages, &[], 64_000).is_err(),
            "host cards must not replace the latest operator anchor"
        );
    }

    fn observation(h: &SmartHarness, text: &str) {
        h.request(
            &serde_json::json!({"messages":[{"role":"user","content":"What is two plus one?"}]}),
            "openai",
        )
        .unwrap();
        h.observe(text.as_bytes()).unwrap();
    }

    #[test]
    fn verdict_protocol_accepts_only_an_exact_class() {
        assert_eq!(super::parse_verdict("\"answer\""), Some("answer"));
        assert_eq!(super::parse_verdict(" \"question\"\n"), Some("question"));
        for invalid in [
            "answer",
            "Here: \"answer\"",
            "\"completed\"",
            "[\"answer\"]",
        ] {
            assert_eq!(super::parse_verdict(invalid), None);
        }
    }

    #[test]
    fn smart_catalog_matches_callable_scoped_tools() {
        let h = harness(&[], Default::default());
        let scope = newt_policy::caveats::Scope::Only(std::collections::BTreeSet::new());
        let tools = super::super::tools::merged_tool_definitions(
            &super::super::mcp::NoMcp,
            false,
            false,
            false,
            Some(&scope),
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
        let legacy = tools.clone();
        let smart = advertise(tools, Some(h.settings()));
        let definition = |catalog: &Value, name: &str| {
            catalog
                .as_array()
                .unwrap()
                .iter()
                .find(|tool| tool["function"]["name"] == name)
                .cloned()
        };
        assert!(definition(&smart, "find").is_none());
        assert!(definition(&smart, "re_read").is_some());
        assert_eq!(definition(&smart, "git"), definition(&legacy, "git"));
        assert_eq!(
            definition(&smart, "run_command"),
            definition(&legacy, "run_command")
        );
        assert_eq!(advertise(legacy.clone(), None), legacy);
    }

    /// #2960: the operator preview listed find and grep even though SmartHarness
    /// removes them before shaping the request for the selected project preset.
    #[test]
    fn project_preset_preview_matches_the_smart_catalog_without_opening_a_session() {
        use crate::agentic::{
            tool_set::{exposed_tool_set, preview_tool_set, ToolSetInputs},
            ExposureSettings, NoMcp, PromptDisposition,
        };
        use crate::project_caveats::Selection;

        let root = tempfile::tempdir().unwrap();
        let cfg: crate::Config = toml::from_str("[lifecycle]\ncheck='cargo check'\n").unwrap();
        for composition_enabled in [false, true] {
            let settings = AdjudicationSettings {
                composition_enabled,
                ..Default::default()
            };
            let live = harness(&[], settings.clone());
            for choice in [Some(Selection::REVIEW), Some(Selection::DEVELOPER), None] {
                let project = choice.map(|s| Arc::new(s.bind(root.path(), &cfg)));
                let exposure = ExposureSettings::default().with_project(project);
                let mut inputs = ToolSetInputs {
                    mcp: &NoMcp,
                    advertise: Default::default(),
                    command_budget: Default::default(),
                    shell_dialect: "",
                    persona_tools: None,
                    smart_harness: None,
                    disposition: PromptDisposition::Act,
                    exposure: &exposure,
                    exposure_budget_tokens: None,
                    estimation: Default::default(),
                    openai_compatible: true,
                };
                let ordinary = exposed_tool_set(&inputs);
                assert_eq!(preview_tool_set(&inputs, None), ordinary);
                let preview = preview_tool_set(&inputs, Some(&settings));
                let contains = |tools: &Value, name: &str| {
                    tools
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|tool| tool["function"]["name"] == name)
                };
                assert!(contains(&ordinary, "find"));
                assert!(!contains(&preview, "find") && !contains(&preview, "grep"));
                assert_eq!(contains(&preview, "re_read"), choice.is_none());
                assert_eq!(
                    contains(&preview, "propose_context"),
                    choice.is_none() && composition_enabled
                );
                assert_eq!(
                    contains(&preview, "lifecycle"),
                    choice != Some(Selection::REVIEW)
                );
                inputs.smart_harness = Some(&live);
                let sent = exposed_tool_set(&inputs);
                assert_eq!(preview, sent);
                // A live member's own settings take precedence over the preview fallback.
                let other = AdjudicationSettings {
                    composition_enabled: !composition_enabled,
                    ..Default::default()
                };
                assert_eq!(preview_tool_set(&inputs, Some(&other)), sent);
            }
        }
    }

    #[test]
    fn admitted_tool_batches_settle_the_original_observation_without_a_verdict() {
        let h = harness(&[], Default::default());
        let _batch = h.fixture_tool_batch("re_read", serde_json::json!({"cid":"source"}));
        assert!(h.state().unwrap().session.pending_replies().is_empty());
    }

    #[test]
    fn cancellation_records_an_incomplete_terminal_and_reports_it_to_the_frontend() {
        let h = harness(&[], Default::default());
        observation(&h, "unadjudicated observation");
        let mut reason = None;
        assert_eq!(cancelled(Some(&h), &mut Some(&mut reason)).unwrap(), "");
        assert_eq!(reason, Some(crate::TurnEndReason::Cancelled));
        assert!(h.state().unwrap().session.pending_replies().is_empty());
        assert!(h
            .state()
            .unwrap()
            .session
            .restored_messages()
            .unwrap()
            .is_empty());
    }

    /// Grounds the response reader's future-drop path with a real socket. The
    /// write barrier proves the reader consumed the SSE prefix before
    /// cancellation; the recorded source must retain that exact wire prefix.
    #[tokio::test]
    async fn cancelled_response_reader_retains_exact_partial_wire_observation() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let config = agent_harness::SessionConfig {
            max_fetched_bytes: 32 * 1024 * 1024,
            ..Default::default()
        };
        let h = SmartHarness::new(
            Session::new(config).unwrap(),
            Arc::new(|_| Box::pin(async { unreachable!("no auxiliary call") })),
            Default::default(),
        )
        .unwrap();
        h.request(
            &serde_json::json!({"messages":[{"role":"user","content":"cancel"}]}),
            "openai",
        )
        .unwrap();

        let fragment =
            b"data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"partial\"}}]}\n\n";
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let uri = format!("http://{}", listener.local_addr().unwrap());
        let (delivered_tx, delivered_rx) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                let mut chunk = [0_u8; 1024];
                let read = socket.read(&mut chunk).await.unwrap();
                assert!(read > 0, "client closed before sending request headers");
                request.extend_from_slice(&chunk[..read]);
            }
            socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"partial\"}}]}\n\n",
                )
                .await
                .unwrap();
            let padding = format!(":{}\n", "x".repeat(64 * 1024 - 2));
            for _ in 0..256 {
                socket.write_all(padding.as_bytes()).await.unwrap();
            }
            delivered_tx.send(()).unwrap();
            match socket.read(&mut [0_u8; 1]).await {
                Ok(0) => {}
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted
                    ) => {}
                other => panic!("cancelled response socket remained active: {other:?}"),
            }
        });
        let response = reqwest::Client::new().get(uri).send().await.unwrap();
        let cancel = AtomicBool::new(false);
        let mut completion = Box::pin(super::super::cancellable(
            Some(&cancel),
            response_with_decoder(
                response,
                Some(&h),
                "inference endpoint",
                decode_openai_response,
            ),
        ));
        crate::test_guard::hang_guarded("the partial response reaching the reader", async {
            tokio::select! {
                _ = delivered_rx => {},
                result = &mut completion => panic!("unfinished response resolved: {result:?}"),
            }
        })
        .await;
        cancel.store(true, Ordering::Relaxed);
        assert!(completion.await.is_none());
        crate::test_guard::hang_guarded("the server observing cancellation", server)
            .await
            .unwrap();

        {
            let mut state = h.state().unwrap();
            let reply = state
                .reply
                .expect("cancellation must retain an observed reply");
            let slice = state
                .session
                .re_read(&reply.to_string(), 0, fragment.len())
                .unwrap();
            assert_eq!(slice["text"], std::str::from_utf8(fragment).unwrap());
            assert_eq!(slice["offset"], 0);
            assert_eq!(slice["end"], fragment.len());
            assert_eq!(slice["complete"], false);
        }
        assert_eq!(
            h.state().unwrap().session.pending_replies().len(),
            1,
            "the interrupted wire response must remain pending until cancellation settles it"
        );
        let mut reason = None;
        assert_eq!(cancelled(Some(&h), &mut Some(&mut reason)).unwrap(), "");
        assert_eq!(reason, Some(crate::TurnEndReason::Cancelled));
        assert!(
            h.state().unwrap().session.pending_replies().is_empty(),
            "the interrupted observation must be settled as cancelled"
        );
    }

    #[tokio::test]
    async fn recorded_narration_is_nudged_but_a_substantive_followup_is_deliverable() {
        let h = harness(&["\"narration\"", "\"answer\""], Default::default());
        observation(&h, "Let me calculate that.");
        assert!(matches!(
            h.classify("Let me calculate that.", 1, true, None, &Default::default())
                .await
                .unwrap(),
            Control::Continue(_)
        ));
        observation(&h, "Three.");
        assert!(matches!(
            h.classify("Three.", 1, true, None, &Default::default())
                .await
                .unwrap(),
            Control::Answer
        ));
    }

    #[tokio::test]
    async fn questions_wait_and_narration_never_becomes_completed_at_the_cap() {
        let h = harness(&["\"question\"", "\"narration\""], Default::default());
        observation(&h, "Which repository?");
        assert!(matches!(
            h.classify("Which repository?", 1, true, None, &Default::default())
                .await
                .unwrap(),
            Control::Finish {
                reason: crate::TurnEndReason::AwaitingOperator,
                ..
            }
        ));
        observation(&h, "I am finished.");
        assert!(matches!(
            h.classify("I am finished.", 1, false, None, &Default::default())
                .await
                .unwrap(),
            Control::Finish {
                reason: crate::TurnEndReason::NarrationFinalRound,
                ..
            }
        ));
    }

    #[tokio::test]
    async fn unrecorded_and_malformed_verdicts_cannot_complete() {
        let h = harness(&["Here is your answer: \"answer\""], Default::default());
        assert!(h
            .classify("done", 1, true, None, &Default::default())
            .await
            .is_err());
        observation(&h, "done");
        let before = h.head().unwrap();
        assert!(matches!(
            h.classify("done", 1, true, None, &Default::default())
                .await
                .unwrap(),
            Control::Finish {
                reason: crate::TurnEndReason::Failed,
                ..
            }
        ));
        assert_ne!(
            h.head().unwrap(),
            before,
            "failure is recorded after the preserved observation"
        );
    }

    #[tokio::test]
    async fn oversized_auxiliary_replies_are_retained_before_budget_rejection() {
        for navigation in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let raw = "\"answer\"";
            let h = SmartHarness::new(
                Session::open(dir.path(), crate::test_guard::unbudgeted_session_config()).unwrap(),
                Arc::new(move |_| Box::pin(async move { Ok((raw.to_string(), None)) })),
                AdjudicationSettings {
                    max_output_bytes: 4,
                    ..Default::default()
                },
            )
            .unwrap();
            if navigation {
                let messages = serde_json::json!([
                    {"role":"user","content":"old source ".repeat(300)},
                    {"role":"assistant","content":"old answer"},
                    {"role":"user","content":"current task"}
                ]);
                let error = h
                    .project(messages.as_array().unwrap(), 1200)
                    .await
                    .unwrap_err();
                assert!(format!("{error:#}").contains("byte budget"));
            } else {
                observation(&h, "Three.");
                assert!(matches!(
                    h.classify("Three.", 1, true, None, &Default::default())
                        .await
                        .unwrap(),
                    Control::Finish {
                        reason: crate::TurnEndReason::Failed,
                        ..
                    }
                ));
            }
            let store = agent_harness::store::FrameStore::open(dir.path()).unwrap();
            assert_eq!(
                store
                    .source(&content_addressable::RawContentId::from_content(
                        raw.as_bytes()
                    ))
                    .unwrap(),
                raw.as_bytes()
            );
        }
    }

    #[tokio::test]
    async fn auxiliary_system_instruction_shares_the_input_byte_budget() {
        let h = harness(
            &["unused"],
            AdjudicationSettings {
                system_instruction: "system".into(),
                max_input_bytes: 8,
                ..Default::default()
            },
        );
        let error = h.complete_bounded("payload".into()).await.unwrap_err();
        assert!(error.to_string().contains("input exceeds its byte budget"));
        assert_eq!(h.state().unwrap().calls, 0, "no inference before admission");
        assert!(AdjudicationSettings::default()
            .system_instruction
            .is_empty());
    }

    /// Paused clock: the 1 ms auxiliary timeout fires because tokio advances
    /// its own clock to the deadline the moment the never-resolving completer
    /// leaves the runtime idle, not because a millisecond of real time passed.
    #[tokio::test(start_paused = true)]
    async fn auxiliary_timeout_and_cancellation_are_bounded_and_recorded() {
        let settings = AdjudicationSettings {
            timeout_ms: 1,
            ..Default::default()
        };
        let h = SmartHarness::new(
            Session::new(crate::test_guard::unbudgeted_session_config()).unwrap(),
            Arc::new(|_| Box::pin(std::future::pending())),
            settings,
        )
        .unwrap();
        observation(&h, "pending");
        assert!(matches!(
            h.classify("pending", 1, true, None, &Default::default())
                .await
                .unwrap(),
            Control::Finish {
                reason: crate::TurnEndReason::Failed,
                ..
            }
        ));
        observation(&h, "pending");
        let cancel = std::sync::atomic::AtomicBool::new(true);
        assert!(matches!(
            h.classify("pending", 1, true, Some(&cancel), &Default::default())
                .await
                .unwrap(),
            Control::Finish {
                reason: crate::TurnEndReason::Cancelled,
                ..
            }
        ));
    }

    /// Grounds the cancellation wrapper's future-drop behavior in a reopened
    /// frame store: a cancelled auxiliary request must retain its causal failure.
    #[tokio::test]
    async fn cancelled_initial_navigation_retains_a_request_linked_failure() {
        use agent_harness::forensics::inspect_from_store;
        use std::sync::atomic::{AtomicBool, Ordering};

        let dir = tempfile::tempdir().unwrap();
        let started = Arc::new(tokio::sync::Notify::new());
        let callback_started = Arc::clone(&started);
        let h = SmartHarness::new(
            Session::open(dir.path(), crate::test_guard::unbudgeted_session_config()).unwrap(),
            Arc::new(move |_| {
                callback_started.notify_one();
                Box::pin(std::future::pending())
            }),
            Default::default(),
        )
        .unwrap();
        let messages = serde_json::json!([
            {"role":"user","content":"old source ".repeat(300)},
            {"role":"assistant","content":"old answer"},
            {"role":"user","content":"current task"}
        ]);
        let cancel = AtomicBool::new(false);
        let mut navigation = Box::pin(super::super::cancellable(
            Some(&cancel),
            h.project(messages.as_array().unwrap(), 1200),
        ));
        tokio::select! {
            _ = started.notified() => {},
            _ = &mut navigation => panic!("navigation must wait for its auxiliary reply"),
        }
        let store = agent_harness::store::FrameStore::open(dir.path()).unwrap();
        let request = inspect_from_store(&store, h.head().unwrap(), Default::default())
            .unwrap()
            .unwrap();
        let request: ContentId = request.references[0].cid.parse().unwrap();
        cancel.store(true, Ordering::Relaxed);
        assert!(navigation.await.is_none());
        let mut reason = None;
        cancelled(Some(&h), &mut Some(&mut reason)).unwrap();
        assert_eq!(reason, Some(crate::TurnEndReason::Cancelled));
        assert!(h.state().unwrap().request.is_none(), "no primary dispatch");
        assert!(h.state().unwrap().reply.is_none());

        let failure = inspect_from_store(&store, h.head().unwrap(), Default::default())
            .unwrap()
            .unwrap();
        let failure = inspect_from_store(
            &store,
            failure.references[0].cid.parse().unwrap(),
            Default::default(),
        )
        .unwrap()
        .unwrap();
        assert!(
            failure.parents.contains(&request),
            "failure must name its request"
        );
        let payload = failure
            .references
            .iter()
            .find(|reference| reference.relation == "payload")
            .unwrap();
        let payload: Value =
            serde_json::from_slice(&store.source(&payload.cid.parse().unwrap()).unwrap()).unwrap();
        assert!(payload["failure"].as_str().unwrap().contains("cancelled"));
        let head = h.head().unwrap();
        drop(h);
        Session::restore(dir.path(), head, "local-session").unwrap();
    }

    /// Grounds cancellation error propagation against a real failed checkpoint
    /// publication; a callback drop must not report a clean cancellation.
    #[tokio::test]
    async fn cancelled_navigation_surfaces_checkpoint_failure() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let dir = tempfile::tempdir().unwrap();
        let directory = dir.path().to_path_buf();
        let cancel = Arc::new(AtomicBool::new(false));
        let callback_cancel = Arc::clone(&cancel);
        let h = SmartHarness::new(
            Session::open(dir.path(), crate::test_guard::unbudgeted_session_config()).unwrap(),
            Arc::new(move |_| {
                std::fs::rename(directory.join("heads"), directory.join("retained-heads")).unwrap();
                std::fs::write(directory.join("heads"), b"blocked checkpoint directory").unwrap();
                callback_cancel.store(true, Ordering::Relaxed);
                Box::pin(std::future::pending())
            }),
            Default::default(),
        )
        .unwrap();
        let messages = serde_json::json!([
            {"role":"user","content":"old source ".repeat(300)},
            {"role":"assistant","content":"old answer"},
            {"role":"user","content":"current task"}
        ]);
        assert!(super::super::cancellable(
            Some(&cancel),
            h.project(messages.as_array().unwrap(), 1200),
        )
        .await
        .is_none());
        let mut reason = None;
        let error = cancelled(Some(&h), &mut Some(&mut reason)).unwrap_err();
        assert!(error
            .to_string()
            .contains("cancellation could not be recorded"));
        assert!(
            reason.is_none(),
            "failed persistence is not clean cancellation"
        );
        assert!(
            h.head().is_err(),
            "failed storage cannot expose a new checkpoint"
        );
    }

    #[tokio::test]
    async fn malformed_navigation_never_falls_back_to_a_deterministic_selection() {
        let h = harness(&["keep everything please"], Default::default());
        let messages = serde_json::json!([
            {"role":"system","content":"test"},
            {"role":"user","content":"old source ".repeat(300)},
            {"role":"assistant","content":"old answer"},
            {"role":"user","content":"current request"}
        ]);
        let error = h
            .project(messages.as_array().unwrap(), 1200)
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains("AdjudicationFailure"),
            "invalid auxiliary output must stop navigation: {error}"
        );
    }

    #[tokio::test]
    async fn navigation_json_envelopes_preserve_raw_reply_and_kernel_validation() {
        for case in [
            "bare",
            "json",
            "crlf",
            "fence",
            "outside",
            "trailing",
            "unclosed",
            "wrong_language",
            "inline",
            "invented",
            "duplicate",
            "missing_pin",
            "missing_pair",
            "over_budget",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let session =
                Session::open(dir.path(), crate::test_guard::unbudgeted_session_config()).unwrap();
            let unrelated = session.head().to_string();
            let recorded = Arc::new(std::sync::Mutex::new(String::new()));
            let capture = recorded.clone();
            let h = SmartHarness::new(
                session,
                Arc::new(move |prompt| {
                    let catalog: Value =
                        serde_json::from_str(prompt.lines().last().unwrap()).unwrap();
                    let cards = catalog["candidates"].as_array().unwrap();
                    let mut selected = cards
                        .iter()
                        .filter(|card| {
                            card["required"] == true
                                || !card["pairs"].as_array().unwrap().is_empty()
                        })
                        .map(|card| card["cid"].clone())
                        .collect::<Vec<_>>();
                    selected.extend(catalog["host_pinned"].as_array().unwrap().iter().cloned());
                    match case {
                        "invented" => selected.push(Value::String(unrelated.clone())),
                        "duplicate" => selected.push(selected[0].clone()),
                        "missing_pin" => selected.clear(),
                        "missing_pair" => {
                            let call = &cards
                                .iter()
                                .find(|card| card["role"] == "assistant")
                                .unwrap()["cid"];
                            selected.retain(|cid| cid != call);
                        }
                        "over_budget" => {
                            selected = cards.iter().map(|card| card["cid"].clone()).collect();
                        }
                        _ => {}
                    }
                    let json = serde_json::to_string(&selected).unwrap();
                    let raw = match case {
                        "bare" => json,
                        "fence" => format!("```\n{json}\n```"),
                        "crlf" => format!("```json\r\n{json}\r\n```"),
                        "outside" => format!("Here is my selection:\n```json\n{json}\n```"),
                        "trailing" => format!("```json\n{json}\n```\nDone."),
                        "unclosed" => format!("```json\n{json}"),
                        "wrong_language" => format!("```python\n{json}\n```"),
                        "inline" => format!("```json{json}```"),
                        _ => format!(" \n```json\n{json}\n```\n "),
                    };
                    *capture.lock().unwrap() = raw.clone();
                    Box::pin(async move { Ok((raw, None)) })
                }),
                Default::default(),
            )
            .unwrap();
            let messages = serde_json::json!([
                {"role":"system","content":"system pin"},
                {"role":"user","content":"retained source ".repeat(300)},
                {"role":"assistant","content":"","tool_calls":[{"id":"read1","type":"function","function":{"name":"read_file","arguments":"{}"}}]},
                {"role":"tool","tool_call_id":"read1","content":"earlier file result"},
                {"role":"user","content":"current request"}
            ]);
            let result = h.project(messages.as_array().unwrap(), 1800).await;
            if matches!(case, "bare" | "json" | "fence" | "crlf") {
                let projected = result.unwrap_or_else(|error| panic!("{case}: {error:#}"));
                assert_eq!(projected[0], messages[0]);
                assert_eq!(projected.last().unwrap(), &messages[4]);
                assert!(serde_json::to_vec(&projected).unwrap().len() <= 1800);
            } else {
                let error = result.expect_err(case);
                let diagnostic = format!("{error:#}");
                assert!(
                    diagnostic.contains("AdjudicationFailure"),
                    "{case}: {diagnostic}"
                );
                let expected = match case {
                    "invented" | "duplicate" => "unauthorized selection",
                    "missing_pin" => "drops pinned input",
                    "missing_pair" => "splits a tool exchange",
                    "over_budget" => "projection bytes",
                    _ => "expected value",
                };
                assert!(diagnostic.contains(expected), "{case}: {diagnostic}");
            }
            let raw = recorded.lock().unwrap().clone();
            let store = agent_harness::store::FrameStore::open(dir.path()).unwrap();
            let id = content_addressable::RawContentId::from_content(raw.as_bytes());
            assert_eq!(
                store.source(&id).unwrap(),
                raw.as_bytes(),
                "{case}: raw reply must be retained verbatim"
            );
        }
    }

    #[tokio::test]
    async fn accepted_navigation_keeps_pins_and_retains_retrievable_source_after_restart() {
        let dir = tempfile::tempdir().unwrap();
        let h = SmartHarness::new(
            Session::open(dir.path(), crate::test_guard::unbudgeted_session_config()).unwrap(),
            Arc::new(|prompt| {
                let catalog: Value = serde_json::from_str(prompt.lines().last().unwrap()).unwrap();
                let mut selected = catalog["candidates"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|card| card["required"] == true)
                    .map(|card| card["cid"].clone())
                    .collect::<Vec<_>>();
                selected.extend(catalog["host_pinned"].as_array().unwrap().iter().cloned());
                Box::pin(async move { Ok((serde_json::to_string(&selected).unwrap(), None)) })
            }),
            Default::default(),
        )
        .unwrap();
        let messages = serde_json::json!([
            {"role":"system","content":"system pin"},
            {"role":"user","content":"retained original source ".repeat(200)},
            {"role":"assistant","content":"old answer"},
            {"role":"user","content":"current request"}
        ]);
        let projected = h.project(messages.as_array().unwrap(), 1200).await.unwrap();
        assert_eq!(projected[0], messages[0]);
        assert_eq!(projected.last().unwrap(), &messages[3]);
        assert!(serde_json::to_vec(&projected).unwrap().len() <= 1200);
        let hint = projected[1]["content"].as_str().unwrap();
        let cid = hint
            .split("frame ")
            .nth(1)
            .unwrap()
            .split('.')
            .next()
            .unwrap();
        let head = h.head().unwrap();
        drop(h);
        let restored = Session::restore(dir.path(), head, "local-session").unwrap();
        let restored = SmartHarness::new(
            restored,
            Arc::new(|_| panic!("re-read never uses inference")),
            Default::default(),
        )
        .unwrap();
        let read: Value = serde_json::from_str(
            &restored
                .read(&serde_json::json!({"cid":cid,"max_bytes":128}))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(read["complete"], false);
        assert_eq!(read["next_offset"], 128);
        assert!(read["text"]
            .as_str()
            .unwrap()
            .contains("retained original source"));
    }

    #[test]
    fn later_turns_restore_rich_tool_history_before_appending_the_new_operator_task() {
        let h = harness(&[], Default::default());
        let history = serde_json::json!([
            {"role":"system","content":"old system"},
            {"role":"user","content":"first task"},
            {"type":"function_call","call_id":"call_1","name":"read_file","arguments":"{}"},
            {"type":"function_call_output","call_id":"call_1","output":"exact source"}
        ]);
        h.record_messages(history.as_array().unwrap()).unwrap();
        h.start_turn().unwrap();
        let current = serde_json::json!([
            {"role":"system","content":"current system"},
            {"role":"user","content":"first task"},
            {"role":"assistant","content":"lossy display transcript"},
            {"role":"user","content":"next task"}
        ]);
        let restored = h
            .initial_messages(current.as_array().unwrap().clone())
            .unwrap();
        assert_eq!(restored[0], current[0]);
        assert_eq!(&restored[1..4], &history.as_array().unwrap()[1..]);
        assert_eq!(restored.last().unwrap(), &current[3]);
        let (_, input) = crate::responses_wire::build_responses_input(&restored);
        assert_eq!(input[1], history[2]);
        assert_eq!(input[2], history[3]);
    }

    #[test]
    fn offloaded_tool_source_survives_restart_without_a_live_spill_store() {
        let dir = tempfile::tempdir().unwrap();
        let h = SmartHarness::new(
            Session::open(dir.path(), crate::test_guard::unbudgeted_session_config()).unwrap(),
            Arc::new(|_| panic!("no inference")),
            Default::default(),
        )
        .unwrap();
        let batch = h.fixture_tool_batch("run_command", serde_json::json!({"command":"fixture"}));
        let invocation = batch.start(0, None).unwrap();
        let store = super::super::content_spill::SessionSpillStore::new([1; 16]);
        let full = "retained full command output\n".repeat(1000);
        let (handle, _) = super::super::content_spill::store_redacted_full(
            &full,
            Some("run_command".into()),
            &store,
        );
        let display = format!(
            "head ... tail\n{}\nerror: command exited 7",
            super::super::content_spill::tool_output_retrieval_hint(&handle.unwrap())
        );
        invocation.observe(&display, None, Some(&store)).unwrap();
        let rendered = tool_result(
            "run_command",
            display,
            false,
            Some(&store),
            None,
            Some(&invocation),
        )
        .unwrap();
        push_tool_return(
            &mut Vec::new(),
            serde_json::json!({"role":"tool","tool_call_id":"fixture_call","content":rendered}),
            Some(&invocation),
        )
        .unwrap();
        drop(invocation);
        drop(batch);
        let payload: Value = serde_json::from_str(&rendered).expect("durable first-slice envelope");
        assert!(payload["display"].as_str().unwrap().contains("exited 7"));
        assert!(!rendered.contains("spill:"));
        let source = payload["sources"][0]["source_cid"].clone();
        assert_eq!(payload["sources"][0]["slice"]["complete"], false);
        let head = h.head().unwrap();
        drop(h);
        let restored = Session::restore(dir.path(), head, "local-session").unwrap();
        let restored = SmartHarness::new(
            restored,
            Arc::new(|_| panic!("no inference")),
            Default::default(),
        )
        .unwrap();
        let tail: Value = serde_json::from_str(
            &restored
                .read(&serde_json::json!({"cid":source,"offset":full.len()-20,"max_bytes":20}))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(tail["complete"], true);
        assert_eq!(tail["text"], &full[full.len() - 20..]);
    }

    #[tokio::test]
    async fn navigation_retains_generated_companions_of_selected_source_calls() {
        let dir = tempfile::tempdir().unwrap();
        let h = SmartHarness::new(
            Session::open(dir.path(), crate::test_guard::unbudgeted_session_config()).unwrap(),
            Arc::new(|prompt| {
                let catalog: Value = serde_json::from_str(prompt.lines().last().unwrap()).unwrap();
                let cards = catalog["candidates"].as_array().unwrap();
                assert_eq!(
                    cards
                        .iter()
                        .filter(|card| card["role"] == "assistant")
                        .count(),
                    2
                );
                assert_eq!(
                    cards.iter().filter(|card| card["role"] == "tool").count(),
                    1,
                    "the older generated preview is not relevance evidence"
                );
                assert!(
                    catalog["host_pinned"].as_array().unwrap().is_empty(),
                    "the older generated result must not be a required host pin"
                );
                let selected = cards
                    .iter()
                    .filter(|card| card["required"] == true || card["role"] == "assistant")
                    .map(|card| card["cid"].clone())
                    .collect::<Vec<_>>();
                Box::pin(async move { Ok((serde_json::to_string(&selected).unwrap(), None)) })
            }),
            Default::default(),
        )
        .unwrap();
        let full = "retained old tool output\n".repeat(300);
        let mut messages =
            vec![serde_json::json!({"role":"user","content":"older context ".repeat(400)})];
        let mut old_delivery = Value::Null;
        let mut source = Value::Null;
        for (id, output) in [("older", full.as_str()), ("current", "current tool output")] {
            h.request(&serde_json::json!({"messages":messages}), "openai")
                .unwrap();
            let args = serde_json::json!({"path":format!("{id}.rs")});
            let assistant = serde_json::json!({"role":"assistant","content":"","tool_calls":[{
                "id":id,"type":"function","function":{"name":"read_file","arguments":args}
            }]});
            h.observe(
                &serde_json::to_vec(&serde_json::json!({"choices":[{"message":assistant}]}))
                    .unwrap(),
            )
            .unwrap();
            messages.push(assistant);
            let batch = h
                .tool_batch(
                    &[crate::agentic::tools::ValidatedCall {
                        call_id: id.into(),
                        name: "read_file".into(),
                        args,
                    }],
                    &messages,
                )
                .unwrap();
            let invocation = batch.start(0, None).unwrap();
            invocation.observe(output, None, None).unwrap();
            let rendered = invocation.model_text().unwrap();
            let delivery = serde_json::json!({"role":"tool","tool_call_id":id,"content":rendered});
            if id == "older" {
                let envelope: Value = serde_json::from_str(&rendered).unwrap();
                source = envelope["sources"][0]["source_cid"].clone();
                old_delivery = delivery.clone();
            }
            push_tool_return(&mut messages, delivery, Some(&invocation)).unwrap();
        }
        messages.push(serde_json::json!({"role":"user","content":"current operator request"}));
        // The kept exchange needs ~3.7 KB (the older generated result alone is
        // 3046 B); 3600 refuses on protected inputs. Below the ~9 KB full history,
        // the older user turn must be elided, so the budget is doing work.
        const PROJECTION_BUDGET: usize = 4200;
        let projected = h.project(&messages, PROJECTION_BUDGET).await.unwrap();
        assert!(
            projected.contains(&old_delivery),
            "selected call keeps its exact generated protocol companion"
        );
        assert_eq!(projected.last(), messages.last());
        assert!(serde_json::to_vec(&projected).unwrap().len() <= PROJECTION_BUDGET);
        let head = h.head().unwrap();
        drop(h);
        let restored = Session::restore(dir.path(), head, "local-session").unwrap();
        assert!(restored
            .restored_messages()
            .unwrap()
            .contains(&old_delivery));
        let restored = SmartHarness::new(
            restored,
            Arc::new(|_| panic!("retrieval requires no inference")),
            Default::default(),
        )
        .unwrap();
        let read: Value = serde_json::from_str(
            &restored
                .read(&serde_json::json!({"cid":source,"max_bytes":128}))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(read["text"], &full[..128]);
        assert_eq!(read["complete"], false);
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 23:42 EST | Date: 2026-12-27
