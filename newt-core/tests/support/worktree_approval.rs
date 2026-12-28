//! Shared single-use destination approval for the unit and native Git fixtures.
use newt_policy::{
    caveats::Caveats, widen_caveats, DenialKind, HumanQuestionOutcome, PermissionDecision,
    PermissionGate, PermissionRequest,
};

#[derive(Default)]
pub(super) struct AllowOnce(
    pub(super) Vec<PermissionRequest>,
    pub(super) Vec<(DenialKind, String)>,
    pub(super) std::collections::BTreeSet<(DenialKind, String)>,
    bool,
);
impl PermissionGate for AllowOnce {
    fn ask_dependency_fetch(
        &mut self,
        _prepared: &newt_policy::caveats::Caveats,
        _request: &newt_policy::permissions::PermissionRequest,
    ) -> newt_policy::permissions::PermissionDecision {
        newt_policy::permissions::PermissionDecision::Deny
    }
    fn ask(&mut self, _: &[PermissionRequest]) -> PermissionDecision {
        panic!("approval must preserve the caller baseline")
    }
    fn ask_with_caveats(
        &mut self,
        base: &Caveats,
        requests: &[PermissionRequest],
    ) -> PermissionDecision {
        if self.3
            && requests
                .iter()
                .any(|r| !self.2.contains(&(r.kind, r.target.clone())))
        {
            return PermissionDecision::Deny;
        }
        self.3 = true;
        self.0.extend_from_slice(requests);
        let grants: Vec<_> = requests
            .iter()
            .map(|r| (r.kind, r.target.clone()))
            .collect();
        self.2.extend(grants.iter().cloned());
        PermissionDecision::Allow(widen_caveats(base, &grants))
    }
    fn consume_pending_once(&mut self, kind: DenialKind, target: &str) {
        self.1.push((kind, target.into()));
        self.2.remove(&(kind, target.into()));
    }
    fn ask_question(&mut self, _: &str) -> HumanQuestionOutcome {
        HumanQuestionOutcome::Unavailable
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 15:50 EST | Date: 2026-12-27
