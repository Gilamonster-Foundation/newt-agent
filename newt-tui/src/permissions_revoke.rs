//! Taking approvals back from the running session (`/ocap audit`).
//!
//! Every place an approval widens the live session is one of the sets below.
//! The gate re-derives each turn's caveats and each prompt's pre-answer from
//! them, so removing the grant here narrows the very next request.

use super::PermissionPromptState;
use newt_core::ocap_store::{CapabilityClass, Verdict};
use newt_policy::DenialKind;

#[cfg(any(test, feature = "rich-tui"))]
/// The recalled grants one `approve.toml` entry of `class` produced.
fn kinds_of(class: CapabilityClass) -> &'static [DenialKind] {
    match class {
        CapabilityClass::Exec => &[DenialKind::Exec],
        CapabilityClass::Fs => &[DenialKind::FsRead, DenialKind::FsWrite],
        CapabilityClass::Net => &[DenialKind::Net],
    }
}

impl PermissionPromptState {
    /// This session's allows, in a stable order.
    pub(crate) fn session_allows(&self) -> Vec<(DenialKind, String)> {
        self.session_grants.iter().cloned().collect()
    }

    #[cfg(any(test, feature = "rich-tui"))]
    /// Drop one "Session allow" (and an unspent once-grant for the same target).
    pub(crate) fn revoke_session_allow(&mut self, kind: DenialKind, target: &str) {
        let grant = (kind, target.to_owned());
        self.session_grants.remove(&grant);
        self.pending_once_grants.remove(&grant);
    }

    #[cfg(any(test, feature = "rich-tui"))]
    /// Drop one durable approval from every live set that carries it:
    /// `durable_grants` (recalled into caveats), `ocap_policy` (the prompt-time
    /// pre-answer) and the one-shot/quarantine leftovers.
    pub(crate) fn revoke_durable(&mut self, class: CapabilityClass, target: &str) {
        for &kind in kinds_of(class) {
            let grant = (kind, target.to_owned());
            self.durable_grants.remove(&grant);
            self.pending_once_grants.remove(&grant);
            self.rejected_durable_grants.get_mut().remove(&grant);
        }
        if let Some(approve) = self.ocap_policy.files.get_mut(&Verdict::Approve) {
            approve
                .exec
                .retain(|e| class != CapabilityClass::Exec || e.target != target);
            approve
                .fs
                .retain(|e| class != CapabilityClass::Fs || e.path != target);
            approve
                .net
                .retain(|e| class != CapabilityClass::Net || e.host != target);
        }
    }

    /// Whether the verified in-memory policy still holds this entry (an
    /// unsigned entry in the file is inactive and widens nothing).
    pub(crate) fn approval_is_active(&self, class: CapabilityClass, target: &str) -> bool {
        self.ocap_policy
            .files
            .get(&Verdict::Approve)
            .is_some_and(|a| match class {
                CapabilityClass::Exec => a.exec.iter().any(|e| e.target == target),
                CapabilityClass::Fs => a.fs.iter().any(|e| e.path == target),
                CapabilityClass::Net => a.net.iter().any(|e| e.host == target),
            })
    }
}
