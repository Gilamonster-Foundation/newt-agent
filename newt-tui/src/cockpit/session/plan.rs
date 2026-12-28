//! A read-only projection of the scheduled ledger. The presenter has no
//! handle for setting steps, advancing work or running verification.
use super::{plain_cells, Entry, Item};
use newt_core::{SessionStepLedger, StepStatus};
use std::sync::Arc;

pub(crate) struct Reader(
    Arc<SessionStepLedger>,
    newt_core::agentic::roster::CheckReader,
);

impl Reader {
    pub(crate) fn with_checks(mut self, checks: newt_core::agentic::roster::CheckReader) -> Self {
        self.1 = checks;
        self
    }
}

impl std::fmt::Debug for Reader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PlanReader")
    }
}

pub(crate) fn reader(ledger: Arc<SessionStepLedger>) -> Reader {
    Reader(ledger, Default::default())
}

#[derive(Default)]
pub(super) struct Plan {
    pub(super) read: Option<Reader>,
    pub(super) rows: Vec<String>,
    pub(super) progress: Option<String>,
    previous: Option<(u64, Vec<StepStatus>)>,
    pending: Option<String>,
    dismissed: bool,
    complete: bool,
}

impl Plan {
    /// Return true when the focused instance has been replaced. The
    /// display identity changes even if every new step has the same text.
    pub(super) fn measure(&mut self, items: &mut Vec<Entry>) -> bool {
        let Some(read) = &self.read else { return false };
        let (mount, steps) = read.0.display_plan();
        let next = (mount, steps.iter().map(|s| s.1).collect());
        let pending = read.1.current();
        if self.previous.as_ref() == Some(&next) && pending == self.pending {
            return false;
        }
        self.pending = pending;
        let replaced = self.previous.as_ref().is_some_and(|p| p.0 != mount);
        if replaced {
            self.dismissed = false;
        }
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
        if let Some(command) = &self.pending {
            self.rows.insert(0, format!(" Pending check · {command}"));
        }
        self.complete = count > 0 && count == done;
        if !self.complete {
            self.dismissed = false;
        }
        self.progress =
            (count > 0 && !self.dismissed).then(|| format!("{done} of {count} steps done"));
        if self.progress.is_some() {
            let label = format!("Plan {done}/{count} done{active}");
            let item = Item::new(&format!("plan-{mount}"), &label, "")
                .active(!self.complete)
                .detail("steps", self.rows.len());
            items.push(Entry::Activity(item));
        }
        self.previous = Some(next);
        replaced
    }

    pub(super) fn dismiss(&mut self, items: &mut Vec<Entry>) -> bool {
        if self.complete {
            self.dismissed = true;
            self.progress = None;
            items.clear();
        }
        self.complete
    }
}
