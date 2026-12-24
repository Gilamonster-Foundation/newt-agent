//! Human presence required to dispatch a plan step.
//! The host records the operator's approval. A policy requiring a stronger
//! gesture returns `NeedsAttest` before work starts.

mod step_up;

use step_up::{AttestRequirement, CallRequest, Rule, StepUpPolicy};

// Re-export the presence ladder so callers (the CLI and shepherd) can
// name the established presence.
pub use step_up::Presence;

/// Dispatch requires approval, including unknown operations. Only a
/// read-only roster proposal can run without a gesture.
#[must_use]
pub fn flock_step_up_policy() -> StepUpPolicy {
    StepUpPolicy::new(
        vec![
            Rule {
                selector: "compose_roster".to_string(),
                requirement: AttestRequirement::NONE,
            },
            Rule {
                selector: "flock".to_string(),
                requirement: AttestRequirement::presence(Presence::Prompt),
            },
            Rule {
                selector: "team".to_string(),
                requirement: AttestRequirement::presence(Presence::Prompt),
            },
        ],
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
    fn compose_roster_never_needs_a_gesture() {
        let p = flock_step_up_policy();
        // Even with NO established presence, proposing a roster is allowed (no effects).
        assert_eq!(
            flock_authz(&p, "compose_roster", "", Presence::None),
            FlockAuthz::Allow
        );
    }

    #[test]
    fn flock_dispatch_needs_at_least_prompt() {
        let p = flock_step_up_policy();
        // No human presence -> hold for an attest.
        assert_eq!(
            flock_authz(&p, "flock", "add a flag", Presence::None),
            FlockAuthz::NeedsAttest(Presence::Prompt)
        );
        // The operator's /team enable (Prompt) satisfies it.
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
    fn team_and_unknown_ops_default_to_attest() {
        let p = flock_step_up_policy();
        assert_eq!(
            flock_authz(&p, "team", "build X", Presence::None),
            FlockAuthz::NeedsAttest(Presence::Prompt)
        );
        // An op no rule matches falls to the policy default (gate it).
        assert_eq!(
            flock_authz(&p, "mystery_op", "", Presence::None),
            FlockAuthz::NeedsAttest(Presence::Prompt)
        );
    }

    #[test]
    fn a_passkey_required_action_is_not_satisfied_by_prompt() {
        // Forward-looking: an amplifying flock that demands a hardware gesture is NOT
        // satisfied by the soft /team enable — this is the seam BOOT's verifier fills.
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

// Model: GPT-6 | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 16:54 EST | Date: 2026-12-23
