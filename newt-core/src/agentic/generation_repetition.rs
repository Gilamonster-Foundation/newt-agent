//! Bounded SSE text suffix detector; wire envelopes and tool arguments do not count.
pub(super) struct Watch {
    pending: Vec<u8>,
    text: Vec<u8>,
    finished: bool,
    repeats: usize,
}

impl Default for Watch {
    fn default() -> Self {
        Self {
            pending: Vec::new(),
            text: Vec::new(),
            finished: false,
            repeats: std::env::var("NEWT_GENERATION_REPEAT_LIMIT")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0),
        }
    }
}

impl Watch {
    pub(super) fn observe(&mut self, chunk: &[u8]) -> anyhow::Result<()> {
        if self.finished {
            return Ok(());
        }
        self.pending.extend_from_slice(chunk);
        while let Some(end) = self.pending.iter().position(|b| *b == b'\n') {
            let line: Vec<_> = self.pending.drain(..=end).collect();
            let Ok(line) = std::str::from_utf8(&line) else {
                continue;
            };
            let Some(data) = line.trim().strip_prefix("data:") else {
                continue;
            };
            if data.trim() == "[DONE]" {
                self.finished = true;
                return Ok(());
            }
            let Ok(value) = serde_json::from_str::<serde_json::Value>(data) else {
                continue;
            };
            let Some(choices) = value["choices"].as_array() else {
                continue;
            };
            for choice in choices {
                let delta = &choice["delta"];
                let automatic = self.repeats < 2;
                if choice["finish_reason"].as_str().is_some()
                    || (automatic
                        && delta["tool_calls"]
                            .as_array()
                            .is_some_and(|a| !a.is_empty()))
                {
                    self.finished = true;
                    return Ok(());
                }
                let fields: &[_] = if automatic {
                    &["content"]
                } else {
                    &["content", "reasoning_content", "reasoning"]
                };
                for &field in fields {
                    if let Some(text) = delta[field].as_str() {
                        let start = self.text.len().saturating_sub(2);
                        self.text.extend_from_slice(text.as_bytes());
                        // A quoted transcript can contain the same cycle. Abstain
                        // even after its opening fence leaves the rolling buffer.
                        if automatic && has_fence(&self.text[start..]) {
                            self.finished = true;
                            return Ok(());
                        }
                        if self.text.len() > 8192 {
                            self.text.drain(..self.text.len() - 8192);
                        }
                        if automatic && tool_loop(&self.text) {
                            anyhow::bail!(super::generation_bounds::Stopped::ToolNarration);
                        }
                        if self.repeats >= 2 && repeated(&self.text, self.repeats) {
                            anyhow::bail!("repeated generation");
                        }
                    }
                }
            }
        }
        // Huge tool-argument lines aren't repetition evidence. The deadline still
        // applies; never retain an unbounded second copy of the response.
        if self.pending.len() > 1024 * 1024 {
            self.pending.clear();
        }
        Ok(())
    }
}

fn has_fence(text: &[u8]) -> bool {
    text.windows(3).any(|s| matches!(s, b"```" | b"~~~"))
}

/// The default guard is deliberately narrower than the opt-in byte limit.
/// Eight identical blocks put the last 512 bytes entirely inside the cycle.
/// Require a standalone first-person promise naming a real tool there.
pub(crate) fn tool_loop(text: &[u8]) -> bool {
    if !repeated(text, 8) || has_fence(text) {
        return false;
    }
    let tail = String::from_utf8_lossy(&text[text.len() - 512..]);
    tail.lines().skip(1).any(|line| {
        [
            "Let me call ",
            "I'll call ",
            "I will call ",
            "I need to call ",
        ]
        .iter()
        .any(|prefix| {
            line.strip_prefix(prefix).is_some_and(|name| {
                super::tools::known_builtin_tool_name(
                    name.trim_end_matches([':', '.']).trim_matches('`'),
                )
            })
        })
    })
}

fn repeated(text: &[u8], repeats: usize) -> bool {
    (64..=256.min(text.len() / repeats)).any(|width| {
        let suffix = &text[text.len() - width..];
        (2..=repeats).all(|n| &text[text.len() - n * width..text.len() - (n - 1) * width] == suffix)
    })
}

