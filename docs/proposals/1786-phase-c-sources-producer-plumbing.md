# Proposal: #1786 Phase C — sources producer plumbing (first-principle ratchet 1 → 0)

Status: **proposal, not yet implemented.** This document captures the gaps and
open questions for retiring the last first-principle violation. No code has been
written; this is the design record to review before coding.

> **Authorship.** Written by the AI coding agent
> **`nvidia/moonshotai/eccn-kimi-k3` (newt-agent v0.8.0, build
> `e7f85b5159bb-dirty`)** running under the newt-agent harness, per this repo's
> model-attribution rules (identify model AND harness). The proposal is a docs
> artifact, not a commit; when it is committed it should carry the standard
> `Co-authored-by:` trailer for this model/harness pair.

## What this retires

`newt-core/tests/first_principle.rs` enforces the repo's content-addressable
first principle as executable law. Known violations are recorded as real,
failing assertions marked `#[ignore = "FIRST-PRINCIPLE VIOLATION — …"]`, and the
ratchet `violation_ledger_is_current` holds `KNOWN_VIOLATIONS` so the count may
only go DOWN.

- `KNOWN_VIOLATIONS: usize = 1` (first_principle.rs:46).
- The one remaining law: **`derived_records_name_their_sources`**
  (first_principle.rs:802), ignored with:
  > `FIRST-PRINCIPLE VIOLATION — ConversationTurn cannot express provenance;
  > summaries name no source turns`

The ratchet's own trajectory comment names this fix: **#1786 Phase C — the
producer plumbing** — "drive the REAL compaction producer, never the Debug-grep
this file originally carried," taking the count **1 → 0**. It is the last one;
landing it zeroes the recorded debt.

## The law being enforced

> **A derived record names what it derives from.**
>
> A compaction summary replaces N turns with generated prose. That prose is an
> assertion whose only justification is the turns it replaced. A record that
> names no source is unattributable by construction — you cannot audit it,
> re-derive it, or tell a faithful summary from a fabricated one.

## Key finding: the storage layer is already built

The surprising result of this investigation is how little is actually missing.
The `sources` concept is **already fully plumbed through the storage and
hash-chain layer**; only the two *ends* are unwired.

### Already present (no work needed)

- **Schema:** `turns.sources TEXT NOT NULL DEFAULT '[]'`
  (`store/schema.rs`, alongside `phantom_reaches`; additive `ALTER TABLE … ADD
  COLUMN` drift handled by the schema-diff path).
- **Write path:** `ConversationStore::append_turn_full(…, sources: &[String], …)`
  (`store.rs:533`). It:
  - documents sources as "**content ids of the turns a DERIVED row (a compaction
    summary) was derived from; empty for witnessed turns**";
  - validates each as 64 lowercase hex and canonicalizes (sorted, deduped,
    compact JSON) via `canonical_sources_json` so the write path cannot produce
    bytes verification would refuse;
  - enforces the **derived-row shape invariant at write time**: a row with
    non-empty `sources` may carry **neither** `events` **nor** `phantom_reaches`
    (a derived row is harness-minted). Refusing here prevents committing a row
    that could never verify again.
- **Hash chain (v2 encoding):** `sources` is *inside* the canonical v2 preimage
  (`store/turn_chain.rs`). `canonical_encoding_v2` appends `phantom_reaches` and
  `sources` (raw stored bytes) to the len-prefixed group. `TurnRow.content_id()`
  hashes `sources` into the content id **on purpose** — so an id determines its
  outgoing provenance edges (two derivations with identical text but different
  sources get different ids), and self/mutual citation would require a BLAKE3
  fixed point (computationally unconstructible).
- **Read-side columns:** the chain reader already SELECTs `phantom_reaches,
  sources` together in several places.

### The two gaps (the actual Phase C work)

