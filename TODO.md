# TODO — Newt-Agent near-term

The [roadmap](docs/ROADMAP.md) tracks the remaining work. See the
[operator guide](docs/guide/flock.md) for approved plans and member settings.

## Plan execution (#3584, #3833)

The former Phase 23 executor has been retired. Shepherd runs file and
one-shot plans. Remove the hidden `--shepherd` switch after one release.
Keep historical evaluation rows separate from new flock results.

## 🔑 BOOT — root-of-trust bootstrap (new shared prerequisite, #472)

Passkey **seals** the ed25519 `UserKey` (GitHub anchors identity only). Built **once**;
unblocks BOTH real `attest` enforcement AND provenance. Gated by #472's **four blocking
fixes** (revocation no-op · no proof-of-possession · unsigned fail-open grant · dead
push-gate) + a real WebAuthn verifier + the server-side `pre-receive` hook (the teeth;
the client `Gate` isn't the boundary).

## 🛰️ After BOOT + teeth

- **Provenance (#490)** covers configuration, commands and prompts.
- **Remote execution (#488)** still needs a verified authority handoff.

## 🧪 Parallel / independent

- **#80** — re-run the ground-truth rig on a fresh model family (now drivable
  out-of-band via the MCP coder surface + the panel). Produces the priors for 23.4.
- **#73 TUI wiring** — surface `VerifyTier` + `turn_verdict_banner` in the live
  newt-tui turn loop (the newt-core slice landed in #470).

## Guardrails (don't regress)

- Honest gates — verification is the harness's, never the model's self-report.
- Attenuation only — every authority hop `meet`s, never widens.
- Propose-then-act — human approves the plan and the roster.
- newt-tui stays scheduler-free — the binary injects `&dyn CrewRunner` down.
- `just check` + `cov-ci` green; never `--no-verify`.

Model: GPT-6 | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 17:48 EST | Date: 2026-12-23
