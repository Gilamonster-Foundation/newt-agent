# `formal/` — machine-checked OCAP specifications (#902)

Our OCAP formalisms have been **smeared across prose** (ADRs, the caveat-lattice
paper) and only *sampled* by property tests. This tree makes the load-bearing
security invariants **theorems** — total, machine-checked in **Lean 4** — so an
implementation can't be locally-correct-but-globally-wrong.

See `docs/vision.md`: *sub-agent = tool call = bounded delegation.* The one thing
that must always hold is that a delegation never **amplifies** authority. Here
that is proven, once, for the algebra everything else composes from.

## What's checked today

`CaveatLattice/Basic.lean` — a self-contained (no Mathlib) model of
`agent-mesh-protocol`'s `Scope` / `Caveats` / `meet`:

- **Attenuation-only (the keystone)** — `meet a b ⊑ a` (and `⊑ b`): a meet can
  never grant more than either operand.
- **`meet` is a genuine lattice meet** — greatest lower bound (`le_meet`),
  commutative / associative / idempotent (up to authority-equivalence), with
  `Scope.all` as top.
- **The confused-deputy bound** — `meet caller grant ⊑ caller`: a dispatched
  delegation (flock member / sub-agent / re-minted tool call) can act with *no more*
  authority than its caller. Since sub-agent = tool call, this is the theorem
  that certifies delegation-as-tool-calling never leaks authority.
- **Composition** — `delegation_chain_bounded`: any chain of delegations stays
  `⊑` the original caller (the *global* property sampling can't certify).

`ProjectModel/Basic.lean` — the "IDE for LLMs" project model + drift-cache
(#1277, `docs/spec/ide-project-model.md`). newt derives a project model on
launch, caches it, and re-derives only the units that *drifted*. The drift-only
rescan is a performance CHEAT; these theorems make it SOUND:

- **PO-A** `po_a_derive_congr` — derivation is a pure function of (pack, tree)
  (the basis of caching).
- **PO-B** `po_b_drift_complete` — a derived-model change implies content-keyed
  drift flags the unit: **no false-clean**, so the cache never serves stale
  navigation (SC-L5).
- **PO-C** `po_c_incremental_eq_full` (the keystone) — the drift-updated model
  **equals** a from-scratch rebuild: `applyDrift(derive t₁, drift t₁ t₂, t₂) =
  derive t₂`. This is what makes *freshness by verification* true.
- **PO-E** `po_e_non_match_empty` — a pack that doesn't detect its build system
  derives the empty model (no phantom project).

Self-contained (no Mathlib), `sorry`-free. PO-D (no LLM authoring the model) is a
dep-graph/map lint, not a theorem.

`NewtPolicy/PromptForm.lean` — the prompt/action authorization kernel
(`BHV-PROMPT-001` in `../spec/behavior-map.toml`): `authorize` grants only a
*displayed* action (`authorization_sound`, `hidden_action_rejected`). Its
temporal counterpart is `../spec/tla/PromptControls.tla`.

### Terminal interaction

[`NewtInteraction/Terminal.lean`](NewtInteraction/Terminal.lean) models one-row
wheel movement, the shared scrollbar column, header and focus stability,
selection across visual wraps, nested review sections, confirmation of an
armed response and release of a proposed checklist. See
`BHV-TERMINAL-*` in [the behavior registry](../spec/behavior-map.toml) for
the corresponding Rust paths. The proofs cover the abstract rules. The
presenter tests exercise a finite set of cases and real terminal gestures.

The Lean library checks its [executable cases](NewtInteraction/TerminalCases.lean)
against [the fixture](NewtInteraction/terminal.tsv) with `#guard`. Both
the local and CI gates rerun that guard even if Lake reuses the compiled
module after only the fixture changes. Rust replays
that fixture without a Lean dependency. When deliberately changing a rule,
regenerate the fixture and review the diff alongside the proof and UI changes.
From the repository root, run

```sh
(cd formal && lake build NewtInteraction.Terminal && \
  lake env lean --run NewtInteraction/TerminalCases.lean > NewtInteraction/terminal.tsv)
just formal
python3 spec/lint-behavior-map.py --strict
cargo test -p newt-tui --features rich-tui,live-spill --lib -- lean_terminal_witnesses lean_review_traces
```

## How to check it

Needs a Lean toolchain (via [`elan`](https://github.com/leanprover/elan); the
version is pinned in `lean-toolchain`). No Mathlib.

```sh
just formal       # the whole gate, exactly as CI runs it
```

The full gate also checks for stale terminal cases after a cached build.

```sh
(cd formal && lake build)
(cd formal && lake env lean ./NewtInteraction.lean)  # compare the included cases with Lean
bash formal/check-libraries.sh     # ANTI-VACUOUS: proves the build checked EVERY library
bash formal/test-check-libraries.sh# the guard's own regression suite
TLA_SPEC_DIR="$PWD/formal/tla" bash spec/tla/check.sh ContentAddressableLog
```

**Why `lake build` is not enough on its own.** It exits 0 on a mis-configured
package having checked nothing, so a green tick is not evidence that a theorem
was proved. `check-libraries.sh` supplies that evidence by comparing three
independent sources — the git-tracked `<Name>.lean` roots, the `[[lean_lib]]`
entries, and the built oleans — so a manifest that silently stops building a
library whose proofs still exist is an error, not a quieter success. To remove a
library on purpose, record it in `unbuilt-libraries.txt`.

**Why the TLA+ line names its model.** `spec/tla/check.sh` defaults to
discovering specs in its OWN directory, so models under `formal/tla` are checked
by nothing unless `TLA_SPEC_DIR` points at them and the model is named.

CI runs the Lean half on every change under `formal/`
(`.github/workflows/formal.yml`) and the TLA+ half in
`.github/workflows/behavior-formal.yml`, so a Rust change that would break a
proven invariant fails the build — the "formal specifications engine" of #902.

## Roadmap (#902)

1. **This** — the caveat-lattice invariants (attenuation, meet-semilattice,
   confused-deputy bound). ✅
2. Extend the model with the remaining `Caveats` components (`max_calls`
   count-bound, `valid_for_generation`) and the **enforcement floor**
   (`widen(base,g).meet(clamp) ⊑ clamp`) + **re-mint soundness** (`policy ⊑
   root`).
3. **Tie the spec to the real Rust** via Charon → Aeneas extraction, so the
   theorems are proven about the *actual* `agent-mesh-protocol` code, not a
   hand-model — the full "kept-in-sync" engine (see #902 for the toolchain).
4. The toolchain / agentic-workflow surfaces (per-axis enforcement honesty; the
   dispatch topology as a non-amplifying router).

Model: GPT-6 | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 17:48 EST | Date: 2026-12-23
