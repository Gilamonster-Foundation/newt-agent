//! Taking approvals back from the running session (`/ocap audit`).
//!
//! Every place an approval widens the live session is one of the sets below.
//! The gate re-derives each turn's caveats and each prompt's pre-answer from
//! them, so [`PermissionPromptState::revoke`] narrows the very next request.
//! Both row kinds go through that one function.

use super::PermissionPromptState;
use newt_core::ocap_store::{CapabilityClass, Verdict};
use newt_policy::DenialKind;

/// A verified `approve.toml` entry in force: `(class, target, write, sig)`.
pub(crate) type LiveApproval = (CapabilityClass, String, bool, Option<String>);

fn is_fs(kind: DenialKind) -> bool {
    matches!(kind, DenialKind::FsRead | DenialKind::FsWrite)
}

/// Whether two grant targets name one thing: the approve file holds fs paths
/// normalized, a session grant holds the raw request target.
pub(crate) fn same_target(kind: DenialKind, a: &str, b: &str) -> bool {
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

/// The spelling the approve store keeps a target in: fs paths normalized, as
/// `persist_approve` writes them. The gate's durable pre-answers match on it.
pub(super) fn canonical_target(kind: DenialKind, target: &str) -> String {
    if is_fs(kind) {
        if let Ok(path) = newt_core::ocap_store::normalize_fs_path(target) {
            return path;
        }
    }
    target.to_owned()
}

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

    /// The verified `approve.toml` entries in force: `(class, target, write,
    /// sig)`. The signature tells a verified entry from an unsigned or
    /// stale-key twin of it that the file also holds.
    pub(crate) fn live_approvals(&self) -> Vec<LiveApproval> {
        let Some(a) = self.ocap_policy.files.get(&Verdict::Approve) else {
            return Vec::new();
        };
        let exec = a.exec.iter().map(|e| {
            (
                CapabilityClass::Exec,
                e.target.clone(),
                false,
                e.sig.clone(),
            )
        });
        let fs =
            a.fs.iter()
                .map(|e| (CapabilityClass::Fs, e.path.clone(), e.write, e.sig.clone()));
        let net = a
            .net
            .iter()
            .map(|e| (CapabilityClass::Net, e.host.clone(), false, e.sig.clone()));
        exec.chain(fs).chain(net).collect()
    }

    /// Adopt a policy the gate reloaded from `config`. The reload only ever
    /// extends `durable_grants`, so the verified approve entries the session
    /// already holds are carried into the new policy: whatever the file no
    /// longer holds stays listed (and removable) for as long as it is in force.
    /// This grants nothing `durable_grants` does not already hold.
    pub(crate) fn adopt_reloaded_policy(
        &mut self,
        mut policy: newt_core::ocap_store::PolicySet,
        config: &std::path::Path,
    ) {
        let mut carried = Vec::new();
        if let Some(old) = self.ocap_policy.files.get(&Verdict::Approve) {
            let new = policy.files.entry(Verdict::Approve).or_default();
            // Keyed on what the entry grants, not its signature: a re-signed
            // entry the reload verified is the same entry, and its stale twin
            // is not carried beside it.
            for e in &old.exec {
                let have = |n: &newt_core::ocap_store::ExecEntry| n.target == e.target;
                if !new.exec.iter().any(have) {
                    new.exec.push(e.clone());
                    carried.push((
                        CapabilityClass::Exec,
                        e.target.clone(),
                        false,
                        e.sig.clone(),
                    ));
                }
            }
            for e in &old.fs {
                let have = |n: &newt_core::ocap_store::FsEntry| {
                    same_target(DenialKind::FsRead, &n.path, &e.path) && n.write == e.write
                };
                if !new.fs.iter().any(have) {
                    new.fs.push(e.clone());
                    carried.push((CapabilityClass::Fs, e.path.clone(), e.write, e.sig.clone()));
                }
            }
            for e in &old.net {
                let have = |n: &newt_core::ocap_store::NetEntry| n.host == e.host;
                if !new.net.iter().any(have) {
                    new.net.push(e.clone());
                    carried.push((CapabilityClass::Net, e.host.clone(), false, e.sig.clone()));
                }
            }
        }
        self.carried_approvals = carried;
        self.ocap_policy = policy;
        self.ocap_policy_config = Some(config.to_path_buf());
    }

    /// How many grants saved with `/permissions save` are in force and listed
    /// by no row. The panel cannot list or remove those (they live in
    /// `session-grants.age`); a saved grant a row lists is removed by its row.
    pub(crate) fn saved_in_force(&self, listed: &[(DenialKind, String)]) -> usize {
        self.saved_grants
            .iter()
            .filter(|g| self.durable_grants.contains(g))
            .filter(|(k, t)| {
                !listed
                    .iter()
                    .any(|(lk, lt)| lk == k && same_target(*k, lt, t))
            })
            .count()
    }

    #[cfg(any(test, feature = "rich-tui"))]
    /// Drop one "Session allow" row.
    pub(crate) fn revoke_session_allow(&mut self, kind: DenialKind, target: &str) {
        self.revoke(&[kind], target);
    }

    #[cfg(any(test, feature = "rich-tui"))]
    /// Drop one durable approval row. `in_force` says a verified live entry
    /// matched the row, and the entry with the row's target AND signature goes; a
    /// row that grants nothing here (unsigned, invalid) has no live entry to drop.
    pub(crate) fn revoke_durable(
        &mut self,
        class: CapabilityClass,
        target: &str,
        write: bool,
        sig: &Option<String>,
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
                            .position(|e| e.target == target && e.sig == *sig)
                            .map(|i| a.exec.remove(i));
                    }
                    CapabilityClass::Fs => {
                        a.fs.iter()
                            .position(|e| fs_eq(&e.path) && e.write == write && e.sig == *sig)
                            .map(|i| a.fs.remove(i));
                    }
                    CapabilityClass::Net => {
                        a.net
                            .iter()
                            .position(|e| e.host == target && e.sig == *sig)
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
        self.generation.advance();
        self.session_grants.retain(|g| !gone(g));
        self.pending_once_grants.retain(|g| !gone(g));
        let still = newt_core::ocap_store::approved_grants(&self.ocap_policy);
        self.durable_grants
            .retain(|g| !gone(g) || still.contains(g));
    }

    #[cfg(any(test, feature = "rich-tui"))]
    /// What still lets a request for `(kind, target)` through without a
    /// prompt: the gate's own predicates (`session_grant_covers`, the recalled
    /// `durable_grants`, the `approve.toml` pre-answer) and the caveats the
    /// next turn recalls over `base`, which also cover a path by prefix and
    /// carry CLI and config grants.
    pub(crate) fn still_covered_by(
        &self,
        kind: DenialKind,
        target: &str,
        base: &newt_core::Caveats,
        ceiling: Option<&newt_core::Caveats>,
    ) -> Vec<&'static str> {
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
        if let Ok(next) = self.peek_recalled_caveats(base, ceiling) {
            use newt_policy::caveats::{permits_path, CaveatsExt as _};
            let target = target.to_owned();
            let permits = match kind {
                DenialKind::FsRead => permits_path(&next.fs_read, &target),
                DenialKind::FsWrite => permits_path(&next.fs_write, &target),
                DenialKind::Exec => next.permits_exec(&target),
                DenialKind::Net => next.permits_net(&target),
                _ => false,
            };
            if permits && by.is_empty() {
                by.push("the session's own authority (a parent entry, or a CLI or config grant)");
            }
        }
        by
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 11:35 EST | Date: 2026-12-25
