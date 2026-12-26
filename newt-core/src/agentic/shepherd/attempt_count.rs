//! Count a member's model dispatches from its existing attempt journal.
//! A sent attempt and its later observation have the same content id.

use crate::attempts::AttemptRecord;
use crate::event_journal::{verify_chain, JournalLine};
use content_addressable::ContentAddressable as _;
use serde_json::Value;
use std::collections::BTreeSet;

/// Missing or inconsistent evidence never returns an unused allowance.
pub(super) fn verified(trace: &str) -> Option<u32> {
    let mut lines = Vec::<JournalLine<AttemptRecord>>::new();
    let mut receipt = None;
    for raw in trace.lines().filter(|s| !s.trim().is_empty()) {
        let line = serde_json::from_str::<Value>(raw).ok()?;
        match line["kind"].as_str() {
            Some("attempt") if receipt.is_none() => {
                lines.push(serde_json::from_value(line).ok()?);
            }
            Some("solve_result") if receipt.is_none() => receipt = Some(line),
            Some("attempt" | "solve_result") => return None,
            _ => {}
        }
    }
    let receipt = receipt?;
    let used = u32::try_from(receipt["usage"]["attempts"].as_u64()?).ok()?;
    let head = receipt["usage"].get("ledger_head");
    if lines.is_empty() {
        return (used == 0 && head.is_none()).then_some(0);
    }
    if !verify_chain(&lines, Some(head?.as_str()?)).is_empty() {
        return None;
    }
    let mut attempts = BTreeSet::new();
    for line in lines {
        let record = line.node.payload;
        if record.key.content_id().ok()? != record.id {
            return None;
        }
        attempts.insert(record.id);
    }
    (attempts.len() == used as usize).then_some(used)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::attempts::{AttemptLedger, AttemptState};
    use serde_json::json;

    /// #749. Retrying the same bytes spends another call. Settling a
    /// request does not. The host needs the original complete journal.
    #[test]
    fn charge_dispatches_once_and_require_the_reported_head() {
        let mut ledger = AttemptLedger::default();
        let mut lines = Vec::new();
        for _ in 0..2 {
            let key = ledger.dispatch("turn", "coder", b"request");
            for state in [AttemptState::Failed, AttemptState::Ok] {
                let record = AttemptRecord::new(&key, "model", "backend", None, state).unwrap();
                let line = ledger.observe(record).unwrap();
                let mut event = serde_json::to_value(&line).unwrap();
                event["kind"] = json!("attempt");
                lines.push(event.to_string());
            }
        }
        let receipt = |count, head: &str| {
            json!({
                "kind": "solve_result", "usage": {"attempts":count, "ledger_head":head}
            })
            .to_string()
        };
        let head = ledger.head().unwrap().to_string();
        let report = receipt(2, &head);
        let trace = |lines: &[String], report: &str| format!("{}\n{report}", lines.join("\n"));
        assert_eq!(verified(&trace(&lines, &report)), Some(2));
        assert_eq!(verified(&trace(&lines, &receipt(1, &head))), None);
        assert_eq!(verified(&trace(&lines, &receipt(2, "wrong"))), None);
        assert_eq!(verified(&trace(&lines[..3], &report)), None);
        assert_eq!(verified(&trace(&lines[1..], &report)), None);
        assert_eq!(verified(&lines.join("\n")), None);
        assert_eq!(verified(&format!("{report}\n{report}")), None);
    }

    #[test]
    fn a_missing_report_is_different_from_zero_calls() {
        assert_eq!(verified(""), None);
        assert_eq!(verified(r#"{"kind":"solve_result"}"#), None);
        assert_eq!(
            verified(r#"{"kind":"solve_result","usage":{"attempts":0}}"#),
            Some(0)
        );
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 19:04 EST | Date: 2026-12-25
