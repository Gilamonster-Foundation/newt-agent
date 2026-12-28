//! One trusted HTTPS operation for a live Bridle session (#1599).
//!
//! A host chooses the only credential, target and effective grant before
//! serving the child. Only the non-secret label and a fixed status cross the
//! pipe. This API grants nothing to an ordinary shell or an unrelated turn.

use super::{require, verify_disclosure_gate, FailClosed, ScopedCredential, SESSION_DISCLOSURE};
use crate::{secrets::SecretString, web_fetch};
use age::secrecy::ExposeSecret as _;
use agent_mesh_protocol::Caveats;
use content_addressable::{canonical, ContentId, RawContentId};
use std::path::Path;

mod audit;
mod session;
#[cfg(test)]
mod tests;

use audit::{Audit, Outcome};
pub use session::serve_approved_get;

/// Trusted host input for exactly one operation. The host must supply the
/// operator-approved URL and a fresh effective grant for this call, with
/// the audit directory in host-only storage. None is a child argument.
pub struct ApprovedGet<'a> {
    /// Non-secret label identifying the host's scoped credential.
    pub credential: &'a ScopedCredential,
    /// Single fixed HTTPS URL. Keep all credentials out of this value.
    pub destination: reqwest::Url,
    /// Operator and policy ceilings already combined by the host.
    pub grant: &'a Caveats,
    /// Dedicated host-owned directory for this decision journal.
    pub audit_dir: &'a Path,
}

impl ApprovedGet<'_> {
    fn validate(&self, label: &str) -> Result<(), FailClosed> {
        if label != self.credential.label {
            return Err(refuse("unapproved broker capability"));
        }
        web_fetch::broker::validate(self.grant, &self.destination)
            .map_err(|_| refuse("broker target or grant refused"))
    }

    fn id(&self) -> Result<ContentId, FailClosed> {
        let bytes = canonical::to_canonical_dagcbor(&(
            "GET",
            &self.credential.label,
            self.destination.as_str(),
            self.grant,
        ))
        .map_err(|_| refuse("invalid broker approval"))?;
        Ok(ContentId::from_canonical_bytes(&bytes))
    }
}

fn refuse(reason: &'static str) -> FailClosed {
    FailClosed {
        deviation: "b1-os-isolation",
        reason: reason.into(),
    }
}

fn verify_registered(value: &SecretString) -> Result<(), FailClosed> {
    require(verify_disclosure_gate())?;
    let registered = SESSION_DISCLOSURE.with(|slot| {
        slot.borrow().as_ref().is_some_and(|filter| {
            filter
                .secrets
                .iter()
                .any(|secret| secret == value.expose_secret())
        })
    });
    if !registered {
        return Err(FailClosed {
            deviation: "disclosure-gate-live-path",
            reason: "the live filter does not cover the scoped credential".into(),
        });
    }
    Ok(())
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 19:08 EST | Date: 2026-12-25
