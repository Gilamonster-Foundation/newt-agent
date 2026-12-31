# BAT / UAT acceptance tiers

newt's tests run in tiers (see `CLAUDE.md` → "Testing strategy"). This doc
covers the two acceptance tiers between the fully-mocked unit tier and pure
release gates: **BAT** (Basic Acceptance) and **UAT** (User Acceptance), and how
they're wired into CI/CD — including the live run against a **hosted model**
with real test LLMs.

## The two acceptance tiers

| | BAT — Basic Acceptance | UAT — User Acceptance |
|---|---|---|
| Question | "Does the wired-up system accept the basic flows?" | "Does an end-user scenario work the way a user would phrase it?" |
| Shape | smoke / contract-level | multi-step / cross-domain, user-phrased |
| eval cases | L1 (`difficulty = "L1"`) | L2 / L3 |

Both run against a **simulated integration environment** (mocked/stubbed
externals) on every PR, and against **real test LLMs** on a schedule.

## Where they run

### 1. Simulated (mocked) — every PR, in `ci.yml`

- **Coder eval, mock mode** — `newt-eval`'s golden-diff cases replayed against a
  mock Ollama. Runs as part of `cargo test --workspace` (the `cargo test` job in
  `.github/workflows/ci.yml`); the dedicated entry point is
  `cargo test -p newt-eval --test mock_e2e`. Authoring: `newt-eval/cases/CASE_AUTHORING.md`.
- **Agentic-loop acceptance** — wiremock-scripted scenarios that replay
  real-world loop behavior against a *simulated* model, in
  `newt-core/src/agentic/mod_tests/tool_round_cap_tests.rs`. Example: the Phase 27
  `uat_thrash_run_gets_honest_cap_exit_not_raise_the_limit` test in
  `newt-core/src/agentic/mod_tests/tool_round_cap/cap_exit.rs` scripts a model
  that thrashes (a distinct failing tool call every round + a failing summary)
  and asserts the cap-exit is honest. These are the durable regression guard for
  the loop hardening and gate every PR.
- **newt-web browser acceptance** — a Playwright/Chromium harness starts the
  real web binary and a simulated Ollama boundary. BAT verifies the canonical
  Markdown/progressive-enhancement contract on every newt-web PR and `main`;
  phone-sized UAT drives a complete prompt/reply/Mermaid flow on `release/**`
  and manual dispatch. Run it with `npm run test:bat` or `npm run test:uat` from
  `newt-web/`.

The Rust/mock tiers are fast, deterministic, and parallel-safe — no real
network, fs, subprocess, or wall-clock. The browser BAT/UAT is the deliberate
grounding add-on: it is still deterministic and uses no external network, but
runs serially against real loopback processes, a temporary store, and Chromium.

#### Terminal replay

Run the same conversation on Stream, Docked and experimental Framed with a loopback
provider and an isolated home. No live model or saved permissions are needed.

```sh
cargo test -p newt-agent --test terminal_exit_pty -- --test-threads=1
cargo test -p newt-agent --no-default-features --test terminal_exit_pty -- --test-threads=1
cargo test -p newt-tui --features rich-tui,live-spill --lib rich_prompts_plan_and_draft_keep_separate_focus -- --ignored --test-threads=1
```

| What to check | Where to look |
| --- | --- |
| Shell output, one refused command, the answer and restored terminal settings | `same_turn_and_denial_across_terminal_modes` checks the submitted text and tool result at the provider. |
| Visible activity during context preparation and after dispatch | The same replay holds each request open. Docked runs without color. Experimental Framed reloads a valid layout and rejects an invalid edit. |
| Draft and cursor during a decision | Both Rich modes hold a 200-line draft, shrink to 18 × 5, grow again, inspect the request, return and deny it. Stream reads one line between turns. |
| Accepted multiline input, separate history and plan folds, and focus recovery | The presenter test checks the first and last lines of a 200-line paste, moves the caret and completes two actions out of order. |
| Wrapped Stream input | `wrapped_stream_draft_survives_resize_and_interrupt` checks resizing and pasting. `stream_repaints_only_the_rows_occupied_by_unicode_input` checks a combining accent, a wide character and emoji at the right edge. `stream_commits_completed_prompt_lines_once` checks a custom multiline prompt. `stream_uses_the_displayed_prompt_for_its_rewind` covers literal tabs, styling and an emoji split across prompt and draft. |
| Fallback and pipes | `limited_terminals_use_stream_and_restore_termios` covers short and dumb terminals. `piped_chat_keeps_one_prompt_one_answer_and_no_preview` checks plain logs. |

