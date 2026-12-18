# Design laws

The invariants. Each links to the decision record that argues it. Moved here
from the README so the README stays a pointer, not a contract.

- **Local-first inference.** Setup probes for a local backend first; a
  hosted provider is something the operator selects
  ([`provider-presets.md`](./provider-presets.md)), and its key is never
  stored in plaintext. Hosted clients ship in the default build; further
  providers can be added as subprocess plugins speaking the JSON-RPC schema
  in [`plugins-protocol/`](../plugins-protocol/).
- **Fail-closed OCAP.** Authority is a caveat lattice, not a denylist; a
  fixed safety floor no mode or grant can unlock. See
  [`decisions/agentic_object_capability_security.md`](./decisions/agentic_object_capability_security.md)
  and [`decisions/ocap_confinement_model.md`](./decisions/ocap_confinement_model.md).
- **Decide authority at the point of action.** For external commands, decide
  on the spawn, not the text. Check the resolved program, arguments, working
  directory, environment and delegated file descriptors. For a shell file
  open, check the target and requested access even if no process starts.
  Command text may guide routing, explanations and prompts. It cannot grant
  authority. See
  [`decisions/semantic_shell_interception.md`](./decisions/semantic_shell_interception.md).
- **Small crates, zero warnings, coverage-gated.** `just check` mirrors CI;
  the pre-push hook runs it. One operator's leverage *is* this discipline.
- **Patch, not prose.** Delegated work is verified by the harness (real
  diffs, real test runs — [`newt-eval/`](../newt-eval/)), never by trusting a
  model's summary of itself. The bench ratchet is the same law at release
  scale: verify by artifact, never by self-report.
- **Skills are on-demand context.** The prompt carries an index; bodies load
  when used. See [`decisions/agent-skills.md`](./decisions/agent-skills.md)
  and the bundled skills in [`.newt/bundled-skills/`](../.newt/bundled-skills/).
- **Issues are ground truth.** [`ROADMAP.md`](../ROADMAP.md) sequences
  delivery, but GitHub issue state is authoritative — the document is only
  the map.
- **Causal ordering, not wall-clock.** Timestamps are display *claims*; the
  conversation store orders on signed per-writer ticks + content hashes. See
  [`decisions/conversation_context_architecture.md`](./decisions/conversation_context_architecture.md).
