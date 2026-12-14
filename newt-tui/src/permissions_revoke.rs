//! Taking approvals back from the running session (`/ocap audit`).
//!
//! Every place an approval widens the live session is one of the sets below.
//! The gate re-derives each turn's caveats and each prompt's pre-answer from
//! them, so [`PermissionPromptState::revoke`] narrows the very next request.
//! Both row kinds go through that one function.

use super::PermissionPromptState;
use newt_core::ocap_store::{CapabilityClass, Verdict};
use newt_policy::DenialKind;

#[cfg(any(test, feature = "rich-tui"))]
fn is_fs(kind: DenialKind) -> bool {
    matches!(kind, DenialKind::FsRead | DenialKind::FsWrite)
}

#[cfg(any(test, feature = "rich-tui"))]
/// Whether two grant targets name one thing: the approve file holds fs paths
/// normalized, a session grant holds the raw request target.
fn same_target(kind: DenialKind, a: &str, b: &str) -> bool {
    a == b
        || (is_fs(kind)
            && matches!(
                (
                    newt_core::ocap_store::normalize_fs_path(a),
                    newt_core::ocap_store::normalize_fs_path(b)
                ),
                (Ok(a), Ok(b)) if a == b
            ))
}

#[cfg(any(test, feature = "rich-tui"))]
/// The recalled grants an `approve.toml` entry produces.
pub(crate) fn kinds_of(class: CapabilityClass, write: bool) -> &'static [DenialKind] {
    match class {
        CapabilityClass::Exec => &[DenialKind::Exec],
        CapabilityClass::Fs if write => &[DenialKind::FsRead, DenialKind::FsWrite],
        CapabilityClass::Fs => &[DenialKind::FsRead],
        CapabilityClass::Net => &[DenialKind::Net],
    }
}

impl PermissionPromptState {
    /// This session's allows, in a stable order.
    pub(crate) fn session_allows(&self) -> Vec<(DenialKind, String)> {
        self.session_grants.iter().cloned().collect()
    }

    /// The verified `approve.toml` entries in force: `(class, target, write)`.
    pub(crate) fn live_approvals(&self) -> Vec<(CapabilityClass, String, bool)> {
        let Some(a) = self.ocap_policy.files.get(&Verdict::Approve) else {
            return Vec::new();
        };
        let exec = a
            .exec
            .iter()
            .map(|e| (CapabilityClass::Exec, e.target.clone(), false));
        let fs =
            a.fs.iter()
                .map(|e| (CapabilityClass::Fs, e.path.clone(), e.write));
        let net = a
            .net
            .iter()
            .map(|e| (CapabilityClass::Net, e.host.clone(), false));
        exec.chain(fs).chain(net).collect()
    }

    /// How many grants saved with `/permissions save` are in force. The panel
    /// cannot list or remove them (they live in `session-grants.age`).
    pub(crate) fn saved_in_force(&self) -> usize {
        self.saved_grants
            .iter()
            .filter(|g| self.durable_grants.contains(g))
            .count()
    }

    #[cfg(any(test, feature = "rich-tui"))]
    /// Drop one "Session allow" row.
    pub(crate) fn revoke_session_allow(&mut self, kind: DenialKind, target: &str) {
        self.revoke(&[kind], target);
    }

    #[cfg(any(test, feature = "rich-tui"))]
    /// Drop one durable approval row. `in_force` says a verified live entry
    /// matched the row, and that entry goes; a row that grants nothing here
    /// (unsigned, invalid) has no live entry to drop.
    pub(crate) fn revoke_durable(
        &mut self,
        class: CapabilityClass,
        target: &str,
        write: bool,
        in_force: bool,
    ) {
        if in_force {
            if let Some(a) = self.ocap_policy.files.get_mut(&Verdict::Approve) {
                // One entry per row: a duplicate entry keeps granting.
                let fs_eq = |path: &str| same_target(DenialKind::FsRead, path, target);
                match class {
                    CapabilityClass::Exec => {
                        a.exec
                            .iter()
                            .position(|e| e.target == target)
                            .map(|i| a.exec.remove(i));
                    }
                    CapabilityClass::Fs => {
                        a.fs.iter()
                            .position(|e| fs_eq(&e.path) && e.write == write)
                            .map(|i| a.fs.remove(i));
                    }
                    CapabilityClass::Net => {
                        a.net
                            .iter()
                            .position(|e| e.host == target)
                            .map(|i| a.net.remove(i));
                    }
                }
            }
        }
        self.revoke(kinds_of(class, write), target);
    }

    #[cfg(any(test, feature = "rich-tui"))]
    /// Clear `target` from the session allows, the unspent once-grants and the
    /// recalled durable grants. A durable grant a remaining verified entry
    /// still produces stays: only what nothing grants any more is withdrawn.
    fn revoke(&mut self, kinds: &[DenialKind], target: &str) {
        let gone =
            |g: &(DenialKind, String)| kinds.contains(&g.0) && same_target(g.0, &g.1, target);
        self.session_grants.retain(|g| !gone(g));
        self.pending_once_grants.retain(|g| !gone(g));
        let still = newt_core::ocap_store::approved_grants(&self.ocap_policy);
        self.durable_grants
            .retain(|g| !gone(g) || still.contains(g));
    }

    #[cfg(any(test, feature = "rich-tui"))]
    /// What still lets a request for `(kind, target)` through without a
    /// prompt, by the gate's own predicates (`session_grant_covers`, the
    /// recalled `durable_grants`, the `approve.toml` pre-answer).
    pub(crate) fn still_covered_by(&self, kind: DenialKind, target: &str) -> Vec<&'static str> {
        let req = newt_policy::PermissionRequest {
            tool: "ocap_audit".into(),
            kind,
            target: target.into(),
            reason: String::new(),
            harness_bound: false,
        };
        let low = super::production_danger_table().classify(kind, target)
            != super::danger::DangerTier::High;
        let mut by = Vec::new();
        if super::session_grant_covers(&self.session_grants, &req) {
            by.push("a session allow");
        }
        if low
            && self
                .durable_grants
                .iter()
                .any(|(k, t)| *k == kind && same_target(kind, t, target))
        {
            by.push("a durable grant (an approve.toml entry still in force, or one saved with /permissions save)");
        }
        if low
            && newt_core::ocap_store::evaluate_request(&self.ocap_policy, kind, target)
                == Some(Verdict::Approve)
        {
            by.push("an approve.toml entry in force");
        }
        by
    }
}
