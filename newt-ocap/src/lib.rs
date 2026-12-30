//! Pure OCAP security primitives for the Newt-Agent workspace.
//!
//! This crate holds the *pure* half of `newt_core::ocap`: the result types,
//! the backend-neutral b1 property set, the by-value disclosure filter, the
//! separation-of-duties primitives, and the achieved-security ceiling model.
//! None of these types depend on newt-core's runtime — no confined executor,
//! no TLS session state, no broker, no host probes.
//!
//! The runtime enforcement layer — the live verifiers, the thread-local
//! session disclosure filter, and the credential broker — stays in
//! `newt_core::ocap`, which depends on this crate and re-exports these types
//! so every `newt_core::ocap::*` call site keeps working unchanged.
//!
//! `docs/security/ocap-deviations.md` defines the rule:
//!
//! > effective authority = meet( the human's grant , what the currently-verified
//! > invariants can actually enforce ).

pub mod b1;
pub mod disclosure;
pub mod guarantee;
pub mod sod;
pub mod verification;

pub use b1::B1Property;
pub use disclosure::DisclosureFilter;
pub use guarantee::{Achieved, Guarantee, PlatformCeiling};
pub use sod::{auto_apply_policy, proposer_distinct, verify_sod};
pub use verification::{require, FailClosed, Verification};