1. **`ConversationTurn` does not expose `sources`.**
   `newt-core/src/conversation.rs:131` — the public record has `user`,
   `assistant`, `events`, `phantom_reaches`, `tokens_in`, `tokens_out`. **No
   `sources` field.** The main read path (`store.rs:888+`,
   `SELECT user, assistant, events, tokens_in, tokens_out, phantom_reaches …`)
   selects six columns and **drops sources on the floor**. So even a correctly
   written derived row cannot surface its provenance through the public type —
   which is exactly what the law's assertion observes.

2. **No production caller passes real `sources`.** The only caller of
   `append_turn_full` is `append_turn` (`store.rs:489`), which passes `&[]`.
   The compaction producer that *should* record provenance does not call it with
   the content ids of the turns it replaced. This is the "producer plumbing" the
   ratchet names.

## Proposed change (shape)

1. Add `sources: Vec<String>` to `ConversationTurn`, additive and serde-default,
   matching the established pattern (`#[serde(default, skip_serializing_if =
   "Vec::is_empty")]`), documented as content ids of derivation inputs, empty
   for witnessed turns.
2. Extend the read path(s) to SELECT the `sources` column and populate the field
   (parse + validate like `events`/`phantom_reaches`, erroring clearly on
   invalid bytes).
3. Wire the **real compaction producer** to compute the content ids of the turns
   being compacted and append the summary via `append_turn_full(…, sources, …)`.
4. Strengthen `derived_records_name_their_sources` to **drive the real
   producer** and assert the appended summary's `sources` names the replaced
   turns (not the `format!("{summary:?}")` Debug-grep the law currently uses as
   a placeholder).
5. Remove the `#[ignore]`, confirm the law passes, lower `KNOWN_VIOLATIONS` 1 → 0.

## Open questions (need a decision before coding)

1. **Which compaction path is "the REAL producer" the strengthened law must
   drive?** Candidates found (there are ~200 compaction references):
   - `agentic/artifact_hooks.rs::record_compaction_checkpoint` (checkpoint
     metadata, `compaction_trigger_metadata`);
   - the `compaction:` content store surfaced through `agentic/memory_fetch.rs`
     (a *separate* provenance space from the spill store);
   - the agentic compression loop in `agentic/mod.rs`.
   The law must exercise whichever one actually appends the compaction summary
   to the conversation record — wiring provenance into a non-production path
   would satisfy the test while leaving the principle unmet.
2. **Source-id granularity:** sources are the *content ids* (`content_id()`,
   64-hex) of individual turns. Confirm the producer should cite every replaced
   turn's content id (the storage doc's wording), and how it obtains those ids
   for the rows it is about to replace (recompute via `turn_content_id` from the
   stored bytes vs. read them back).
3. **Branch / commit handling.** The investigation environment's `git` tool only
   supports `branch-list` — it cannot show the current branch, create one, or
   switch. Per repo policy (never commit to `main`; branch per step) and the
   standing operator-push arrangement, branch creation and the final commit
   should go through the operator, with the code change reviewed first.

## Acceptance

- `derived_records_name_their_sources` runs un-ignored and green, driving the
  real producer.
- `KNOWN_VIOLATIONS` lowered to `0`; `violation_ledger_is_current` green.
- Full gate: `cargo build --workspace`, `cargo test --workspace`,
  `cargo clippy --workspace --all-targets -- -D warnings`,
  `cargo fmt --all -- --check`, `just cov-ci`.
- No backwards-compatibility arm added (repo migration posture): legacy rows
  keep `sources = '[]'` via the existing additive column default.

> **Verification environment note (measured 2026-09-12):** the sandbox this
> investigation ran in has **no Rust toolchain and no coreutils reachable at
> all** — `cargo` / `just` / `grep` all return exit 127 (`command not found`),
> `command -v cargo rustc just` prints nothing, and the standard toolchain dir
> `~/.cargo/bin` is outside the sandbox filesystem grant (`Operation not
> permitted`), so no in-repo edit can make any shell gate runnable from this
> session. `git` is likewise restricted to `branch-list` reads. The Rust gate
> above therefore must run on the operator's machine or CI, not in-session. This
> document was verified with the Scrybe Markdown linter (`clean: true`, 0 broken
> links) — the only check that applies to a docs-only deliverable and the only
> verifier available in this sandbox.
