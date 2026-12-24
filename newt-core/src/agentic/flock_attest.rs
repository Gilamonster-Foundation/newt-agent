//! Human presence required to dispatch a plan step.
//! The host records the operator's approval. A policy requiring a stronger
//! gesture returns `NeedsAttest` before work starts.

mod step_up;

use step_up::{AttestRequirement, CallRequest, Rule, StepUpPolicy};

// Re-export the presence ladder so callers (the CLI and shepherd) can
// name the established presence.
pub use step_up::Presence;

/// Every dispatch, including unknown operations, needs the operator's approval.
#[must_use]
pub fn flock_step_up_policy() -> StepUpPolicy {
    StepUpPolicy::new(
        vec![Rule {
            selector: "flock".to_string(),
            requirement: AttestRequirement::presence(Presence::Prompt),
        }],
        AttestRequirement::presence(Presence::Prompt),
    )
}

/// The flock authority decision under an established human presence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FlockAuthz {
    /// The established presence satisfies the policy — run it.
    Allow,
    /// Hold: needs a human gesture of at least this strength (the §7.5 `attest`).
    /// The overseer surfaces it; post-BOOT it drives the discharge ceremony.
    NeedsAttest(Presence),
}

/// Check the established presence against the action and resource.
#[must_use]
pub fn flock_authz(
    policy: &StepUpPolicy,
    op: &str,
    resource: &str,
    established: Presence,
) -> FlockAuthz {
    let req = policy.required_for(&CallRequest::new(op, serde_json::Value::Null, resource));
    if req.demands_gesture() && established < req.presence {
        FlockAuthz::NeedsAttest(req.presence)
    } else {
        FlockAuthz::Allow
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flock_dispatch_needs_at_least_prompt() {
        let p = flock_step_up_policy();
        // No human presence -> hold for an attest.
        assert_eq!(
            flock_authz(&p, "flock", "add a flag", Presence::None),
            FlockAuthz::NeedsAttest(Presence::Prompt)
        );
        // The operator's plan approval (Prompt) satisfies it.
        assert_eq!(
            flock_authz(&p, "flock", "add a flag", Presence::Prompt),
            FlockAuthz::Allow
        );
        // A stronger gesture also satisfies it (presence is ordered).
        assert_eq!(
            flock_authz(&p, "flock", "add a flag", Presence::Passkey),
            FlockAuthz::Allow
        );
    }

    #[test]
    fn unknown_operations_still_require_approval() {
        let p = flock_step_up_policy();
        // An op no rule matches falls to the policy default (gate it).
        assert_eq!(
            flock_authz(&p, "mystery_op", "", Presence::None),
            FlockAuthz::NeedsAttest(Presence::Prompt)
        );
    }

    #[test]
    fn a_passkey_required_action_is_not_satisfied_by_prompt() {
        // Forward-looking: an amplifying flock that demands a hardware gesture is NOT
        // satisfied by an ordinary plan approval — this is the seam BOOT's verifier fills.
        let p = StepUpPolicy::new(
            vec![Rule {
                selector: "flock:secrets/*".to_string(),
                requirement: AttestRequirement::presence(Presence::Passkey),
            }],
            AttestRequirement::NONE,
        );
        assert_eq!(
            flock_authz(&p, "flock", "secrets/rotate", Presence::Prompt),
            FlockAuthz::NeedsAttest(Presence::Passkey)
        );
        assert_eq!(
            flock_authz(&p, "flock", "secrets/rotate", Presence::Passkey),
            FlockAuthz::Allow
        );
    }
}

// Model: GPT-6 | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 17:24 EST | Date: 2026-12-23
