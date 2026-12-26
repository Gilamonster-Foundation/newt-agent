/// Evidence behind a statement in Lookout. The renderer accepts this
/// classification directly. No worker-supplied string selects a badge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provenance {
    WorkerReport,
    HarnessRecord,
    ObjectiveCheck,
}

impl Provenance {
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::WorkerReport => "Worker report",
            Self::HarnessRecord => "Harness record",
            Self::ObjectiveCheck => "Verified objective",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #2611 I2. The badge has no input for a worker's claim or outcome.
    /// Only an independent objective check can produce the verified label.
    #[test]
    fn a_worker_report_cannot_verify_itself() {
        assert_eq!(Provenance::WorkerReport.label(), "Worker report");
        assert_eq!(Provenance::HarnessRecord.label(), "Harness record");
        assert_eq!(Provenance::ObjectiveCheck.label(), "Verified objective");
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 21:50 EST | Date: 2026-12-25
