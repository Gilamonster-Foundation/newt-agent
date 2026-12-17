//! State owned by one interactive turn while a failed request moves between wires.
use super::*;
use serde_json::{json, Value};

#[derive(Default)]
pub struct FailedRound {
    pub(super) saved: Option<Box<RoundState>>,
}

impl FailedRound {
    /// Only a failed primary generation can leave a resumable round.
    pub fn can_resume(&self) -> bool {
        self.saved.is_some()
    }
}

pub(super) struct RoundState {
    pub messages: Vec<Value>,
    pub base_system: Option<String>,
    pub claim_baseline: (Option<std::path::PathBuf>, Option<String>),
    pub round: usize,
    pub output_recovery: output_limit_recovery::Recovery,
    pub turn_started: std::time::Instant,
    pub current_tool_round_limit: usize,
    pub accumulated_usage: Option<crate::TokenUsage>,
    pub hallucination_count: u32,
    pub repeat_calls: RepeatCallGuard,
    pub verification: self_verify::VerificationLedger,
    pub workflow_runtime: WorkflowRuntimeState,
    pub capability_evidence: capability_check::Evidence,
    pub observed_paths: claim_check::ObservedPaths,
    pub read_history: tools::ReadHistory,
    pub pending_rerun: Option<tools::PendingRerun>,
    pub plan_at_turn_start: scheduled::PlanSnapshot,
}

/// Project completed calls and their results onto the new provider's wire.
/// Provider-private reasoning and opaque provider response IDs stay behind.
pub(super) fn project(
    mut history: Vec<Value>,
    old_system: Option<&str>,
    new_system: Option<&str>,
    kind: crate::BackendKind,
    responses: bool,
) -> Vec<Value> {
    use std::collections::VecDeque;
    if let (Some(first), Some(old), Some(new)) = (history.first_mut(), old_system, new_system) {
        if first["role"] == "system" {
            if let Some(rest) = first["content"].as_str().and_then(|s| s.strip_prefix(old)) {
                first["content"] = json!(format!("{new}{rest}"));
            }
        }
    }
    let mut out = Vec::new();
    let mut calls = Vec::new();
    let mut pending = VecDeque::new();
    let mut sequence = 0usize;
    for mut item in history {
        match item["type"].as_str() {
            Some("reasoning") => continue,
            Some("function_call") => {
                calls.push(json!({"id": item["call_id"], "type":"function",
                    "function":{"name":item["name"], "arguments":item["arguments"]}}));
                continue;
            }
            _ => {}
        }
        if !calls.is_empty() {
            out.push(
                json!({"role":"assistant","content":"","tool_calls": std::mem::take(&mut calls)}),
            );
        }
        if item["type"] == "function_call_output" {
            item = json!({"role":"tool","tool_call_id":item["call_id"],"content":item["output"]});
        }
        if item["role"] == "assistant" {
            let visible =
                crate::reasoning::split_reasoning(item["content"].as_str().unwrap_or_default()).0;
            let mut assistant = json!({"role":"assistant","content":visible});
            if let Some(calls) = item.get_mut("tool_calls") {
                assistant["tool_calls"] = calls.take();
            }
            item = assistant;
        }
        out.push(item);
    }
    let ids: std::collections::HashSet<String> = out
        .iter()
        .filter_map(|m| m["tool_calls"].as_array())
        .flatten()
        .filter_map(|call| call["id"].as_str().map(str::to_owned))
        .collect();
    let mut wire = Vec::new();
    for mut item in out {
        if responses
            && item["tool_calls"].is_array()
            && item["content"].as_str().is_some_and(|s| !s.is_empty())
        {
            wire.push(json!({"role":"assistant","content":item["content"]}));
        }
        if let Some(batch) = item["tool_calls"].as_array_mut() {
            for call in batch.iter_mut() {
                let tool = agent_harness::render::tool_use_block(call);
                let id = tool["id"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| loop {
                        sequence += 1;
                        let id = format!("call_{sequence}");
                        if !ids.contains(&id) {
                            break id;
                        }
                    });
                let name = &tool["name"];
                let input = &tool["input"];
                let args = if kind == crate::BackendKind::Ollama {
                    input.clone()
                } else {
                    json!(input.to_string())
                };
                *call =
                    json!({"id":id,"type":"function","function":{"name":name,"arguments":args}});
                if responses {
                    wire.push(
                        json!({"type":"function_call","call_id":id,"name":name,"arguments":args}),
                    );
                }
                pending.push_back((id, name.clone()));
            }
            if responses {
                continue;
            }
        } else if item["role"] == "tool" {
            let pair = if let Some(id) = item["tool_call_id"].as_str() {
                pending
                    .iter()
                    .position(|(other, _)| other == id)
                    .and_then(|i| pending.remove(i))
            } else {
                pending.pop_front()
            };
            if let Some((id, name)) = pair {
                item["tool_call_id"] = json!(id);
                if kind == crate::BackendKind::Ollama {
                    item["tool_name"] = name;
                }
            }
            if responses {
                item = json!({"type":"function_call_output","call_id":item["tool_call_id"],"output":item["content"]});
            }
        }
        wire.push(item);
    }
    wire
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_preserves_completed_calls_across_wires() {
        let history = vec![
            json!({"role":"system","content":"primary\n\nextra"}),
            json!({"role":"user","content":"work"}),
            json!({"role":"assistant","thinking":"private","content":"<think>private</think>checking","tool_calls":[
                {"function":{"name":"lookup","arguments":{"query":"one"}}},
                {"name":"lookup","input":{"query":"two"}}]}),
            json!({"role":"tool","content":"first"}),
            json!({"role":"tool","content":"second"}),
        ];
        let api = project(
            history,
            Some("primary"),
            Some("secondary"),
            crate::BackendKind::Openai,
            true,
        );
        assert_eq!(api[0]["content"], "secondary\n\nextra");
        assert_eq!(api[2], json!({"role":"assistant","content":"checking"}));
        assert_eq!(api[3]["call_id"], api[5]["call_id"]);
        assert_eq!(api[4]["call_id"], api[6]["call_id"]);
        assert_ne!(api[3]["call_id"], api[4]["call_id"]);
        assert_eq!(api[5]["output"], "first");
        assert!(!format!("{api:?}").contains("private"));
        let chat = project(api, None, None, crate::BackendKind::Ollama, false);
        assert_eq!(
            chat[3]["tool_calls"][1]["function"]["arguments"]["query"],
            "two"
        );
        assert_eq!(chat[4]["tool_name"], "lookup");
        assert_eq!(chat[5]["content"], "second");
    }
}