#### Measuring the terminal migration

Each row compares a review with its first parent. Count Rust lines, including
tests, with `git diff --no-renames --numstat REV^ REV -- 'newt-tui/src/*.rs'`.
Count `[[package]]` entries in the root `Cargo.lock` at each revision.

| Review | REV | Added | Removed | Lockfile entries |
| --- | --- | ---: | ---: | ---: |
| Editors (#3798) | `3a5b47930` | 1,453 | 1,633 | 875 → 883 |
| Declarative layouts (#3799) | `31d79be9d` | 1,635 | 228 | 883 → 886 |
| Adaptive dialogs (#3830) | `30aa3c5ea` | 3,956 | 1,121 | 886 → 886 |

The editor change retired the 591-line `newt-tui/src/vi.rs` module.
The lockfile gained eight package names and three more versions of existing
packages. In the [Linux comparison for #3810](../decisions/terminal_migration.md),
the default build contained all 11 additions. The lean build included none
of them. Both used NewtUI 0.2.1. Only the default enabled its `editor` and
`layout-documents` features. The same decision measures the later dialog
cleanup and explains which code owns the terminal.

### 2. Live (a real hosted model) — weekly + release, in `eval-hosted.yml`

The expensive end of the pyramid. `.github/workflows/eval-hosted.yml` replays
the *same* eval cases in **live mode** against a real model served over an
OpenAI-compatible endpoint:

- **Triggers:** weekly cron (Mondays 07:17 UTC), `workflow_dispatch` (with an
  optional model / difficulty override), and pushes to `release/**` (a release
  gate). Never per-PR — too slow and too costly for a push gate.
- **Runner:** a GitHub-hosted `ubuntu-latest`. No owned hardware.
- **Configuration:** the endpoint is the `EVAL_BASE_URL` repo variable, the
  model is the `EVAL_MODEL` repo variable (or the dispatch input), and the
  bearer token is the `EVAL_API_KEY` secret. Per RATCHET.md no host or key
  appears in the workflow file; the model is named only.
- **The configuration contract differs per trigger, on purpose.** A preflight
  job checks for the variable and the secret. On the weekly schedule and on
  manual dispatch, missing configuration is a **skip** — the failure mode being
  replaced was a scheduled job going red nightly for a reason nobody could act
  on, and a fork has no endpoint to call. On a push to `release/**` it
  **fails closed**: a release gate that silently skips is not a gate.
- **No expression-to-shell interpolation.** `${{ }}` is never written into a
  `run:` script; values cross into the script through `env:` and are used
  quoted, with arguments assembled as a bash array. GitHub substitutes
  expressions before bash parses the script, so a dispatch input containing
  shell metacharacters would otherwise become code running beside the API key.
  The generated backend TOML is serialized with real string escaping rather
  than shell interpolation for the same reason.
- **Least privilege:** `permissions: contents: read`, checkout with
  `persist-credentials: false` (the agent under test runs against this
  checkout), a 60-minute job timeout, and concurrency that supersedes an older
  run — except on `release/**`, where a follow-up push must not cancel a gate.
- **Serial by design:** the eval driver runs cases one at a time and the worker
  talks to a real model, satisfying the "real-resource tests run
  single-threaded" rule.
- **HOOK PARITY EXCEPTION:** like the `windows` job and `mesh-integration`, this
  is CI-only; the local equivalent is `just eval-live`.

#### What this replaced

Until 2026-08-20 this tier ran as `eval-live.yml` (weekly) and
`nightly-eval.yml` (nightly) on a **self-hosted runner** beside a local Ollama,
which is being decommissioned. The nightly had not passed in its last 40 runs,
so it graded nothing while still reporting red every morning. The eval machinery
under `scripts/eval/` is unchanged and still runs by hand.

Two behavioral differences worth knowing:

- **No `--coder` flag.** It existed because small local coder models cannot
  reliably fabricate valid diff hunk headers, so prompts were routed through the
  newt-coder whole-file plugin. A hosted frontier model does not need it, and
  leaving it on would grade a different code path than users exercise.
- **No informational matrix leg.** The old weekly tracked a general-purpose
  local model non-gating alongside a gating coder model. With one hosted model
  the run is simply gating. Add a matrix with per-leg `continue-on-error` if a
  tracked-only model becomes useful again.

## Running it by hand

```bash
just eval                                   # mock-mode cases, local Ollama
just eval-live                              # live, default model @ localhost
just eval-live qwen2.5-coder:7b             # pick a model
just eval-live llama3.1:8b http://gpu-host:11434 --difficulty L2,L3   # UAT only
```

`--difficulty L1` selects the BAT (smoke) cases; `L2,L3` selects UAT.

For a supervised task that spans restarts and ends in a real pull request,
use the [Newt test drive](newt-testdrive.md). It includes an observer
checklist, failure cases and a dated example.

## When you change CI

Per `CLAUDE.md` "Push Hook Governance": the per-PR jobs in `ci.yml` are mirrored
by `.githooks/pre-push` (`just check` + `just cov-ci`). `eval-hosted.yml` is a
documented parity *exception* (the live tier can't run in a push gate). When you
edit either CI file, re-check the hook/pipeline cross-reference comments.

## The regression register

`docs/testing/regressions.toml` lists each regression an operator saw in a
live run, with the mocked test that guards it on every PR and the
real-resource test that grounds that mock. Both are required: a mocked guard
alone was green while its regression was still live.

`newt-core/tests/regression_register.rs` enforces the register. Every named
test must exist in the embedded source and carry a test attribute. Guards must
be enabled in the unit tier; grounds must use `#[ignore]`. The entry count may
only go up. When a live run shows a regression, fix it, write both tests, add
the entry (and its source to `SOURCES` if new), and raise `REGISTERED`.

The native grep interrupt regression (#3676) has an opt-in filesystem test.
It interrupts a long read, checks that the walker leaves the second file
untouched, then runs another search. Run it from the repository root.

```bash
bash .github/scripts/cargo-test-nonempty.sh \
  --require-test grep_interrupt_stops_the_walk_and_discards_partial_hits \
  -p newt-core --lib grep_interrupt_stops_the_walk_and_discards_partial_hits \
  -- --ignored --test-threads=1
```

The registered Git/HTTP and tmux grounds run single-threaded in the existing
`mcp-import-real.yml` weekly/release workflow, using `--ignored --test-threads=1`.
That lane also runs the hostile-PATH Git approval ground. The cockpit's broader
PTY workflow excludes `a_real_terminal_` so these tmux grounds remain in the
weekly/release tier. They are CI-only exceptions in `.githooks/pre-push`;
per-PR guards capture presenter bytes in memory and inject helper discovery.
The register checker embeds sources with `include_str!`, so it does no runtime
filesystem I/O. It checks names and tier markers, not whether a ground ran.

The fetch broker's ignored real-resource grounds (#3099) run in the same
`mcp-import-real.yml` weekly/release lane with `--test-threads=1`. Linux and macOS
check successful seed/dial/delivery, declined dispatch, hostile-PATH fallback,
and hostile repository URL rewrites. Unfenced negative controls prove the
rewrites are active; confined Git must reject the HTTP and executable transports.
Linux additionally checks an independently locked destination ref.
On macOS, audited pipe/null stdio and an unprivileged Seatbelt launch can supply
the required kernel network witness. Missing backend or witness refuses before
the copy spawns. The per-PR pure policy guards cover both admission and refusal;
dispatch, network-floor and failure-reporting guards also remain in memory.

The Windows global-config ground (#3108) runs in the same workflow's Windows
leg, after the pinned launcher install and NUL/DOS preparation, selected by
exact name with `--ignored --test-threads=1`.

Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 18:51 EST | Date: 2026-12-27
