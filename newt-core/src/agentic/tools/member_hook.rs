//! Host restrictions for a single submitted member brief.
use serde_json::Value;

/// A host can decline one call or ask the executor for less work.
/// The original tool, existing limits and grant stay in force.
/// Zero caps and caps for a different tool cancel the call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemberToolAction {
    /// Continue through the normal dispatch checks.
    Proceed,
    /// Return a cancellation result for this call and continue the turn.
    Cancel,
    /// Lower the maximum number of `grep` matches.
    LimitGrepResults(usize),
    /// Lower the line limit of one `read_file` page.
    LimitReadLines(usize),
}

/// A trusted embedded host can narrow each validated call within one brief.
/// These methods run on the turn thread and should return immediately.
pub trait MemberToolHook: Send + Sync + 'static {
    /// Inspect the original request without receiving a mutable tool or grant.
    fn before_call(&self, _name: &str, _args: &Value) -> MemberToolAction {
        MemberToolAction::Proceed
    }

    /// Return true to withhold the completed text from the model.
    /// This does not undo an action or hide streamed bytes from the operator.
    fn redact_result(&self, _name: &str, _args: &Value, _result: &str) -> bool {
        false
    }
}

tokio::task_local! {
    pub(in crate::agentic) static HOOK: Option<Box<dyn MemberToolHook>>;
}

impl MemberToolAction {
    fn apply(self, name: &str, args: &mut Value) -> bool {
        let (field, cap) = match self {
            Self::Proceed => return true,
            Self::Cancel => return false,
            Self::LimitReadLines(n) if name == "read_file" => ("limit", n),
            Self::LimitGrepResults(n) if name == "grep" => ("max_results", n),
            _ => return false,
        };
        if cap == 0 || !args.is_object() {
            return false;
        }
        let Ok(limit) = super::arg_usize(args, field) else {
            return false;
        };
        let requested = if name == "read_file" {
            super::output_budget::read_limit(limit)
        } else {
            limit.unwrap_or(super::grep_tool::DEFAULT_MAX_RESULTS)
        };
        if cap < requested {
            args[field] = cap.into();
        }
        requested != 0
    }
}

/// Keep the executor's success classification even for tools with no typed outcome.
pub(in crate::agentic) fn redact_result(name: &str, args: &Value, result: String) -> String {
    let redact = HOOK
        .try_with(|hook| {
            hook.as_ref()
                .is_some_and(|h| h.redact_result(name, args, &result))
        })
        .unwrap_or(false);
    if !redact {
        result
    } else if super::tool_result_ok(&result) {
        "[result redacted]".into()
    } else {
        "error: [result redacted]".into()
    }
}

impl crate::agentic::RepeatCallGuard {
    /// All four provider loops enter here after validating the whole batch.
    /// Check the live brief before reading cached bytes or serving a budget report.
    /// A refusal is one ordinary tool reply. Other calls in the batch still run.
    pub(in crate::agentic) fn before_dispatch(
        &mut self,
        name: &str,
        args: &mut Value,
        exposure: &super::ExposureSettings,
        scope: crate::agentic::ReadScope<'_>,
    ) -> Result<Option<String>, String> {
        if exposure.member_grant.is_some() {
            if !exposure.operator_visible(name) {
                return Err(super::exposure::Promotion::OperatorHidden
                    .message(name)
                    .expect("hidden tools return a refusal"));
            }
            let action = HOOK
                .try_with(|hook| hook.as_ref().map(|h| h.before_call(name, args)))
                .ok()
                .flatten();
            if action.is_some_and(|decision| !decision.apply(name, args)) {
                return Err("Tool call cancelled by the host.".into());
            }
        }
        if let Some(content) = self.cached_read(name, args, scope) {
            return Ok(Some(redact_result(name, args, content)));
        }
        if let Some(steer) = self.repeat_steer(name, args) {
            return Err(redact_result(name, args, steer));
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// #2955. A zero grep count is invalid. A zero read count means
    /// the normal page size. Neither cap can switch tools or repair input.
    #[test]
    fn caps_honor_each_tools_rules_for_zero_and_malformed_counts() {
        use MemberToolAction::{LimitGrepResults, LimitReadLines};
        let mut args = json!({"path":"data.txt","limit":0});
        assert!(LimitReadLines(2).apply("read_file", &mut args));
        assert_eq!(args["limit"], 2);
        assert!(!LimitReadLines(2).apply("grep", &mut args));
        assert!(!LimitGrepResults(2).apply("read_file", &mut args));
        for value in [json!(0), json!(-1), json!("invalid")] {
            let mut args = json!({"pattern":"sample", "max_results":value});
            assert!(!LimitGrepResults(2).apply("grep", &mut args));
            assert_eq!(args["max_results"], value);
        }
    }

    /// #2955. A larger host cap preserves the caller's smaller request
    /// verbatim. Missing, null and zero read limits use the pager default.
    #[test]
    fn both_caps_keep_the_existing_count_or_default_when_smaller() {
        for (name, key, cap) in [
            (
                "read_file",
                "limit",
                MemberToolAction::LimitReadLines as fn(usize) -> MemberToolAction,
            ),
            ("grep", "max_results", MemberToolAction::LimitGrepResults),
        ] {
            let mut args = json!({"path":"data.txt","offset":5});
            let old = args.clone();
            assert!(cap(usize::MAX).apply(name, &mut args));
            assert_eq!(args, old);
            for count in [json!(1), json!("1"), json!(1.0), Value::Null] {
                args[key] = count;
                let old = args.clone();
                assert!(cap(usize::MAX).apply(name, &mut args));
                assert_eq!(args, old);
            }
            for count in [
                Some(json!(4)),
                Some(json!(4.0)),
                Some(json!("4")),
                Some(Value::Null),
                None,
            ] {
                args = json!({"path":"data.txt","offset":5});
                if let Some(count) = count {
                    args[key] = count;
                }
                assert!(cap(2).apply(name, &mut args));
                assert_eq!(args[key], 2);
                assert_eq!(args["offset"], 5);
                assert_eq!(args["path"], "data.txt");
            }
            assert!(!cap(0).apply(name, &mut args));
            args[key] = "invalid".into();
            assert!(!cap(1).apply(name, &mut args));
        }
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 11:56 EST | Date: 2026-12-27
