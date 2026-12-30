//! Separation of duties — `sod-proposer-not-worker`
//! (docs/security/ocap-deviations.md §sod, docs/design/ocap-enforcement.md §5).
//!
//! The policy-proposing surface must be a cryptographically DISTINCT, more-trusted
//! identity than the confined worker — otherwise observe-then-propose lets the
//! worker author its own ceiling (privilege escalation by self-proposal). The
//! distinctness half is checkable now (`proposer_distinct`); the taint-aware
//! observe-then-propose half is UNBUILT, so `verify_sod` stays Absent
//! (fail-closed). The disabled `auto_apply_policy` gate that consumes this
//! verification is owned by `newt_core::ocap` (its `OCAP-DANGER`/`OCAP-GATE`
//! site lives there, not in this pure crate).

use crate::verification::Verification;

/// The distinctness primitive: a non-empty proposer fingerprint different from
/// the worker's. **Necessary, not sufficient**, for separation of duties.
#[must_use]
pub fn proposer_distinct(proposer_fp: &str, worker_fp: &str) -> bool {
    !proposer_fp.is_empty() && proposer_fp != worker_fp
}

/// Verify **sod-proposer-not-worker**: a distinct, more-trusted proposer key
/// (`proposer_fp != worker_fp`) AND taint-aware observe-then-propose. The
/// distinctness half is checked here; the taint-aware half is unbuilt, so this
/// stays [`Verification::Absent`] — but the `reason` reports the distinctness
/// state so the ledger is honest. Flips to `Verified` when taint-awareness lands.
#[must_use]
pub fn verify_sod(proposer_fp: &str, worker_fp: &str) -> Verification {
    if !proposer_distinct(proposer_fp, worker_fp) {
        return Verification::Absent {
            deviation: "sod-proposer-not-worker",
            reason: "proposer key is not distinct from the worker (self-proposal)".into(),
        };
    }
    Verification::Absent {
        deviation: "sod-proposer-not-worker",
        reason: "distinct proposer key confirmed, but taint-aware observe-then-propose is unbuilt"
            .into(),
    }
}
