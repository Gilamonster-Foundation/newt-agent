//! A read-only projection of the scheduled ledger. The presenter has no
//! handle for setting steps, advancing work or running verification.
use super::{plain_cells, Entry, Item};
use newt_core::{SessionStepLedger, StepStatus};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

pub(crate) struct Reader {
    ledger: Arc<SessionStepLedger>,
    checks: newt_core::agentic::roster::CheckReader,
    drafting: Option<Arc<AtomicBool>>,
}

impl Reader {
    pub(crate) fn with_checks(mut self, checks: newt_core::agentic::roster::CheckReader) -> Self {
        self.checks = checks;
        self
    }

    pub(crate) fn watch(mut self, mode: &crate::PlanModeState) -> Self {
        self.drafting = Some(mode.drafting.clone());
        self
    }
}

impl std::fmt::Debug for Reader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PlanReader")
    }
}

pub(crate) fn reader(ledger: Arc<SessionStepLedger>) -> Reader {
    Reader {
        ledger,
        checks: Default::default(),
        drafting: None,
    }
}

#[derive(Default)]
pub(super) struct Plan {
    pub(super) read: Option<Reader>,
    pub(super) rows: Vec<String>,
    pub(super) progress: Option<String>,
    // A declined or cancelled proposal stays out of the progress panel.
    // A new mount is independent, even when the labels are identical.
    pub(super) pending: Option<u64>,
    pending_check: Option<String>,
    previous: Option<(u64, Vec<StepStatus>, bool)>,
    // Only sanitized display rows cross from the live panel to the presenter.
    pub(super) finished: Vec<(String, Vec<String>)>,
}

impl Plan {
    /// Return true when focus must leave the progress panel. The
    /// display identity changes even if every new step has the same text.
    pub(super) fn measure(&mut self, items: &mut Vec<Entry>) -> bool {
        let Some(read) = &self.read else { return false };
        let (mount, steps) = read.ledger.display_plan();
        self.pending = self.pending.filter(|&id| id == mount);
        let replaced = self.previous.as_ref().is_none_or(|p| p.0 != mount);
        // The model can publish steps well before it finishes its prose.
        // A previously approved plan can still report progress meanwhile.
        if replaced
            && !steps.is_empty()
            && read
                .drafting
                .as_ref()
                .is_some_and(|v| v.load(Ordering::Acquire))
        {
            self.pending = Some(mount);
        }
        let pending = self.pending.is_some();
        let next = (mount, steps.iter().map(|s| s.1).collect(), pending);
        // A check starting or ending cannot republish a completed checklist.
        let command = if steps.iter().any(|(_, status)| *status != StepStatus::Done) {
            read.checks.current()
        } else {
            None
        };
        if self.previous.as_ref() == Some(&next) && self.pending_check == command {
            return false;
        }
        self.pending_check = command;
        self.rows.clear();
        items.clear();
        let count = steps.len();
        let mut done = 0;
        let mut active = String::new();
        for (description, status) in &steps {
            let safe = newt_core::redact_secrets(description);
            let label: String = plain_cells(safe.as_bytes())
                .into_iter()
                .map(|(c, _)| if c.is_control() { ' ' } else { c })
                .collect();
            let mark = match status {
                StepStatus::Active => {
                    active = format!("  {label}");
                    ">"
                }
                StepStatus::Done => {
                    done += 1;
                    "x"
                }
                StepStatus::Todo => " ",
            };
            self.rows.push(format!(" [{mark}] {label}"));
        }
        let complete = !pending && count > 0 && count == done;
        if complete {
            self.finished.push((
                format!("Completed plan ({done}/{count})"),
                std::mem::take(&mut self.rows),
            ));
        } else if let Some(command) = &self.pending_check {
            self.rows.insert(0, format!(" Pending check · {command}"));
        }
        self.progress =
            (count > 0 && !complete && !pending).then(|| format!("{done} of {count} steps done"));
        if self.progress.is_some() {
            let label = format!("Plan {done}/{count} done{active}");
            let item = Item::new(&format!("plan-{mount}"), &label, "")
                .active(true)
                .detail("steps", self.rows.len());
            items.push(Entry::Activity(item));
        }
        self.previous = Some(next);
        replaced || pending || complete
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 14:08 EST | Date: 2026-12-28
