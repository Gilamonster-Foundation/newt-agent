# newt-policy

Use Newt's permission rules in a tool or interface without depending on
the chat loop. The crate provides permission presets, path and network
rules, and the types used to ask for and record a decision.

A `PermissionRequest` describes the proposed action. A `PermissionGate`
returns a `PermissionDecision`. The caller runs the tool and must enforce
the decision. Use `widen_caveats` only when applying a grant from the
operator.

Licensed under Apache-2.0.

Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 14:45 EST | Date: 2026-12-29