#[cfg(test)]
pub(super) fn looping_prose() -> String {
    let cycle = "Let me call edit_file:\n\nI need to actually invoke the tool:\n\n\
                 I'll call edit_file:\n\nI need to stop this:\n\n";
    format!("The edit matched two locations.\n\n{}", cycle.repeat(16))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agentic::tools::disable_ocap_tests::EnvVar;

    fn repeated_frame() -> Vec<u8> {
        format!(
            "data: {}\n\n",
            serde_json::json!({"choices":[{"delta":{"content":"x".repeat(64)}}]})
        )
        .into_bytes()
    }

    /// #2824: legitimate repetitive output is allowed unless the operator opts in.
    #[test]
    fn repetition_is_disabled_without_operator_opt_in() {
        let _env = crate::process_env::lock();
        let _unset = EnvVar::unset("NEWT_GENERATION_REPEAT_LIMIT");
        let mut watch = Watch::default();
        for _ in 0..20 {
            watch
                .observe(&repeated_frame())
                .expect("heuristic must default off");
        }
    }

    #[test]
    fn explicit_repetition_threshold_retains_detection() {
        let _env = crate::process_env::lock();
        let _limit = EnvVar::set("NEWT_GENERATION_REPEAT_LIMIT", "3");
        let mut watch = Watch::default();
        watch.observe(&repeated_frame()).unwrap();
        watch.observe(&repeated_frame()).unwrap();
        assert!(watch.observe(&repeated_frame()).is_err());
    }

    #[test]
    fn tool_narration_stops_mid_stream_without_enabling_general_repetition() {
        let _env = crate::process_env::lock();
        let _unset = EnvVar::unset("NEWT_GENERATION_REPEAT_LIMIT");
        for field in ["content", "reasoning", "reasoning_content", "tool_calls"] {
            let mut watch = Watch::default();
            let mut stopped = false;
            let text = looping_prose();
            for part in text.as_bytes().chunks(13) {
                let value = std::str::from_utf8(part).unwrap();
                let delta = if field == "tool_calls" {
                    serde_json::json!({"tool_calls":[{"function":{"arguments":value}}]})
                } else {
                    serde_json::json!({field:value})
                };
                let frame = format!("data: {{\"choices\":[{{\"delta\":{delta}}}]}}\n\n");
                if frame
                    .as_bytes()
                    .chunks(7)
                    .any(|bytes| watch.observe(bytes).is_err())
                {
                    stopped = true;
                    break;
                }
            }
            assert_eq!(stopped, field == "content", "{field}");
        }
    }

    #[test]
    fn tool_narration_ignores_fenced_examples_and_real_tool_batches() {
        let _env = crate::process_env::lock();
        let _unset = EnvVar::unset("NEWT_GENERATION_REPEAT_LIMIT");
        let text = looping_prose();
        for start in [
            serde_json::json!({"content": "Here is an example.\n```text\n"}),
            serde_json::json!({"tool_calls": [{"index":0,"function":{"name":"write_file"}}]}),
        ] {
            let mut watch = Watch::default();
            for delta in [start, serde_json::json!({"content": text})] {
                let frame = format!("data: {{\"choices\":[{{\"delta\":{delta}}}]}}\n\n");
                watch.observe(frame.as_bytes()).unwrap();
            }
        }
    }

    #[test]
    fn tool_narration_is_not_replayed_to_a_resumed_model() {
        use crate::MemMessage;
        let old = looping_prose();
        let messages = vec![
            MemMessage::user(&old),
            MemMessage::assistant("A genuine answer."),
            MemMessage::assistant(&old),
            MemMessage::user("continue"),
        ];
        let replay = crate::agentic::observed_report::replay_messages(&messages);
        assert_eq!(replay.len(), 3);
        assert_eq!(replay[0].content, old);
        assert_eq!(replay[1].content, "A genuine answer.");
        assert_eq!(replay[2].content, "continue");
        assert_eq!(messages[2].content, old);
    }
}
