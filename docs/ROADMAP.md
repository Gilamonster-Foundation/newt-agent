# Newt-Agent — Development Roadmap (Drake-Flight-Sized Steps)

This roadmap breaks v0.x delivery into **small, single-PR steps**. Each step is
sized for one drake flight: one foreman execution, one worker LLM (or small
bake-off), one PR. Steps include their own mocks and tests; nothing in this
roadmap is "implement now, test later."

## Acceptance contract — applies to every step

A step is **only complete** when the resulting PR meets all of:

- [ ] `cargo build --workspace` succeeds.
- [ ] `cargo test --workspace` — all tests pass, including pre-existing ones.
- [ ] `cargo clippy --workspace --all-targets -- -D warnings` — zero warnings.
- [ ] `cargo fmt --all -- --check` — clean.
- [ ] **Coverage ≥ 80% workspace-wide** (measured by `cargo llvm-cov`, gate
      enforced in CI from Step 0.3 onward).
- [ ] PR description includes:
  - "What this PR does" (one paragraph)
  - "Test plan" (bulleted; what tests were added, what coverage was added)
  - "Out of scope" (what this PR deliberately doesn't do)
- [ ] No code without tests. No mocks pulled in without an explicit reason.
- [ ] No new dependency added without justification in the PR body.
- [ ] Push hook installed and passing (`just install-hooks` then `just check`).

## Branch naming

`step-NN.M-short-kebab-name` — e.g., `step-03.1-local-ollama-complete`.
The leading number lets `git branch -l 'step-*' | sort` produce the
roadmap order.

## Mock toolbox (introduced in Step 0.4)

| Need | Crate | Why |
|---|---|---|
| HTTP mocking | `wiremock` | Mock Ollama / vLLM / OpenAI-compatible endpoints |
| Filesystem tests | `tempfile` | Real fs, isolated per test |
| Trait mocking | `mockall` | Mock `InferenceBackend` and similar traits |
| CLI tests | `assert_cmd` + `predicates` | Spawn `newt` binary, assert on stdout/exit |
| Async test ergo | `tokio-test` | `assert_pending!` / `assert_ready!` helpers |
| Snapshot tests | `insta` | TUI render snapshots (used from Phase 13+) |
| Subprocess mocking | local helper crate `tests/common` | Stand-in plugin binaries |

---

# Phase 0 — Infrastructure (4 steps, can run mostly in parallel)

These steps add the scaffolding every later step depends on. **Land Phase 0
before kicking off Phase 1+ drake flights.**

## Step 0.1 — Add justfile + cargo-llvm-cov coverage target

**Branch:** `step-00.1-justfile`
**Touches:** `justfile` (new), `Cargo.toml` (dev-deps optional)
**Implements:**
- `just check` — runs fmt + clippy + test
- `just build`, `just release`, `just test`, `just fmt`, `just lint`
- `just cov` — runs `cargo llvm-cov --workspace --html` and prints summary
- `just cov-ci` — runs `cargo llvm-cov --workspace --lcov --output-path lcov.info --fail-under-lines 80`
- `just install-hooks` — symlinks `.githooks` as `core.hooksPath`
**Tests:** N/A (justfile is config); manually confirm `just check` passes.
**Mocks:** none.
**Out of scope:** CI workflow file (that's Step 0.3).
**Estimated diff:** ~80 lines.

## Step 0.2 — Add .githooks/pre-push + CLAUDE.md

**Branch:** `step-00.2-pre-push-hook`
**Touches:** `.githooks/pre-push` (new, executable), `CLAUDE.md` (new), `AGENTS.md` (new)
**Implements:**
- `.githooks/pre-push` — runs `just check` + `just cov-ci`; mirrors CI
  exactly (comment: `# PIPELINE PARITY: mirrors .github/workflows/ci.yml`).
- `CLAUDE.md` — repo-specific agent instructions (build commands, hook
  install, vi-not-emacs reminder, link to ROADMAP.md).
- `AGENTS.md` — same content for non-Claude agents (or symlink).
**Tests:** Bash-level: `bash .githooks/pre-push` runs successfully.
**Mocks:** none.
**Out of scope:** the CI workflow (Step 0.3).
**Estimated diff:** ~100 lines.

## Step 0.3 — Add .github/workflows/ci.yml with coverage gate

**Branch:** `step-00.3-ci-workflow`
**Touches:** `.github/workflows/ci.yml` (new)
**Implements:**
- Jobs: `lint` (fmt + clippy), `test` (cargo test --workspace),
  `coverage` (cargo llvm-cov, fail if < 80%).
- Runs on PRs to `main` and pushes to `main`.
- Header comment: `# HOOK PARITY: mirrored by .githooks/pre-push`.
- Caches `~/.cargo` and `target/` across runs.
**Tests:** PR itself proves the workflow runs (will be the first run).
**Mocks:** none.
**Out of scope:** release/wheel-build workflow (Phase 11).
**Estimated diff:** ~80 lines.

## Step 0.4 — Add tests/common/ helper crate + dev-dependency wiring

**Branch:** `step-00.4-test-helpers`
**Touches:** `tests/common/Cargo.toml` (new), `tests/common/src/lib.rs` (new),
              root `Cargo.toml` (add to workspace), per-crate `Cargo.toml`
              (`[dev-dependencies] tests-common.workspace = true` where used).
**Implements:**
- `tests-common` crate exposes:
  - `init_tracing()` — installs a test subscriber.
  - `MockBackend` — `InferenceBackend` impl with configurable replies.
  - `tempdir()` — wraps `tempfile::tempdir()`.
  - `mock_plugin_binary(path, replies)` — writes a tiny mock plugin script.
- Add dev-deps to workspace pins: `wiremock = "0.6"`, `tempfile = "3"`,
  `mockall = "0.13"`, `assert_cmd = "2"`, `predicates = "3"`, `tokio-test`,
  `insta = "1"`.
**Tests:** smoke-test the test helpers themselves (round-trip MockBackend).
**Mocks:** N/A (this step IS the mock toolbox).
**Out of scope:** using any of these helpers in real tests yet.
**Estimated diff:** ~150 lines.

---

# Phase 1 — newt-core expansions (3 steps)

## Step 1.1 — Add Config type + TOML loader

**Branch:** `step-01.1-config-toml`
**Touches:** `newt-core/src/config.rs` (new), `newt-core/src/lib.rs`,
              `newt-core/Cargo.toml` (+ `toml`).
**Implements:**
- `Config { backends: Vec<BackendConfig>, providers: Vec<ProviderConfig>, default_tier_order: Vec<Tier> }`.
- `Config::load(path: &Path) -> Result<Self>`.
- `Config::resolve()` — searches `./newt.toml`, `~/.newt/config.toml`,
  `/etc/newt/config.toml`; returns the first hit, or `Config::default()`.
**Tests:** 5+ — defaults, load happy path, missing file → default,
malformed TOML → error, env-var override of search path.
**Mocks:** `tempfile` for fs.
**Estimated diff:** ~180 lines.

## Step 1.2 — Add SessionId newtype (UUID wrapper)

**Branch:** `step-01.2-session-id`
**Touches:** `newt-core/src/session.rs` (new), `newt-core/src/lib.rs`,
              `newt-core/Cargo.toml` (+ `uuid`).
**Implements:** `SessionId(Uuid)` with `new()`, `Display`, `FromStr`, serde
impls.
**Tests:** 4+ — generate, parse roundtrip, display matches input, invalid
parse rejected.
**Mocks:** none.
**Estimated diff:** ~70 lines.

## Step 1.3 — Expand Router with confidence + tier overrides

**Branch:** `step-01.3-router-confidence`
**Touches:** `newt-core/src/router.rs`.
**Implements:**
- `Router::classify_detailed(prompt) -> Classification { tier, confidence, reasons }`.
- `Router::with_override(tier)` — force-tier escape hatch.
- Keep `classify()` as a thin wrapper.
**Tests:** existing 3 stay green + 6 new — confidence bounds, override always
returns its tier, reasons populated.
**Mocks:** none.
**Estimated diff:** ~120 lines.

---

# Phase 2 — newt-inference foundations (4 steps)

## Step 2.1 — Add Message builders + ChatRequest helpers

**Branch:** `step-02.1-message-builders`
**Touches:** `newt-inference/src/backend.rs`.
**Implements:**
- `Message::user("...")`, `Message::system("...")`, `Message::assistant("...")`.
- `ChatRequest::new()` + builder methods `system()`, `user()`, `assistant()`,
  `max_tokens()`.
**Tests:** 5+ — each builder, chaining, max_tokens propagation, serde
roundtrip of ChatRequest.
**Mocks:** none.
**Estimated diff:** ~120 lines.

## Step 2.2 — Add BackendRegistry

**Branch:** `step-02.2-backend-registry`
**Touches:** `newt-inference/src/registry.rs` (new), `newt-inference/src/lib.rs`.
**Implements:**
- `BackendRegistry { entries: Vec<Arc<dyn InferenceBackend>> }`.
- `register(backend)`, `pick(tier)` — returns first that `supports_tier(t)`.
- `names()`, `len()`, `is_empty()`.
**Tests:** 6+ — registration order preserved, pick returns first match, pick
returns `NoBackendForTier` when none, mixed tier support, names list correct.
**Mocks:** `MockBackend` from `tests-common`.
**Estimated diff:** ~150 lines.

## Step 2.3 — Add streaming reply types

**Branch:** `step-02.3-stream-types`
**Touches:** [archived newt-inference/src/stream.rs](https://github.com/Gilamonster-Foundation/newt-agent/blob/64b1da91456ecc9d096e225f33aaa2cdedf437f8/newt-inference/src/stream.rs) (new at this step), `newt-inference/src/lib.rs`.
**Status:** The unused streaming island was retired in Stage D batch 1; it had
no production consumer. The original step is preserved below for history.
**Implements:**
- `ChatChunk { delta: String, model_id: String, is_final: bool }`.
- `ChatStream = Pin<Box<dyn Stream<Item = Result<ChatChunk>> + Send>>`.
- `InferenceBackend::stream()` default method returning
  `not_supported` error (backends override later).
**Tests:** 4+ — chunk roundtrip, default `stream()` returns NotSupported,
collecting a stream of chunks into a `ChatReply` helper works.
**Mocks:** synthetic in-memory stream via `futures::stream::iter`.
**Estimated diff:** ~130 lines.

## Step 2.4 — Add ModelId & audit-trail wiring

**Branch:** `step-02.4-model-id-audit`
**Touches:** `newt-inference/src/backend.rs`, `newt-core/src/lib.rs`.
**Implements:**
- `ModelId(String)` newtype (newt-core).
- Replace string `model_id: String` in `ChatReply` / `BackendInfo` with
  `ModelId`.
- `ChatReply::audit_string()` — formatted "backend=X model_id=Y" line.
**Tests:** 5+ — newtype roundtrip, audit_string format, serde compat.
**Mocks:** none.
**Estimated diff:** ~100 lines.

---

# Phase 3 — LocalOllamaBackend (3 steps)

## Step 3.1 — Implement LocalOllamaBackend.complete()

**Branch:** `step-03.1-local-ollama-complete`
**Touches:** `newt-inference/src/local.rs`, `newt-inference/Cargo.toml`.
**Implements:**
- POST to `<endpoint>/api/chat` with Ollama JSON shape
  `{ model, messages, stream: false }`.
- Parse response; populate `ChatReply { content, model_id }`.
- Map HTTP errors to `NewtError::Backend`.
**Tests:** 6+ using `wiremock` — happy path, non-200, malformed JSON, empty
content, timeout, model_id correctly returned.
**Mocks:** `wiremock::MockServer` for HTTP.
**Estimated diff:** ~180 lines.

## Step 3.2 — Endpoint discovery fallback chain

**Branch:** `step-03.2-ollama-endpoint-discovery`
**Touches:** `newt-inference/src/local.rs`.
**Implements:**
- `LocalOllamaBackend::discover()` — try in order:
  the built-in list, `http://127.0.0.1:11434` only (#3554); cluster and
  LAN endpoints come from configuration. First reachable wins.
- Reachability = HTTP GET `/api/tags` succeeds within 500ms.
**Tests:** 5+ — first wins, fallthrough on 5xx, all-down returns
NoEndpoint error, override via env var, custom list via config.
**Mocks:** multiple `wiremock` servers on random ports.
**Estimated diff:** ~150 lines.

## Step 3.3 — Add timeout + retry-with-backoff

**Branch:** `step-03.3-ollama-retry`
**Touches:** `newt-inference/src/local.rs`, `newt-inference/Cargo.toml`
              (+ `tokio-retry` or hand-rolled).
**Implements:** retry up to 3× on connect-reset / 5xx with 250ms / 500ms /
1000ms backoff. Total timeout cap = 60s. Surface attempts in `tracing`.
**Tests:** 4+ — retries on 503, gives up after N, total cap honored,
non-retryable errors (4xx) don't retry.
**Mocks:** `wiremock` with sequenced response chain.
**Estimated diff:** ~120 lines.

---

# Phase 4 — LocalVllmBackend (2 steps)

## Step 4.1 — Implement LocalVllmBackend.complete()

**Branch:** `step-04.1-local-vllm-complete`
**Touches:** `newt-inference/src/local.rs`.
**Implements:**
- POST to `<endpoint>/v1/chat/completions` with OpenAI-compatible JSON
  `{ model, messages, max_tokens }`.
- Parse `choices[0].message.content` + `model`.
**Tests:** 6+ using `wiremock` — mirror Step 3.1 shape but vLLM-flavored.
**Mocks:** `wiremock`.
**Estimated diff:** ~180 lines.

## Step 4.2 — vLLM list_models + endpoint health

**Branch:** `step-04.2-vllm-list-models`
**Touches:** `newt-inference/src/local.rs`.
**Implements:** `GET /v1/models` → `Vec<ModelInfo>`; used by `newt doctor`.
**Tests:** 4+ — happy path, empty list, server down, malformed JSON.
**Mocks:** `wiremock`.
**Estimated diff:** ~100 lines.

---

# Phase 5 — plugins-protocol library (3 steps)

## Step 5.1 — JSON-RPC frame reader/writer

**Branch:** `step-05.1-jsonrpc-framing`
**Touches:** `plugins-protocol/src/transport.rs` (new),
              `plugins-protocol/src/lib.rs`.
**Implements:**
- Newline-delimited JSON-RPC 2.0 framing over an `AsyncRead` / `AsyncWrite`.
- `read_message()` / `write_message()` helpers.
- Error types for malformed frames.
**Tests:** 6+ — single message, batched, partial reads, malformed JSON,
EOF mid-message, request/response/notification shapes.
**Mocks:** `tokio::io::duplex()` for paired in-memory streams.
**Estimated diff:** ~200 lines.

## Step 5.2 — PluginClient (host-side spawn + RPC)

**Branch:** `step-05.2-plugin-client`
**Touches:** `plugins-protocol/src/client.rs` (new).
**Implements:**
- `PluginClient::spawn(command, env_pass) -> Self`.
- `initialize()`, `list_models()`, `complete(req)`, `shutdown()`.
- Drops the subprocess on `Drop`.
**Tests:** 5+ using a mock plugin binary (small shell script written by
`tests-common::mock_plugin_binary`) — handshake, complete, shutdown, bad
exit code, hanging plugin (timeout).
**Mocks:** real subprocess of a tiny shell script.
**Estimated diff:** ~220 lines.

## Step 5.3 — PluginServer reference SDK (Rust)

**Branch:** `step-05.3-plugin-server-sdk`
**Touches:** `plugins-protocol/src/server.rs` (new),
              `plugins-protocol/examples/echo_plugin.rs` (new).
**Implements:**
- `PluginServer::new(handlers) -> Self`; `run_stdio()` event loop.
- `examples/echo_plugin.rs` — a runnable echo plugin used in tests.
**Tests:** 5+ — round-trip via the echo example using PluginClient.
**Mocks:** uses the echo example as the "real" subprocess.
**Estimated diff:** ~200 lines.

---

# Phase 6 — ProviderPluginBackend (2 steps)

## Step 6.1 — ProviderPluginBackend.complete() over PluginClient

**Branch:** `step-06.1-provider-plugin-backend`
**Touches:** `newt-inference/src/provider_plugin.rs`.
**Implements:** forward `complete()` calls to a `PluginClient`. Plugin
binary path comes from constructor.
**Tests:** 5+ via the echo plugin from Step 5.3 — happy path, plugin
crashed, plugin returned error, unsupported model, model_id propagated.
**Mocks:** echo plugin subprocess.
**Estimated diff:** ~150 lines.

## Step 6.2 — Provider discovery from Config

**Branch:** `step-06.2-provider-discovery`
**Touches:** `newt-inference/src/provider_plugin.rs`, `newt-core/src/config.rs`.
**Implements:** `BackendRegistry::load_from_config(cfg)` — iterates
`cfg.providers`, spawns a `ProviderPluginBackend` for each, registers in
order.
**Tests:** 4+ — empty providers list, single provider, multiple providers,
missing binary surfaces a loud config error (not silent skip).
**Mocks:** mock plugin binaries.
**Estimated diff:** ~140 lines.

---

# Phase 7 — newt-tools (4 steps)

## Step 7.1 — Implement read()

**Branch:** `step-07.1-tools-read`
**Touches:** `newt-tools/src/lib.rs`, split into `read.rs`.
**Implements:** path validation (no `..` escape outside root), UTF-8 read,
size cap (e.g., 5 MiB → ToolError::TooLarge).
**Tests:** 6+ — happy path, missing file, non-UTF-8 bytes, too-large file,
path-escape rejected, empty file.
**Mocks:** `tempfile`.
**Estimated diff:** ~150 lines.

## Step 7.2 — Implement search()

**Branch:** `step-07.2-tools-search`
**Touches:** `newt-tools/src/search.rs` (new), `newt-tools/Cargo.toml`
              (+ `ignore`, `grep-searcher`, `grep-regex`).
**Implements:** ripgrep-style search; respects `.gitignore`; returns
`Vec<Hit { path, line_number, line }>`; result cap (1000 hits).
**Tests:** 6+ — single hit, multiple hits, no hits, .gitignore respected,
binary files skipped, regex syntax errors surfaced.
**Mocks:** `tempfile` populated with a synthetic tree.
**Estimated diff:** ~220 lines.

## Step 7.3 — Implement apply_patch()

**Branch:** `step-07.3-tools-apply-patch`
**Touches:** `newt-tools/src/patch.rs` (new), `newt-tools/Cargo.toml`
              (+ `diffy` or `imara-diff`).
**Implements:** parse unified diff, apply to in-tree files, atomic
write-and-rename per file, surface conflict on context mismatch.
**Tests:** 7+ — single-file patch, multi-file patch, context mismatch
rejected, malformed diff rejected, file-not-found surfaced, atomic
rename verified, partial-apply rolled back on first failure.
**Mocks:** `tempfile`.
**Estimated diff:** ~280 lines.

## Step 7.4 — Implement edit() as single-file patch convenience

**Branch:** `step-07.4-tools-edit`
**Touches:** `newt-tools/src/lib.rs`.
**Implements:** thin wrapper over `apply_patch()` for single-file diffs.
**Tests:** 4+ — round-trip, conflict surfaced, missing path, empty patch.
**Mocks:** `tempfile`.
**Estimated diff:** ~80 lines.

---

# Phase 8 — newt-mcp-server (5 steps)

## Step 8.1 — Stdio JSON-RPC server scaffolding

**Branch:** `step-08.1-mcp-stdio-server`
**Touches:** `newt-mcp-server/src/server.rs` (new), `newt-mcp-server/src/lib.rs`.
**Implements:** reuse `plugins-protocol::transport` (or re-export) for
framing; main event loop reads requests, dispatches to handler trait,
writes replies.
**Tests:** 5+ via `tokio::io::duplex` paired streams — round-trip request,
unknown method → JSON-RPC error, malformed input handled, multiple
requests serially, shutdown on EOF.
**Mocks:** in-memory duplex streams.
**Estimated diff:** ~200 lines.

## Step 8.2 — MCP initialize + tools/list

**Branch:** `step-08.2-mcp-initialize-list`
**Touches:** `newt-mcp-server/src/handlers.rs` (new).
**Implements:** MCP `initialize` handshake, `tools/list` returning the
five tool schemas (with empty `tools/call` placeholder).
**Tests:** 4+ — initialize handshake matches MCP spec version, tools/list
returns five names, schema valid JSON-schema, unknown method errors out.
**Mocks:** in-memory streams.
**Estimated diff:** ~180 lines.

## Step 8.3 — MCP code.read tool

**Branch:** `step-08.3-mcp-code-read`
**Touches:** `newt-mcp-server/src/handlers.rs`.
**Implements:** `tools/call name=code.read` → `newt_tools::read()`; wrap
errors as MCP tool errors.
**Tests:** 5+ — happy path, missing file, non-UTF-8, path-escape, args
schema mismatch surfaces validation error.
**Mocks:** `tempfile` + in-memory streams.
**Estimated diff:** ~120 lines.

## Step 8.4 — MCP code.edit + code.search tools

**Branch:** `step-08.4-mcp-code-edit-search`
**Touches:** `newt-mcp-server/src/handlers.rs`.
**Implements:** `tools/call` for `code.edit` and `code.search` wired to
`newt-tools`.
**Tests:** 6+ — edit happy + conflict, search happy + empty + regex error.
**Mocks:** `tempfile` + in-memory streams.
**Estimated diff:** ~180 lines.

## Step 8.5 — MCP goal.run tool (router + inference)

**Branch:** `step-08.5-mcp-goal-run`
**Touches:** `newt-mcp-server/src/handlers.rs`, `newt-mcp-server/Cargo.toml`.
**Implements:** `tools/call name=goal.run` → classify via Router → pick
backend via Registry → call `.complete()` → return `{ content, model_id }`.
**Tests:** 5+ — happy path with MockBackend, no backend for tier,
override tier respected, propagates errors, model_id reported.
**Mocks:** `MockBackend`.
**Estimated diff:** ~180 lines.

---

# Phase 9 — newt-acp-worker (5 steps)

## Step 9.1 — agent-client-protocol dep + initialize/new_session

**Branch:** `step-09.1-acp-init-newsession`
**Touches:** `newt-acp-worker/Cargo.toml` (+ `agent-client-protocol`),
              `newt-acp-worker/src/lib.rs`, `newt-acp-worker/src/server.rs` (new).
**Implements:** handshake + new_session storing `workspace_path`.
**Tests:** 4+ — handshake echoes capabilities, new_session stores path,
unknown session id surfaces error, second initialize is idempotent.
**Mocks:** in-memory transport via the ACP crate's test helpers (or
duplex streams).
**Estimated diff:** ~200 lines.

## Step 9.2 — set_session_model + per-task model override

**Branch:** `step-09.2-acp-set-session-model`
**Touches:** `newt-acp-worker/src/server.rs`.
**Implements:** map `goal.model` → backend selection, falling through to
Router default when unset.
**Tests:** 4+ — model override picks named backend, missing model
surfaces error, unset model uses Router, model_id reflected in reply.
**Mocks:** `MockBackend` registry.
**Estimated diff:** ~130 lines.

## Step 9.3 — prompt handler → inference

**Branch:** `step-09.3-acp-prompt-inference`
**Touches:** `newt-acp-worker/src/server.rs`.
**Implements:** route `acp.prompt` through Router + Registry; stream
events back to ACP client.
**Tests:** 5+ — happy path streams chunks, stop_reason=end_turn,
stop_reason=max_turns, backend error surfaces ACP error, content roundtrip.
**Mocks:** streaming `MockBackend` from Phase 2.
**Estimated diff:** ~200 lines.

## Step 9.4 — Diff capture + empty-diff crash

**Branch:** `step-09.4-acp-diff-capture`
**Touches:** `newt-acp-worker/src/diff.rs` (new), `newt-acp-worker/Cargo.toml`
              (+ `git2`).
**Implements:** post-prompt `git diff --no-color` of workspace_path;
if empty → exit non-zero with `EmptyDiff` error per
`feedback_empty_diff_is_a_crash`.
**Tests:** 5+ — non-empty diff returned, empty diff → error, untracked
files counted, repo-not-found surfaces error, binary diffs handled.
**Mocks:** `tempfile` initialized as a git repo (`git2`).
**Estimated diff:** ~200 lines.

## Step 9.5 — TaskReply with mandatory model_id

**Branch:** `step-09.5-acp-task-reply`
**Touches:** `newt-acp-worker/src/server.rs`.
**Implements:** emit `TaskReply { content, model_id, diff }`; reject any
code path that would omit `model_id`.
**Tests:** 4+ — model_id present on success, model_id present on failure,
serialization stable, missing model_id = compile error (use type-state
or `#[must_use]`).
**Mocks:** `MockBackend`.
**Estimated diff:** ~120 lines.

## Step 9.6 — newt-eval: agentic runner support + deferred cases

**Branch:** `step-9.6-eval-agentic-runner`
**Touches:** `newt-eval/src/runner.rs`, `newt-eval/cases-deferred/015-agentic-create-file/`,
              `newt-eval/cases-deferred/016-agentic-refactor-fn/`.
**Implements:** Add `agentic_mode: bool` to `RunnerConfig` (+ builder). When set,
`drive_acp` dispatches `agentic_prompt` instead of `prompt`. Write two eval cases
in `cases-deferred/` — these define the acceptance criteria for Step 9.8 before
that implementation exists. Cases stay deferred until the worker exposes the
method (Step 9.8); use the `cases-deferred/` holding pattern already established
by `006-cross-host-rename`.
**Cases:**
- `015-agentic-create-file` — prompt asks the worker to create a new Rust source
  file; evaluators: `diff_nonempty`, `diff_applies`.
- `016-agentic-refactor-fn` — prompt asks for a multi-step extract-function
  refactor; evaluators: `diff_nonempty`, `rust_compiles`.
**Tests:** Unit test `runner_config_agentic_mode_builder` alongside the existing
`config_builders_compose`; no e2e test because the worker doesn't expose
`agentic_prompt` yet — that's intentional.
**Out of scope:** mock responses for the deferred cases (added in Step 9.9).
**Mocks:** none (runner unit tests only).
**Estimated diff:** ~120 lines.

## Step 9.7 — Extract agentic loop to `newt-core::agentic`

**Branch:** `step-9.7-newt-core-agentic`
**Touches:** `newt-core/src/agentic/` (new module), `newt-tui/src/lib.rs`.
**Implements:** Move `ChatCtx`, `chat_complete`, `openai_chat_complete`,
`execute_tool`, and all tool-definition helpers from `newt-tui/src/lib.rs` into
`newt-core/src/agentic/`. Keep `ChatCtx` as the concrete type — do **not**
introduce an `InferenceBackend` trait at this step (YAGNI: there is currently
one implementor). Pub-use the new types from `newt_core` top-level for clean
import paths. `newt-tui` becomes a thin wrapper that constructs a `ChatCtx`
and calls `newt_core::agentic::chat_complete()`.

The wiremock agentic-loop tests travel with the code into
`newt-core/src/agentic/` — this is the majority of the diff. As of #201
they live in two blocks of `newt-tui/src/lib.rs`: the `openai_chat_complete`
suite (~line 5486) and the larger `mod http_loop_tests` (~line 7364, covering
streaming, overflow trim-and-retry, mid-loop trim, empty-summary fallbacks,
and the read-only nudge). Both move; grep for `MockServer::start` to find
them all rather than trusting a line number. No behavioral change; CI green
before and after.
**Tests:** All existing wiremock-based agentic loop tests migrate to
`newt-core/src/agentic/` (Ollama path, OpenAI path, overflow retry,
read-only nudge, cap-exit fallback). Net test count should be unchanged.
Watch the coverage gate: this code is well-tested, so moving it from
`newt-tui` to `newt-core` shifts where the covered lines count but keeps the
workspace total flat — the 80% floor must still clear.
**Out of scope:** `InferenceBackend` trait abstraction (future step when a
second concrete backend exists).
**Mocks:** existing `wiremock` HTTP mocks travel with the tests unchanged.
**Estimated diff:** ~400 lines moved, ~50 lines new glue.

**Shared-loop follow-up — named tool activation:** complete the explicit-search
part of the [tool-exposure design](design/tool-exposure-controller.md).
An exact-name `tool_search` loads a retained schema for the next request;
keyword discovery stays pure and execution keeps its separate permission gate.
Provider-count clipping retains omitted definitions. At the count limit, the
existing controller replaces the oldest optional schema, preserving Kernel
tools and queued activations. Four-wire tests cover loading, refusal, caps,
and reactivation. Adaptive token-budget eviction and persistent use history
remain outside this follow-up.

## Step 9.8 — `agentic_prompt` ACP method + per-session config

**Branch:** `step-9.8-acp-agentic-prompt`
**Touches:** `newt-acp-worker/src/server.rs`, `newt-core/src/agentic/config.rs` (new).
**Implements:**
- `AgenticConfig` struct in `newt-core::agentic` — tunables extracted from
  `ChatCtx` (`max_tool_rounds`, `tool_output_lines`, `mid_loop_trim_threshold`,
  `trim_ratio`, `build_check_cmd`, `num_ctx`, `cap_exit_prompt`,
  `read_only_nudge_prompt`). `impl Default` mirrors existing `ChatCtx` defaults.
- Extend `Session` with `agentic_config: AgenticConfig`.
- Parse optional `"agentic"` block in `new_session` params; per-call overrides
  also accepted in `agentic_prompt` params (same fields, finer-grained).
- Wire `"agentic_prompt"` into the dispatch table; handler calls
  `newt_core::agentic::run_agentic_loop()`, returns `TaskReply` with
  `emission_shape: "agentic_loop"`, plus `tool_rounds` and `exited_via_cap`
  fields in the reply.
- Update capabilities advertisement to include `"agentic_prompt"`.
**Tests:** 5+ ACP handler unit tests with wiremock — happy path produces
non-empty diff, `tool_rounds` is non-zero, unknown session id returns error,
per-call `max_tool_rounds` override is respected, `emission_shape` is
`"agentic_loop"` in the wire reply.
**Out of scope:** streaming progress events (requires ACP protocol extension).
**Mocks:** `wiremock` Ollama stand-in.
**Estimated diff:** ~250 lines.

## Step 9.9 — Promote deferred agentic eval cases to CI

**Branch:** `step-9.9-eval-agentic-cases-promote`
**Touches:** `newt-eval/cases/015-agentic-create-file/`,
              `newt-eval/cases/016-agentic-refactor-fn/`,
              `newt-eval/tests/mock_e2e.rs`.
**Implements:** Add `mock_response` blocks (canned diffs) to the two cases
from Step 9.6. Move them from `cases-deferred/` to `cases/`. Add both to the
`mock_e2e` integration test so they run under `just check`. These become the
ratchet-locked regression gate for `agentic_prompt` behavior.
**Tests:** 2 new mock e2e test cases (one per promoted case). Each drives the
worker with `agentic_mode: true`, verifies `diff_nonempty` and at least one
domain evaluator. Coverage ratchet must not drop.
**Out of scope:** live-mode eval tuning (do that in a follow-on when testing
against a real model).
**Mocks:** wiremock returning the canned diffs from the case fixtures.
**Estimated diff:** ~100 lines.

### Steps 9.6–9.9 are the *exposure* track — related work tracked separately

These four steps make the existing, battle-tested TUI loop reachable from
foreman/ACP and pin its behavior with eval cases. Two adjacent tracks are
deliberately **not** folded in here, to keep each step reviewable:

- **Loop hardening** — once Step 9.7 lands `newt-core::agentic`, that module
  (not `newt-tui`) is the home for robustness work that should benefit both
  the TUI and ACP paths: salvaging `TextMode` tool calls (#214 — models that
  emit tool-call JSON in `content` are detected via `ToolConformance` but
  never dispatched), the fresh-install permissions gap (#215 — a config with
  no `[tui]` block resolves to read-only caveats, which forces advisory drift:
  the agent narrates instead of editing), and surfacing the effective
  `num_ctx` under `NEWT_DEBUG` (#216). All sequenced **after** Step 9.7 so
  they land in the shared module.
- **Model selection** — which local models drive the loop (#217 — pin
  agentic-model tiers in `DgxConfig`: 1-Spark `qwen3-coder:30b`, 2-Spark
  `Qwen3-235B-A22B` / `Qwen3-Coder-480B`) and the DGX/Spark serving tier for
  larger agentic coders (#218 — 2-Spark vLLM tensor-parallel; prereq for the
  Tier-B formations). The eval cases here (9.6/9.9) are model-agnostic by
  design so they gate *loop behavior*, not a specific model. (Supersedes the
  closed #46 model×size matrix.)

---

# Phase 10 — newt-cli polish (11 steps)

## Step 10.1 — newt doctor

**Branch:** `step-10.1-cli-doctor`
**Touches:** `newt-cli/src/doctor.rs` (new), `newt-cli/src/lib.rs`.
**Implements:** for each configured backend: probe (`/api/tags` for
Ollama, `/v1/models` for vLLM, plugin `initialize` for providers); print
table of status + model_id.
**Tests:** 5+ using `assert_cmd` + `wiremock` — all healthy, one down,
plugin missing, no backends, config not found.
**Mocks:** `wiremock`, mock plugin binaries.
**Estimated diff:** ~180 lines.

## Step 10.2 — newt config

**Branch:** `step-10.2-cli-config`
**Touches:** `newt-cli/src/config_cmd.rs` (new).
**Implements:** load Config + print as resolved TOML (with sources noted
in comments).
**Tests:** 4+ — default config, custom file, env var override, malformed
file surfaces error.
**Mocks:** `tempfile`, `assert_cmd`.
**Estimated diff:** ~120 lines.

## Step 10.3 — `--config <path>` global flag

**Branch:** `step-10.3-cli-config-flag`
**Touches:** `newt-cli/src/lib.rs`.
**Implements:** add `-c / --config` global flag; threads through to every
subcommand that needs Config.
**Tests:** 3+ — flag respected, env var fallback, default search order.
**Mocks:** `assert_cmd`.
**Estimated diff:** ~80 lines.

## Step 10.4 — Durable MCP grants and usable blocking dialogs

**Branch:** `step-10.4-mcp-durable-net-grants`
**Issue:** #2237.
**Touches:** `ToolPermissions`, `Config::with_net_host`, the existing MCP HTTP
client and reconnect policy, `PromptPermissionGate`, CLI/TUI MCP setup, and the
shared terminal dialog renderer.
**Implements:** preserve exact `[tui.permissions].net` approvals through
confined launches, `--full-access`, the `full_access` preset, and mixed
wildcard/exact lists. Reuse the existing permission prompt for a missing
startup hostname grant: once for the current server connection, session,
permanent, or deny. Interactive prompting defaults on; explicit-off and
headless runs deny missing grants with actionable diagnostics. Permanent
approval uses the pinned `--config` target or unshadowed operator user config;
otherwise report session-only approval. Reuse the existing config format and
`newt mcp import --grant-net`. Carry explicitly configured names through OAuth
and recovery, bounded by effective capabilities.
Route blocking permission requests through the terminal owner. All rich modal
dialogs use an opaque bordered window that hides the composer, owns input until
resolved, and restores the draft afterward. Show the request and its reason
inside the window. Terminal MCP hostname prompts select `allow_once` by
default, configurable with `[tui.permissions].mcp_net_prompt_default` and
confirmed by Enter. The displayed default must be an offered action; other
permission prompts and web arbitration retain their existing behavior.
Operator `!` commands borrow the foreground terminal from its owner, including
normal terminal settings and real stdio, then restore the editor on completion
or interruption so interactive login commands can read input.
**Tests:** saved-config reload across launch modes; wildcard alone does not
approve private hosts; exact approvals cannot widen an attenuated capability;
mocked connection, OAuth, refresh, and reconnect retain approvals; once,
session, permanent, deny, config-target selection, persistence failure, and
no-prompt behavior. Session and permanent decisions deduplicate shared
hostnames through the existing gate.
Terminal ownership, modal occlusion, wrapped reasons and choices, cancellation,
safe defaults, and draft restoration are covered through the shared renderer
and real-terminal acceptance tests. Real foreground-child tests cover typed
input, interrupt, EOF, the next editor input, and exact terminal restoration.
**Mocks:** existing in-memory transport, resolver, config-edit, and permission
prompt seams. Real-resource checks ground persistence and HTTP behavior.
**Out of scope:** new permission storage, wildcard approval of private hosts,
changed DNS/TLS/redirect/metadata checks, OAuth registration repair, separate
authentication-host prompts, and blanket approval of runtime tool calls.

**Import acceptance follow-up:** `--merge --grant-net` with every selected
server skipped leaves an absent authoritative config absent. Preserve the
existing compare-before-replace transaction when a server is adopted. The
composed import/recovery fixture approves only its exact remote tool under
unchanged baseline caveats, asserts one approval, and retains its three-tool,
zero-shell sequence. The symlink fixture checks each original line exactly
once while allowing the TOML editor to keep a trailing comment at EOF.

Model: GPT-6 | Harness: Codex CLI v0.154.0 | Operator: S Hartsock | Time: 01:24 EDT | Date: 2026-09-18

## Step 10.5 — Settings-led themes and responsive cockpit input

**Branch:** `step-10.5-settings-thinking-input`
**Touches:** the existing settings help, theme editor and preference overlay,
reasoning notices, and cockpit transcript/input paths.
**Implements:** make `/settings` the documented primary entry point for Session,
Permissions, Audit, Backends, and Themes, retaining direct commands as shortcuts.
Preview and apply independent thinking and response styles. Carry reasoning
styles across paragraphs and closing labels; preserve unrelated saved styles
under environment overrides. Drain already-parsed input events even when stdin
has no new bytes, preserving exclusive input ownership and bounded polling.
**Tests:** theme preview buffers, independent role styles, saved-theme overlay,
ANSI paragraph/reset cases, and command-help coverage. Real PTY tests ground
themed reasoning/reply output and buffered paste, Enter, interrupt, and closure.
**Out of scope:** terminal font/cursor controls, additional settings categories,
backend discovery redesign, and external multiplexer transport changes.

## Step 10.6 — Review and remember session permissions

**Branch:** `step-10.6-session-permission-workflow`
**Touches:** the existing Permissions settings panel, terminal permission gate,
configuration writer, exact-file capability handles, and denial recovery hints;
adds the signed, encrypted durable-grant store using existing content-addressing,
operator signing keys, encryption identities, and atomic filesystem writes.
**Implements:** `/settings` → Permissions (OCAP) reviews the actual session
allows and offers one explicit, default-cancel confirmation to make the entire
snapshot permanent. Keep all six capability kinds and targets exact, bind the
record to the canonical workspace, and update the cache only after verified
persistence. Preserve denial, danger, preset, and delegation checks. Terminal
approval defaults to Allow once; the operator may save Deny instead. Neither
the default nor terminal closure grants standing authority. Repair exact-file
read/write grants without broadening sibling access. Report structured shell
denials with the correct capability and target, and explain workspace-only
`find` limits before opening an ineffective permission dialog.
**Tests:** confirmed/cancelled/closed promotion, six-kind snapshots, denial and
ceiling precedence, default configuration, signature/encryption verification,
key loss, workspace isolation, atomic concurrent merge, and bounded decoding.
Real filesystem tests ground ciphertext-only storage and exact-file grants,
including sibling refusal, link replacement, and retained shrink checks.
**Out of scope:** automatic promotion, new ambient authority, headless approval,
cryptographic primitives, remote key distribution, anti-rollback storage,
live cross-process revocation, broader `find` roots, and MCP lifecycle changes.

## Step 10.7 — MCP management and task-driven tool access

**Branch:** `step-10.7-mcp-management`
**Touches:** existing MCP discovery/client lifecycle, settings panels, terminal
handoff, tool discovery, and persona guidance.
**Implements:** `/settings → MCP` and `/mcp` open the same grouped manager.
Inspect a server, its tools, descriptions, and parameter schemas. Show source
conflicts, connection status, authentication, and tool counts. Login through
existing OAuth or an explicitly configured trusted native login command;
reconnect after success so the new child reads refreshed credentials. Reuse
boxed panels, arrow navigation, Enter, and Esc back one level, retaining focus.
Persona metadata steers preferences without hiding tools, denying actions, or
minting grants. Evidence turns discover connected MCP tools and obtain explicit
OCAP permission before dispatch. Plan restrictions and inherited authority
ceilings remain enforced. Reuse tool search and deferred-schema promotion.
**Tests:** discovery precedence/conflicts, trusted login configuration, nested
navigation and focus, permission-gated tool discovery/dispatch, exact argv,
success-only reconnect, stale catalog removal, and cancellation. Real local
HTTP and PTY checks ground connection lifecycle and terminal ownership.
**Out of scope:** copying another client's credentials, granting authority from
server annotations or tool names, arbitrary tool invocation as a connection
test, and replacing the existing OCAP or modal framework.

## Step 10.9 — Operator-directed workflow recovery

**Branch:** `step-10.9-operator-workflow-recovery`
**Touches:** existing plan reminders, workflow recovery, narration classification and guidance,
verification eligibility, file-tool schemas, and final path annotations.
**Implements:** treat saved plans and harness reminders as advisory working
state. Honor newer operator corrections and explicit stop or report-only
requests. For an observed capability or environment blocker, permit an exact
permission request when available or an already-authorized alternative;
otherwise report the remaining blocker. Respect operator refusals and retain
the existing permission, cancellation, and round-budget boundaries. Reuse the
bounded workspace snapshot to omit unrelated inferred checks for unchanged
workspaces; preserve explicit and attempted checks, failed-check recovery, and
conservative handling of unknown state.
After a confirmed built-in permission grant, release cached capability failures
and typed failed native shell/lifecycle executions so the original operation can
pass through its authority gate again. A native receipt permits re-evaluation
without inferring a permission-related cause from stderr. Preserve untyped and
other-tool failure suppression and executed-failure history; a refusal or an
unavailable operator must not release the memo.
Refresh standing session and verified durable grants before confined shell or
lifecycle execution so the next call in the same turn receives them. Preserve
the caller's baseline while adding approved grants. Retain preset, delegation,
denial, and private-frame boundaries without consuming
pending allow-once grants.
Describe absolute file paths accurately and distinguish missing workspace files
from external references the claim checker does not inspect.
Reduce narration false positives from common report words while preserving
configured promises and close paraphrases. Apply operator-precedence guidance
to configured narration directions on every existing rescue path.
**Tests:** existing prompt and workflow-state regressions, mid-turn steering
over a real local HTTP connection, and narration guidance on all four provider
wire formats. Real external-report and source-change controls cover verification
eligibility on the same wires. Preserve no-cosmetic-edit and no-false-completion
controls. Ground external path annotations with real files and retain the
resolver boundary, learned bases, and shared display limit.
Exercise a narration-to-real-tool-to-report recovery and a genuine remaining
promise under the same unchanged rescue cap.
Ground permission-retry cache invalidation with real tool dispatch against a
regular file, retaining its actual not-a-directory error after authorization.
Ground standing-grant refresh with a real confined native child: denied read,
typed execution receipt, exact session approval, repeat-guard release, same-turn
successful read, and sibling refusal. Keep
allow-once, narrower-caller-baseline, preset/delegation, denial, and private-frame
refusal controls.
**Out of scope:** new authority or persisted records, permission-policy changes,
automatic plan replacement, document-only classification within the workspace,
new symlink-isolation semantics, automatic native-child denial observation or
one-shot filesystem grant consumption, and claims that guidance guarantees model
obedience or proves external edits occurred.

---

## Step 10.10 — Exact executable grants

**Branch:** `step-10.10-exact-executable-grants`
**Touches:** existing shell denial prompts, one-shot permission storage,
CLI executable-directory scanning, and their regression tests.
**Implements:** preserve the requested executable path through approval and
retry. A full-path grant must not authorize a different same-named executable.
Session and pending one-shot caches require the identical approved target;
a bare name cannot suppress a separate decision for an absolute path.
Keep intentionally bare system-command grants and existing bare-name denials.
`--venv` and `--exec-path` retain absolute executable paths for kernel projection.
**Tests:** exact prompt and recovery targets, immediate and proactive allow-once,
same-name negative controls, saved denials, executable scans and venv symlinks.
Check exact minted authority, session reuse, and pending-grant preservation
when a different target is denied.
A real Seatbelt subprocess test grounds the permission-to-execution path with
a harmless temporary executable outside trusted system directories.
**Out of scope:** ambient PATH resolution, broader exec or filesystem presets,
sticky interpreter approval, and changes to sandbox enforcement.

Model: GPT-6 | Harness: Codex CLI v0.154.0 | Operator: S Hartsock | Time: 22:06 EDT | Date: 2026-09-17

Model: GPT-6 | Harness: Codex CLI v0.154.0 | Operator: S Hartsock | Time: 02:02 EDT | Date: 2026-09-18

---

## Step 10.11 — One-shot native filesystem declarations

**Branch:** `step-10.11-native-once-filesystem`
**Touches:** existing command schema, permission gate, confined dispatch,
Frame wrapper, terminal permission state, and their tests.
**Implements:** optional absolute-path `fs_read` and `fs_write` declarations on
`run_command`. Validate the whole declaration before consuming approvals.
Reuse exact pending one-shot filesystem grants only for declared targets,
or prompt with command context for missing authority. Keep additions local to
one invocation through later executable and network decisions, preserving the
caller baseline, existing denial/preset/delegation checks, and Frame validation.
Refuse incomplete returned authority before starting or retrying a child.
**Tests:** real confined read/write copies, unrelated-call retention, exact
targets and sibling refusal, later loss of one-shot authority, malformed
declarations, baseline and ceiling controls, and real no-spawn canaries for
Frame exposure and incomplete returned authority. Retain shared permission
acknowledgement and repeat-cache recognition.
**Out of scope:** automatic native-denial observation, inferred filesystem
targets, command-history binding, lifecycle declarations, new persistent
records or sandbox implementations, and rollback of consumed one-shot grants
when a later operator decision refuses the invocation.

---

## Step 10.12 — Child timezone inheritance

**Branch:** `step-10.12-child-timezone`
**Touches:** existing shell and stdio MCP environment defaults and regression
tests, with the real subprocess cases in the weekly/release integration lane.
**Implements:** pass the parent's explicit `TZ` through the existing closed
allowlists on every platform. Preserve absent versus empty values, shell
allowlist customization, and MCP server overrides without granting file access.
**Tests:** default membership, named/POSIX/empty/unset values, operator opt-out,
secret isolation, real confined shell descendants, and real stdio MCP children.
The composed CI gate also isolates the existing headless prompt-counter
witness in a bounded subprocess, so unrelated permission tests cannot change
its process-wide counter. Its policy and no-construction assertions remain.
**Out of scope:** timezone parsing or normalization, OS timezone policy owned
by Bridle, Windows AppContainer runtime proof (agent-bridle#387), and micro-VM
timezone materialization (agent-bridle#388).

Model: GPT-6 | Harness: Codex CLI v0.154.0 | Operator: S Hartsock | Time: 05:48 EDT | Date: 2026-09-18

---

# Phase 11 — Distribution (3 steps)

## Step 11.1 — pyproject.toml for newt-agent wheel (maturin)

**Branch:** `step-11.1-pyproject-cli`
**Touches:** `pyproject.toml` (new), `python/newt_agent/__init__.py` (new).
**Implements:** maturin `bindings = "bin"` config publishing `newt` on
PATH; thin `python -m newt_agent` re-entry.
**Tests:** local `maturin develop --release` succeeds and `newt --help`
works inside the venv. Add a `pytest` smoke under `tests/python/`.
**Mocks:** none.
**Estimated diff:** ~80 lines.

## Step 11.2 — pyproject.toml for newt-mcp-server wheel

**Branch:** `step-11.2-pyproject-mcp`
**Touches:** `newt-mcp-server/pyproject.toml` (new),
              `newt-mcp-server/python/newt_mcp_server/__init__.py` (new).
**Implements:** identical pattern, separate wheel so IDEs can install just
the MCP server.
**Tests:** smoke-test wheel install + `newt-mcp-server --help`.
**Mocks:** none.
**Estimated diff:** ~80 lines.

## Step 11.3 — Release workflow (wheels on tag)

**Branch:** `step-11.3-release-workflow`
**Touches:** `.github/workflows/release.yml` (new).
**Implements:** triggered by `v*` tag; builds wheels for linux+mac+windows
via `maturin build`; publishes to PyPI; uploads sdist + binaries as
release assets.
**Tests:** workflow itself acts as the test on first tag push.
**Mocks:** none.
**Estimated diff:** ~120 lines.

## Step 11.4 — npm installer (`@gilamonster` shim) — **first npm release: 0.8.0**

**PR:** [#1222 — feat(npm): newt-agent npm installer](https://github.com/Gilamonster-Foundation/newt-agent/pull/1222)
(un-drafted 2026-09-14; merging ahead of the 0.8.0 tag).
**Touches:** `npm/` (shim package that installs the `newt` + `newt-mcp-server`
binaries via npm).
**Implements:** `npm i -g @gilamonster/newt`-style install that fetches the
platform binary, as a third distribution channel alongside crates.io and PyPI.

**Release decision (recorded 2026-07-17, amended 2026-09-14):** the **first
npm publish ships with the `0.8.0` release** — not before. The hold is no longer
the PR's draft state: the code merges ahead of the tag, and the npm lane in
`release.yml` is tag-gated (`npm-preflight` requires a `v<semver>` tag equal to
the workspace version; anything else — including the `rcN` tags — skips only
the npm publication, never the binaries). The maintainer lifted the draft on
2026-09-14.

**Tests:** install smoke on linux/mac/windows resolves the right binary;
`newt --version` matches the published tag.
**Mocks:** none (packaging step).
**Estimated diff:** ~150 lines.

---

# Phase 12 — Reference provider plugin (3 steps, separate sub-tree)

These live under `providers/openai/` in the same workspace but are **never**
default-built and are published as separate crates/wheels.

## Step 12.1 — providers/openai crate skeleton

**Branch:** `step-12.1-provider-openai-skeleton`
**Touches:** `providers/openai/Cargo.toml` (new),
              `providers/openai/src/main.rs` (new),
              root `Cargo.toml` (add `providers/openai` to members).
**Implements:** binary `newt-provider-openai` linking `plugins-protocol::PluginServer`; stubs that bail.
**Tests:** smoke test that the binary starts and answers `initialize`.
**Mocks:** PluginClient drives the real binary.
**Estimated diff:** ~120 lines.

## Step 12.2 — OpenAI HTTP client

**Branch:** `step-12.2-provider-openai-http`
**Touches:** `providers/openai/src/client.rs` (new).
**Implements:** POST `/v1/chat/completions` to `OPENAI_API_KEY`-authed
endpoint; map errors.
**Tests:** 6+ with `wiremock` against the OpenAI API shape.
**Mocks:** `wiremock`.
**Estimated diff:** ~200 lines.

## Step 12.3 — providers/openai pyproject + PyPI wiring

**Branch:** `step-12.3-provider-openai-pyproject`
**Touches:** `providers/openai/pyproject.toml` (new).
**Implements:** `pip install newt-provider-openai` installs the binary on
PATH. Release workflow extended to publish this wheel.
**Tests:** maturin develop smoke, plus an end-to-end test that Newt
discovers the plugin from a test config and round-trips a chat through
a wiremocked OpenAI endpoint.
**Mocks:** `wiremock` + tempfile config.
**Estimated diff:** ~100 lines.

---

# Phase 13 — Reuse NewtUI in the rich terminal surface

The rich panels now have pure key-dispatch tests and terminal acceptance
coverage. Adopt [NewtUI](https://github.com/Gilamonster-Foundation/newtui)
incrementally, retaining Newt's terminal ownership, settings vocabulary and
mutation paths. Each step replaces one shared seam before moving a component.

## Step 13.1 — Shared panel key and close vocabulary

**Status:** in progress.

**What:** `newt-tui::panel` re-exports `newtui::{Key, Flow}` and deletes its
local enums. Crossterm decoding, `Screen`, raw-mode guards and the
`SurfaceRequest::Panel` window stay in Newt. Unmapped keys still reach panels
as `Key::Other`, including the backend confirmation's decline-on-any-other-key
behavior. The dependency is enabled only by `rich-tui`, without NewtUI's
renderer feature.

**Dependency:** NewtUI 0.1.0 is not on crates.io yet. An immutable Git revision
plus a version requirement follows the existing `precedence-ladder` approach.
Publishing `newt-tui` waits for NewtUI's registry release; replace the Git pin
with that release in the uptake PR. No sibling checkout is required to build.

**Tests:** direct NewtUI type-identity and crossterm mapping regressions, existing
panel dispatch and confirmation tests, rich/lean feature checks, and the
workspace acceptance contract. Existing panel terminal-ownership and raw-mode
acceptance tests remain the proof for the unchanged driver.

**Out of scope:** settings state-machine adoption, renderer or layout changes,
new bindings, and tool-edit diff presentation. Those are subsequent slices.

## Step 13.2 — Observed file changes in tool results

**Status:** in progress.

**What:** `write_file`, `edit_file`, and `delete_file` return NewtUI's shared
file-change text through the existing String result. Diffy computes the delta
between an authorized UTF-8 preimage observed immediately before the operation
and its verified postimage. Each edit has its own local preimage; the existing
first-write `WriteLedger` and tool observation/spill records keep their current
meaning. Capture follows confirmation, and post-write verification precedes
the arbitrary build-check command, so a failed build retains the tool's change.

Unreadable, denied, non-UTF-8, or final-symlink preimages are explicitly
unavailable and never become an absent-file creation claim. Detected stale
edits and mismatched or partial writes do not report the requested patch as
successful; safely observed partial changes remain visible with the error.
Linux capture uses the existing object-bound filesystem capability. The
non-Linux physical containment check is diagnostic and is not atomic with the
open; this step does not claim to close that existing platform limitation.
Receipt capture is limited to 1 MiB per version. Diffy receives at most 32,768
lines across both versions, and the middle left after accounting for identical
leading and trailing lines must fit within 256 KiB per side and 4096 lines
combined. Diffy still sees both complete versions so hunk coordinates and
context are preserved. Rendered hunks have a separate 640 KiB budget.
Exceeding a budget leaves the receipt unavailable without a truncated patch;
the underlying file operation remains allowed.
Canonical results preserve source bytes. Terminal display uses the established
untrusted-text neutralizer plus visible tab markers through the existing result
override; an explicit notice identifies an escaped display as unsuitable for
raw patch application. Write previews use the same visible-control treatment.

**Retention:** durable tool observations keep their existing disclosure and
secret-redaction policies. The separate session-only `/spill` archive applies
terminal sanitization and entry/byte limits; it does not promise secret
redaction. These retained projections are review evidence, not a byte-exact
patch export or a replacement for original snapshots.

**Tests:** separate pure formatter round trips and real-file tool regressions
cover immediate create/edit/delete history, confirmation timing, build-check
failure, unavailable preimages, special files, and observed postconditions.
Captured terminal output also witnesses ESC, OSC 8/52, carriage returns, and
tabs becoming visible markers while the returned canonical patch stays intact.
Linux's workspace CI test lane also runs `fs_cap_object_bound`, including
regular-file containment, final-link policy, and a deadline-bounded FIFO witness;
macOS validation alone does not establish `openat2` behavior.

**Dependency:** advance the immutable NewtUI 0.1.0 Git pin to the merged diff
model/text implementation; keep renderer features off in `newt-core`.

**Out of scope:** a new persistence schema or snapshot journal, permission
dialogs with diff previews, shell/Git change discovery, a ratatui viewport,
and settings state-machine adoption.
The existing tool-result scrollback and spill view show the fenced diff as text;
syntax-colored cells and rich diff interaction follow in a later slice.

## Step 13.3 — Rich file-change cells in scrollback and the completed viewport

**Status:** in progress.

**What:** a file operation passes its already captured change and original
versions as one ephemeral presentation hint. The display validates the exact
receipt byte range against the raw result before replacing it with NewtUI's
safe numbered source cells. Outcome text, build failures and display notices
remain visible. Plain output and unrelated display overrides retain their
existing text path; the hint is consumed once.

The rich surface adds syntax foregrounds from the existing full-file Syntect
parser while keeping NewtUI's added/removed backgrounds. Original source is
used only to find foreground positions; every displayed source character comes
from NewtUI's safe glyph runs. Source and header substitutions are identified,
and the rendered view is not a raw patch. The existing theme vocabulary adds
`added`, `removed`, `added-background`, and `removed-background` overrides.

Static rows commit before the completed spill viewport. The live view uses the
same SpillView navigation and terminal ownership, with source-line indices for
styling and a fresh projection on resize. Erase accounting keeps plain cells;
ANSI styling is serialized only at the terminal writer. The raw tool String,
durable observations, and bounded text `/spill` archive retain their roles.

**Dependency:** use immutable NewtUI 0.1.0 revision
`b7ce8ee02b30616d8621dfdab05c84645e0edf9f`, whose source spans map Unicode
scalar positions to safe output cells. No NewtUI renderer feature or Ratatui
upgrade is needed. `rich-tui` enables the existing `newt-core/markdown-syntect`
feature, adding its syntax/theme assets and build cost; the lean tier remains
without that optional dependency.

**Tests:** pure source-span and full-file syntax contracts, byte-equal Markdown
comparison, real file-tool and ToolDisplay handoffs, bounded static excerpts,
completed-view resize and cleanup, and the existing terminal acceptance tier.

**Out of scope:** typed retained snapshots, full inspection and exact patch
export, permission previews, shell/Git change discovery, and Mermaid renderer
or settings state-machine adoption. Those remain subsequent functional slices.

## Step 13.4 — Operator inspection of retained output and pending requests

**Branch:** `step-13.4-spill-inspection` · **Issue:** #2444.

**What:** F4 opens the existing bounded session archive from the rich cockpit,
including during a turn. A shared read-only text viewer supports search and
horizontal scrolling. Pending interactions expose their original prompt text
through the same viewer without answering the request or losing the draft.

**Tests:** archive snapshots and eviction, key dispatch and search, plus real
terminal checks for input ownership, draft preservation and non-approval.

**Out of scope:** mouse activation of native scrollback, immutable interpreter
payloads bound to OCAP grants, expired-output recovery and exact patch export.

---

# Phase 14 - `newt dgx` command suite (9 steps)

Native NVIDIA DGX / Ollama endpoint management, ported from the hermes-agent
`hermes dgx` plugin (NousResearch/hermes-agent#28009) and retargeted to newt's
Rust surface. Unlike hermes (a Python plugin loaded via `plugin.yaml`), this is
a built-in `newt dgx` subcommand group plus a DGX-aware backend - newt is
opinionated and single-binary, not plugin-extensible. Reuses the already-landed
`Config`, `LocalOllamaBackend` / `LocalVllmBackend`, `Router`, and
`BackendRegistry`. No new third-party crates: ssh / rsync / nvidia-smi are
external binaries invoked through a mockable `CommandRunner` trait.

**No leaky defaults:** the `[dgx]` config table and every `NEWT_DGX_*` env var
default to unset; an unconfigured install never contacts a DGX host.

**Sequence:** 14.1 -> 14.2 -> {14.3, 14.5} -> 14.4 -> 14.6 -> 14.7 -> 14.8 -> 14.9.

## Step 14.1 - dgx config model + endpoint resolution

**Branch:** `step-14.1-dgx-config`
**Touches:** `newt-core/src/dgx.rs` (new), `newt-core/src/lib.rs`,
              `newt-core/src/config.rs`, `newt-core/src/error.rs`.
**Implements:** `DgxConfig` / `DgxNode` / `DgxFormation` / `EndpointKind`;
optional `Config.dgx` (`[dgx]`), back-compatible with dgx-less configs;
endpoint resolution (per-flavor URL env var -> node URL -> `NEWT_DGX_HOST`
host+port synthesis for ollama/vllm); `active_node`, `resolve_endpoint[_for]`,
`resolve_active_model`, `ssh_host`, `ssh_user`, `home_template()`;
`DgxNotConfigured` error wired into `NewtError`. Injectable env (`*_with`) for
deterministic tests.
**Tests:** 24+ - kind parse/serde, node accessor, active-node selection,
resolution precedence, model/ssh chains, home-template + TOML round-trip.
**Mocks:** none (pure data + injected env closures).
**Out of scope:** any CLI surface; Python bindings for the dgx types.
**Estimated diff:** ~560 lines.

## Step 14.2 - `newt dgx` skeleton + `route`

**Branch:** `step-14.2-dgx-cli-route`
**Touches:** `newt-cli/src/dgx/mod.rs` (new), `newt-cli/src/lib.rs`.
**Implements:** nested `Command::Dgx { cmd: DgxCmd }` clap group + dispatch;
`newt dgx route "<task>"` (and `use --for`) reusing `newt_core::Router`
to classify a tier and recommend a formation.
**Tests:** 5+ (`assert_cmd`) - each tier classifies, recommendation output,
unknown-formation handling.
**Out of scope:** network probes, config writes.
**Estimated diff:** ~220 lines.

## Step 14.3 - read-only probes: `status` / `models` / `doctor`

**Branch:** `step-14.3-dgx-probes`
**Touches:** `newt-cli/src/dgx/`, reuse `newt-inference` Ollama/vLLM clients.
**Implements:** `models` (Ollama `/api/tags` + vLLM `/v1/models`), `status`
(endpoint health + `/api/ps` + GPU mem via `CommandRunner`), `dgx doctor`
(probe each configured flavor; surface the local-TLD DNS note).
**Tests:** 8+ (`wiremock`, incl. HTTPS endpoints; mock `CommandRunner`) -
degrades gracefully when no `ssh_host` is set.
**Out of scope:** config mutation, SSH file transfer.
**Estimated diff:** ~320 lines.

## Step 14.4 - config-mutating: `setup` / `use` / `endpoint` / `formation` / `node`

**Branch:** `step-14.4-dgx-config-cmds`
**Touches:** `newt-cli/src/dgx/`, `newt-core/src/dgx.rs` (atomic save helper).
**Implements:** interactive `setup` (offers `home_template`); `use <model>` /
`use --for`; `endpoint <kind>`; `formation [--list]`; `node add/list/use`.
Atomic write to `~/.newt/config.toml`; non-interactive flags for tests.
**Tests:** 8+ (`tempfile` + `assert_cmd`).
**Out of scope:** SSH, nim.
**Estimated diff:** ~360 lines.

## Step 14.5 - Ollama lifecycle: `pull` / `rm` / `ps`

**Branch:** `step-14.5-dgx-ollama-lifecycle`
**Touches:** `newt-cli/src/dgx/`, `newt-inference` (pull/delete helpers).
**Implements:** `pull` (`/api/pull`, stream progress to stderr), `rm`
(`/api/delete`), `ps` (`/api/ps`).
**Tests:** 5+ (`wiremock`, streaming body).
**Out of scope:** vLLM model management.
**Estimated diff:** ~240 lines.

## Step 14.6 - SSH ops: `run` / `push` + `watch`

**Branch:** `step-14.6-dgx-ssh`
**Touches:** `newt-cli/src/dgx/`, new `CommandRunner` trait.
**Implements:** `run "<cmd>"` (ssh), `push <local> <remote>` (rsync),
`watch` (periodic nvidia-smi refresh). All shelled out via `CommandRunner`,
mocked in tests so no live DGX is required.
**Tests:** 6+ (`mockall`) - arg construction, exit-code propagation,
missing-host error path.
**Out of scope:** interactive SSH sessions.
**Estimated diff:** ~280 lines.

## Step 14.7 - `nim list` / `nim deploy`

**Branch:** `step-14.7-dgx-nim`
**Touches:** `newt-cli/src/dgx/nim.rs` (new), vendored NIM catalog JSON.
**Implements:** `nim list` (catalog) and `nim deploy <model>` (emit a
Kubernetes manifest to stdout).
**Tests:** 5+ (`insta` snapshots of emitted manifests).
**Out of scope:** applying manifests to a cluster.
**Estimated diff:** ~260 lines.

## Step 14.8 - MCP agent tools

**Branch:** `step-14.8-dgx-mcp-tools`
**Touches:** `newt-mcp-server/src/handlers.rs`.
**Implements:** `dgx_gpu_status`, `dgx_run`, `dgx_pull_model` exposed via
`tools/list` + `tools/call`, delegating to the dgx module.
**Tests:** 5+ (in-memory duplex transport + mock `CommandRunner`).
**Out of scope:** non-dgx MCP tools.
**Estimated diff:** ~220 lines.

## Step 14.9 - docs

**Branch:** `step-14.9-dgx-docs`
**Touches:** `README.md`, `docs/`.
**Implements:** DGX section, topology table, local-TLD DNS
caveat, example `newt.toml`.
**Tests:** `documentation-audit` pass; no code.
**Out of scope:** n/a.
**Estimated diff:** ~120 lines.

---

# Phase 15 — Role Profiles (persona → tools + caveats + model)

> **PROPOSED — pending roadmap-owner placement.** This phase promotes newt's
> "persona" from a prompt-only system-prompt overlay into a *role profile* that
> also carries a toolset, an agent-bridle capability (caveat) profile, and
> backend/router policy (model/tier). It is the seam the one-airframe-many-roles
> topology (dragon-rider orchestrator, wing-commander arbiter, worker) depends
> on. Step 15.1 lands the type + parser + TUI reporting; everything that *acts*
> on a profile (enforcement, routing, authority minting) is sequenced as
> explicit follow-on steps below. The natural home for the profile-driven config
> at the worker/ACP entry points is Step 9.8's `AgenticConfig` — see the note in
> Step 15.1's out-of-scope list.

## Step 16 — session tabs (#1669) — the PR-A → PR-D train

**ADR (normative):** `docs/decisions/session_tabs.md`. Treat it, and especially
its state-transition table, as the acceptance contract for every slice here.

### 16.1 — tab model + `/tab` text engine — **LANDED**

`a2018bf3` (#1695) + `052de84e` (#1706). Session multiplexing works **via text
today**, zero pixels changed: `/tab`, `/tab new`, `/tab <n>`,
`/tab next|prev`, `/tab close [n]`, `/tab move <a> <b>`,
`/tab rename [n] <title>`, `/tab retry`.

What later slices may rely on:

```
one process
  -> N stable SessionIds, one per open tab
  -> exactly ONE active session owns the TERMINAL
one conversation -> at most one open tab
```

> **Corrected by the #1717/#1718 execution-topology train.** This said "owns
> the synchronous REPL" when written, and that is no longer true: #1718 moved
> session execution off the terminal thread, so the REPL is not synchronous
> and a session no longer owns it. What a session owns is the *terminal* —
> keyboard, editor, status, bar, permission UI — while its own execution runs
> on a session thread beneath. Later slices depend on the corrected form, not
> the original: a bar that renders while a turn runs is only possible because
> the terminal is no longer parked inside one.
>
> The ownership rule the rest of Step 16 is written against is:
>
> ```
> the terminal owns interaction
> a session owns execution
> a turn owns mutable execution context   (SessionId binding, psyche snapshot)
> ```
>
> The third line is load-bearing and was got wrong once already: binding
> either the active `SessionId` or the psyche snapshot for a session's
> lifetime freezes them across `/tab` switches and dial changes respectively.
> See `newt-tui/src/session_worker.rs`.

- Five authoritative operations: `create_fresh_tab`, `activate_tab`,
  `adopt_conversation`, `close_tab`, `exit_release_all` — all in
  `newt-tui/src/tab_switch.rs` over the pure model in `newt-tui/src/tabs.rs`.
- **`activate = baseline ⊕ pin`, history-independent**; `/resume` = sparse
  overlay. The two verbs are deliberately NOT merged.
- **Restore is a transaction**: `prepare_conversation_restore` (every fallible
  read, zero mutation) then `commit_conversation_restore`, which takes a
  `CommitContext` carrying **no store handles** — a fallible read on the apply
  path does not compile.
- **`TransitionOutcome { url_changed, degraded }`** is returned by every
  tab-activating operation. Consumers READ `degraded`; never infer it.
- **Rowless tabs** own a `FreshSeed` until their row materializes; `/tab new`
  creates **no ghost `/resume` row**.
- Close = **release-without-end**; exit flushes then releases all claims.

### 16.2 — bar render (PR-B)

**Branch:** `step-16.2-tab-bar` · depends: 16.1 · `risk:low` candidate
**Touches:** `newt-tui/src/rich_input.rs`, `newt-tui/src/chat.rs` (loop-head
call site only).
**Implements:** `InputSurface::set_tabs` (default no-op); `RichStatus.tabs`;
the bottom bar row + ≥2-tab visibility rule + height budget + the
`want.min(term_rows)` clamp; `layout_tab_cells`; label freshness via the shared
`tab_label(store, id)` (computed fresh per redraw, never stored) and the
throttled pending-inject badge; loop-head `set_tabs` beside
`set_runtime_context`. A degraded tab shows `!pin`, read from
`TabState::pin_degraded`.
**Tests:** pure layout / truncation / active-cell windowing; height math; the
**single-tab zero-row invariant (byte-identical frame)**. Lean untouched.
**Deliverable:** renders whatever 16.1 reports; green on its own.

### 16.3 — vi keys (PR-C)

**Branch:** `step-16.3-tab-vi-keys` · depends: 16.2 · `risk:low` candidate
**Implements:** `vi.rs` `Pending::G(Option<usize>)` **with a regression test
pinning `2gt ⇒ Goto(2)`**; `gt`/`gT`; `:tabnew`/`:tabclose`/`:tabn`/`:tabp` ex
extensions + help text. `rich_input.rs` `Step::Tab` + `ReadOutcome::Tab`
threading, and the per-tab `input_stash` capture/restore through the type-ahead
seam — **16.1 plumbed `input_stash` end to end but nothing fills it until this
step.**
**Tests:** pure vi state-machine, no terminal.

### 16.4 — mouse (PR-D)

**Branch:** `step-16.4-tab-mouse` · depends: 16.2 **and** 16.3 · `risk:high`
**Implements:** prompt-scoped `MouseCaptureGuard` + the double gate;
`Event::Mouse` arm with per-event size re-read; left-click `Goto`; right-click
`BarMenu` overlay (static five items, house grammar, rename-by-prefill — no
text widget).
**Why last:** it is the only slice touching terminal-mode behavior, and it
layers on both the bar geometry (16.2) and the key routing (16.3).

### 16.x — execution topology (#1717 → #1718) — **LANDED**

Not originally part of the PR-A→PR-D lettering; it is the substrate the
cockpit slices stand on, and it landed alongside them.

- **#1717** — the session/terminal channel seam. `SurfaceRequest` mirrors
  `InputSurface`; `RemoteSurface` is the session-side proxy; `SurfaceError`
  keeps `UiGone` (never reached the terminal) distinct from `NoReply` (may
  have run, answer lost) because only the second makes a retry unsafe.
- **#1718** — `run_chat` becomes the terminal and the old body moves, verbatim,
  to `session_body` on a scoped thread. Relocated, not decomposed: ~6,250 lines
  moved as a ~150-line diff.

Two things later slices must not undo:

1. **The worker enters the Tokio runtime** (`rt.enter()`). The body was written
   against `Handle::current()` being ambient; a bare thread has a handle but
   has not entered it, and the sites that reach for it panic with "there is no
   reactor running" — visible only on stderr, so it presents as a session that
   printed its header and died.
2. **Turn-scoped bindings stay turn-scoped.** `bind_turn` is called at the
   dispatch boundary keyed on the *active* tab, beside the OCAP disclosure
   guard which was already scoped that way.

### Gates before background/concurrent sessions are safe

Recorded here so a later slice does not declare victory early. None of these
is solved by the topology work; all of them become *possible* because of it.

1. **stdin/input arbitration** — a surface read and a permission prompt are
   mutually exclusive today only by call ordering, not by construction. The
   arbiter needs a `surface_reading` flag, and the prompt's wait needs a
   timeout: hiding a permission prompt is worse than a visible race, so the
   failure mode must be loud.
2. **Persistent editor / live steering** — the terminal is now free to service
   input during a turn; nothing draws a live editor yet. The steering inbox
   (#1713) is wired loop-side and has no way to be filled.
3. **Permission-prompt arbitration** — terminal-owned, associated with the
   requesting turn.
4. **Tab-aware output routing** — see the debt note below.
5. **Background session lifecycle** — start, park, resume, reap.
6. **Tab switch / resume / release semantics under concurrency** — 16.1's
   activate-vs-resume and release-without-end rules were written for one live
   session.
7. **Shutdown and cancellation across multiple active sessions.**

> **Architectural debt, to be paid before background tabs are declared safe:**
> ~74 open-coded writers in `chat.rs` alone, plus the streaming token path,
> still write process stdout directly rather than through a funnel that knows
> which tab they belong to. With one session this is byte-identical and
> harmless, which is exactly why it is easy to leave. With two, a missed writer
> puts one tab's output in another tab's scrollback — a defect that is invisible
> in review and hard to attribute in the field.

### Epic closure

`#1673` (slash-surface consolidation) stays **OPEN** until this train completes
**and** the resulting surface receives live herdr-pane + dgx1 validation.

## Step 15.1 — RoleProfile in newt-core + TUI wiring

**Branch:** `step-15.1-role-profiles`
**Touches:** `newt-core/src/role_profile.rs` (new), `newt-core/src/lib.rs`
(re-exports), `newt-tui/src/lib.rs` (persona loading + `/persona` handler +
prompt-assembly call site only), `personas/{dragon-rider,wing-commander,worker}.md`
(new templates), `docs/design/role-profiles.md` (new design note).
**Implements:**
- `RoleProfile { prompt, role, tools, caveats, model, tier }` in
  `newt-core::role_profile`, with a parser that splits an **optional** `+++`-fenced
  TOML front-matter block from the markdown body. A file with no front-matter
  parses into an all-`None` profile and behaves exactly like today's prompt-only
  persona (load-bearing backward-compat guarantee).
- `CaveatProfile` (human-friendly serde shape — `"all"`/`"none"`/list per
  filesystem/exec/net axis + `max_calls`) converting into the canonical
  `agent_mesh_protocol::Caveats` via `to_caveats()`, and a `summary()` reporting
  helper. All parsing/conversion/reporting *logic* lives in `newt-core`.
- `newt-tui`: persona loading parses the file into a `RoleProfile` stored on the
  active `Persona` (prompt injected as before); `/persona show` reports role +
  tool allow-list + caveat summary + router policy; new opt-in
  `/persona set <name> --keep-context` swaps the role WITHOUT resetting the
  conversation (persistent-actor principle), default still resets.
- Three shipped templates under `personas/` exercising the front-matter.
**Tests:** newt-core unit tests for parsing (front-matter present / absent /
malformed / unclosed / sparse / empty-block / non-fence), `CaveatProfile`
conversion + sparse-defaults-to-top, `ScopeSpec`/`CaveatProfile` `summary()`
rendering; newt-tui tests for `--keep-context` preserves history vs default
reset, role-bound persona load surfaces tools/caveats and differs from the
prompt-only `coder` default, and all three shipped templates parse into valid
role-bound profiles.
**Out of scope / follow-on steps:**
- **Enforcement** — gating tool dispatch on the profile's `tools`/`caveats` via
  agent-bridle. There is no agent-bridle registry at the TUI dispatch site yet;
  the TUI *records* the active role's tools/caveats but does not enforce them.
  After Step 9.7 relocates the loop to `newt-core::agentic`, enforcement belongs
  in that shared module so it benefits both the TUI and the ACP worker.
- **Router application** — having the router actually honor the profile's
  `model`/`tier` hints (today they are surfaced in `/persona show` only).
- **Worker/MCP entry points minting authority from a profile** — the ACP worker
  / MCP server reading a role profile and minting agent-bridle authority
  (`Caveats`) from `caveats`. The natural carrier is Step 9.8's `AgenticConfig`:
  a role profile would supply the tunables/authority a session embodies.
**Mocks:** none — pure parsing + in-memory persona store over `tempfile` dirs;
no network. (Front-matter fixtures are written to temp dirs in tests.)
**Estimated diff:** ~470 lines newt-core (incl. tests), ~250 lines newt-tui
wiring/tests, 3 template files, 1 design note.

---

# Phase 16 — Mesh Remote Control / Mobile

Design: `docs/design/mesh-remote-control-mobile-app.md` (PR #202, merged). An
Android + iOS app that is itself a first-class agent-mesh peer driving a remote
`newt-agent` over the signed, replay-defended bus — no broker, no SSH-tunnelled
shell. The phone holds a **worker-delegated, attenuated `AgentKey`** (root →
worker → phone); every byte is cryptographically attributable and bounded by
that key's `Caveats`.

This phase is **dependency-ordered**, not strictly sequential — three spikes
gate the build work and must resolve first. Each row is tracked by a GitHub
issue; the UI phases (Android/iOS/WAN/biometric) are roadmap entries that
become issues only **after** the spikes (C, H) answer.

| Step | Deliverable | Issue | Kind |
|---|---|---|---|
| 16.0a | agent-mesh: external-pubkey delegation + envelope signer | agent-mesh#27 | build (in flight) |
| 16.0a′ | agent-mesh: transport external-signer seam (QUIC w/o owned seed) — the `#27` remainder | agent-mesh#28 | build |
| 16.0b | Unify `newt-mesh` onto the `newt-identity` operator root | #228 | build |
| 16.S1 | **Spike:** does the handshake expose a transcript hash for SAS binding? (can invalidate §4.5) | agent-mesh#30 | spike |
| 16.S2 | **Spike:** direct-dial by `(fingerprint, addr)` for WG/WAN | agent-mesh#29 | spike→build |
| 16.S3 | **Spike:** hardware-backed ed25519 on Android/iOS, or software-key fallback | #232 | spike |
| 16.1 | Multi-attach session model — local console as one attachment (gating prereq) | #229 | build |
| 16.1b | `newt/session/v1` + `NewtSessionService` streaming/cancel (reconcile w/ Step 2.3, #167/#123) | #230 | build |
| 16.2 | `newt mesh enroll` + SAS pairing + **revocation MVP** (bundled, not deferred) | #231 | build |
| 16.3 | `newt-mesh-mobile` Rust core + UniFFI "signed echo" on both platforms | #233 | build (new crate) |
| 16.4+ | Android Compose UI · iOS SwiftUI UI · WireGuard WAN · revocation+biometric polish | — | roadmap-only until spikes resolve |

**Sequencing notes:**
- The streaming surface (16.1b / `OutputChunk`) shares the need recorded in
  Step 2.3 and #167/#123. The original plan called for Step 2.3 as a shared
  substrate, but its unused `ChatChunk`/`ChatStream` island was retired in
  Stage D batch 1. Streaming/cancel still needs one shared implementation.
- 16.S1 (SAS transcript binding) is load-bearing security: if the handshake
  exposes no channel binding, the §4.5 numeric-comparison pairing needs
  redesign. Resolve before 16.2.
- Revocation (`expires_at` + worker denied-fingerprint set) ships **with**
  enrollment (16.2), not at the end — a phone enrolled without revocation is a
  stolen-phone window.
- `newt-mesh-mobile` sits beside `newt-mesh` (out-of-workspace, path-dep to
  agent-mesh) per `mesh_integration.md`, so default-workspace CI stays green.

---

# Phases 17-19 — Context, memory & conversation (hermes-agent learnings)

**Canonical spec: [`docs/design/context-memory-hermes-learnings.md`](design/context-memory-hermes-learnings.md)**
(merged via #243) — gap matrix, per-step contracts, and **§6: ordering is
causal (signed per-writer ticks, BLAKE3 content chains); wall-clock is a
display claim, never an ordering key — binding on every schema below.**
This entry is deliberately thin: the design doc owns the step tables (a
duplicated copy here drifted within hours during review — once is enough).
Benchmarks with a captured baseline gate every phase:
[`docs/testing/context-memory-benchmark.md`](testing/context-memory-benchmark.md)
(baseline = #245, lands before 17.1a).

| Phase | One line | Umbrella issue |
|---|---|---|
| **17** | Durable conversations + recall: SQLite/FTS5 store, §6 causal ordering, workspace identity = blake3(remote+branch), `recall` tool, auto-resume by activity tick | #246 |
| **18** | Token truth + compression v2: prompt-tokens-preferred accounting, structural prune → anchored boundary → redacted summary (summarize, don't discard — retires the #223 class) | #247 |
| **19** | Agent-curated memory: `save_note` tool where the char-cap is the curator, in-band nudge, write-time security scan | #248 |

**Gate:** Step 9.7 (#244) — every †-marked step in the design doc lands inside
`newt-core::agentic` and is blocked on the extraction. Pre-9.7 runway:
17.1-17.4, 17.7, 18.3, 19.1-19.2.

---

# Phase 20 — Model self-tuning (capability feedback loop)

**Canonical spec: [`docs/design/model-self-tuning.md`](design/model-self-tuning.md)**
— field semantics, the per-round observation hook, calibration currencies, and
the out-of-scope fences. A live session refused its own sends over a cached
6,068-token cap while the backend was accepting 8,734-token prompts in the
same transcript — the system held proof its budget was wrong and discarded it,
because the only capability write-back lived in a turn epilogue that an error
skips.

| Step | One line | Umbrella issue |
|---|---|---|
| **20.1** | Passive feedback: per-round `RoundObservation` hook, `max(proven, believed)` send budget, EMA chars/4 calibration, observation-gated epilogue | — |
| **20.2** | Active discovery (shipped): `/probe window` empirical input-boundary binary search → `max_ok_input` at High confidence; cheap `/probe` adds context-window refresh + thinking probe + chars/4 calibration bootstrap; `newt tunings show` staleness markers point stale/unprobed models at `/probe window` | — |
| **20.3** | Fail open for non-authoritative budgets: a send budget resting on the proven-good `max_ok_input` alone (cloud / no-`/api/show` models) may compress but must never *refuse* — anti-thrash dispatches over budget (`DispatchedOverBudget`) and lets the backend rule, so one acceptance raises the HWM out of the spiral. Authoritative ceilings (declared window / `num_ctx` / cw-400 cap / token threshold) still refuse (B6). Fixes the live `gpt-4.1` bail. | — |
| **20.4** | **Progressive-disclosure compaction (spec'd, not built — [`design/progressive-disclosure-compaction.md`](design/progressive-disclosure-compaction.md)).** Compaction as disclosure, not destruction: the `compaction_mode = disclosure` profile knob makes boundary eviction emit a `memory_fetch`-handle index marker (handle + gist) for already-persisted turns instead of a lossy summary; the model faults spans back verbatim on demand. "Paging" is the mechanism metaphor; the concept is progressive disclosure. Reuses the #319 `memory_fetch` / `turn:<conv>#<seq>` substrate — no new store. Always-effective reclaim ⇒ anti-thrash never latches, so it *also* prevents the halt at the source (20.3 is the safety net). Default `summary` stays bit-for-bit until the eval earns a flip. | — |
| **20.5** | Progressive-disclosure durability & thrash control (follow-on): re-page thrash guard (pin recently-faulted spans / page-in budget), durable cross-session disclosure + GC/TTL, and promotion of repeatedly-faulted spans to durable knowledge-bank `note:<id>`. | — |

# Phase 21 — Centaur Data Scientist

**Canonical design: [`docs/design/centaur-data-scientist.md`](design/centaur-data-scientist.md).**
A *Centaur* helper (human-on-top data science: pandas/numpy/EDA), delivered as
an MCP peer so newt stays lean and gilamonster/hermes inherit it unchanged —
engine (`newt-data`) + thin MCP adapter (`newt-mcp-data`) + optional in-notebook
PyO3 submodule. This entry is deliberately thin; the design doc owns the tool
tables. Steps:

- **21.1** `newt-data` skeleton + `DataStore` trait + SQLite ingest/query/summarize. *(done)*
- **21.2** `newt-mcp-data` stdio server with the SQL tools (first shippable Centaur slice). *(done)*
- **21.3** `KernelClient` trait + REST/websocket client + `kernel_attach` / `run_cell`. *(done)*
- **21.4** notebook read / insert / persist-executed-cell + `run_cell(persist_to=…)`. *(done)*
- **21.5** dataframe introspection (`list_dataframes`, `inspect_dataframe`). *(done)*
- **21.6** PyO3 `newt_data` submodule + umbrella/release wiring. *(done)*
- **21.7** interrupt / restart + reconnect hardening.
- **21.8** DuckDB backend behind `DataStore`.
- **21.9** optional raw-ZMQ kernel client.
- **21.10** `docs/decisions/centaur_data_scientist.md` + README config snippet.

# Phase 22 — Hierarchical context scheduler (one engine, many agents)

**Canonical design: [`docs/design/context-scheduler.md`](design/context-scheduler.md).**
Time-share one DGX across many logical agents the way an OS time-shares one CPU.
Layer 1 (vLLM continuous batching + PagedAttention, or Ollama `NUM_PARALLEL`)
already interleaves the GPU; Phase 22 builds Layer 2 — admission + cooperative
scheduling of agent rounds. Two-level hierarchy (dry role names; codenames live
in code comments during dev): **global-scheduler** · **kv-warden** (gate the KV
budget, hold waiters, release on free) · **distributed-scheduler** ·
**execution-worker** (reuses `wyvern-agent`). Tenants live above the scheduler:
**tenant-context** (map-reduce-over-context job) and **per-model-strategy**
(summary/paged/mapreduce, visible/silent). Composes 20.3 (never halt) + 20.4
(swap = paged compaction). MVP co-locates the control tiers in one process over
the serial (Ollama) engine; the concurrent (vLLM) engine and multi-engine split
slot behind the same `Engine` seam later.

- **22.1** `Engine` trait + serial (Ollama) impl; ACB; co-located global-scheduler/kv-warden/distributed-scheduler; cooperative round quantum; round-robin + priority inheritance.
- **22.2** kv-warden KV-budget estimation + hold/release; swap-by-recompute with prefix caching (composes Step 20.4).
- **22.3** tenant-context map-reduce job (carve → submit → reduce) + cross-chunk join pass.
- **22.4** per-model `context_strategy`/`strategy_disclosure` + silent mode; deterministic scheduler mode + live trace.
- **22.5** eval harness (single vs summary vs paged vs mapreduce); wire `auto` to the Phase-20 writeback.
- **22.6** *(follow-on)* concurrent (vLLM) `Engine` impl; KV-offload swap; multi-engine distributed-scheduler split across the bus.

---

# Phase 23 — Crew / Team / Overseer (multi-LLM orchestration)

The **overseer stack**: a conversational model (the overseer) plans, composes a
roster, dispatches crews per plan-step, reviews the returned diff, reports — the
human approves the plan and the roster. All orchestration is pure over three
injected seams (`Dispatcher` + `BackendPool` + `Workspace`), unit-testable with
mocks. **Design of record: [`docs/design/crew-swarm-overseer.md`](design/crew-swarm-overseer.md).**

The keystone: **an agent is the one runtime, scoped** — a crew member (incl. a
resident keysmith/herald) is a Newt/Wyvern *instance* (loadout + tools + caveats +
role), not a program. Capability-as-identity: the caveat spec is both the grant and
the containment.

**Shipped (landed on `main`):**

- **crew** (`newt-scheduler/src/crew.rs`, #425) — one task, roles divide labor
  (planner/navigator/triage); honest `NeedsHumanReview`; CLI front door `newt crew`.
- **panel** (`panel.rs`, #468) — same task to N decorrelated voices, verify-gate
  each, accept by agreement (anti-groupthink).
- **team** (`team.rs`, #474 + per-subtask verify #477) — a lead decomposes a goal,
  a crew runs each subtask over a shared workspace, stops at first block; each
  subtask installs its own `verify`. Live harness: `examples/team_live.rs` (#475).
- **hosted dispatch** (#478) — `BackendKind::Openai` → `/v1/chat/completions` +
  Bearer (`PoolBackend.api_key`); crews/teams run on a hosted LLM, not just Ollama.
- **roster composer** (`roster.rs`, #480) — `compose_roster` surveys live models +
  capability priors → proposes role→model (panel = strongest-per-distinct-family)
  with a rationale, for human approval.
- **agent-callable tools** (#479: surface #482 + impl #484) — the async
  **`CrewRunner`** trait (the universal crew primitive); `compose_roster` + `crew`
  tools behind the **`NEWT_TEAM`** toggle; `LocalCrewRunner` (newt-cli) runs them
  over a `WorktreeWorkspace`, **fails closed** on a read-only session, returns the
  diff for review. The **inversion**: newt-cli owns newt-scheduler + the worktree
  and injects `&dyn CrewRunner` down into the scheduler-free newt-tui loop.

**Authority convergence (knowledge#40 §7.5 · newt-agent#472 · agent-bridle#24).**
The overseer's human gates — "approve the plan", "approve the roster" — *are* §7.5's
`attest` decision surface `{allow, attest, deny}`. Approving a roster **grants a crew
authority**: a policy mutation, and §7.5's keystone is exact — *attenuate freely, but
amplifying (a standing `allow`) requires the human root via `attest`*. So the crew
authority steps build **on the now-merged `attest` primitive** (`agent-bridle#24`:
`Gate::evaluate → Allow | NeedsDischarge | Deny`), not ad-hoc env vars. And `attest`
(signed human acts) shares #472's **root-of-trust bootstrap** with the provenance
plane (#490, signed agent acts) — built once.

**Remaining local steps:**

- **23.1** ✅ **done (#494)** — per-member caveat threading: `run_crew`/`run_team`
  take `&Caveats` and enforce them at the apply step (a member's out-of-`fs_write`
  edits are **refused** — attenuation, never amplify — and fed to triage). Caveats
  travel with the work (the seam for the bridle `Gate` + the remote `CrewTask`).
  *Next within 23.1:* route the shortfall through the Gate's `NeedsDischarge` (folds
  into 23.2's `attest` reframe) rather than the current honest refusal.
- **23.2** *(reframed)* Enabling the crew/team tools **enlarges authority** — a
  standing `allow`, which §7.5 says must be a **live human gesture**, not the
  `NEWT_TEAM` env var (kept only as a dev escape). So the `/team` enable + the
  roster-approval become **`attest` decisions** through `agent-bridle#24`'s `Gate`.
  - **23.2a** ✅ **done (#508)** — the `crew_attest` decision surface in newt-core:
    `crew_step_up_policy()` + `crew_authz(policy, op, resource, established) →
    {Allow, NeedsAttest(Presence)}`, wrapping the now-reachable `step_up` primitive.
  - **23.2b** ✅ **done** — `LocalCrewRunner` consults `crew_authz` on the live
    dispatch path: a `crew`/`team` op is held for an attest when the established
    presence is insufficient. The `/team`/`NEWT_TEAM` enable maps to `Presence::Prompt`
    (structure now), so today it *allows*; a `Passkey`-required op surfaces
    `NeedsAttest` — the real teeth arrive with **BOOT** (#472).
  - *Remaining:* `[team]` config + `[crews.*]` selection; real passkey enforcement
    (BOOT). Until BOOT, this is honest structure, not enforcement.
- **23.3** ✅ **done (#489)** — verified crew work lands as a `crew/<id>` commit on a
  branch in the shared object store (the overseer merges with the embedded `git`
  tool); unverified work is discarded. No file-copy.
- **23.4** Empirical role priors from the rig (#80) feed `compose_roster` (heuristic
  name-based priors today). Independent — anytime.

**BOOT — root-of-trust bootstrap (shared prerequisite, `newt-agent#472`).** A passkey
**seals** the software ed25519 `UserKey` (GitHub anchors identity only). Built **once**;
unblocks BOTH the real `attest` enforcement and the provenance plane. Gated by #472's
red-team **prerequisite fixes** + the real WebAuthn/CTAP2 verifier + the server-side
`pre-receive` hook (the teeth — the client `Gate` is not the boundary).

**Prereq fixes — the unblocked, solo-implementable ones are DONE (all fail-CLOSED now):**

- **§9.3a** ✅ **agent-bridle#25** — bridle MCP boundary: a *missing* grant now defaults
  to DENY-ALL, not `Caveats::top()` (was fail-open). (Follow-up §9.3b: *signed* grant —
  needs the trust root.)
- **§9.1** ✅ **agent-mesh#39** — `CertChain::verify()` fail-closed on causal generation:
  a cert declaring a bounded `valid_for_generation` is refused context-free (was silently
  ignored = fail-open); new `verify_at(generation)` is the checkable path. No wall-clock.
- **§9.2** ✅ **agent-mesh#40** — `delegate_external` now requires **proof-of-possession**
  (`PossessionChallenge` + the subject's signature) before certifying an external pubkey
  (was: certify any pubkey, incl. one you don't control).

**Remaining BOOT prereqs need a DESIGN decision (operator) or are blocked — not solo work:**

- **§9.1 follow-ons** — the KRL (revocation list) + its distribution (a signed mesh topic),
  and a current-generation **source** (none exists yet) + wiring `verify_at` callers. §12
  open questions.
- **§9.3b** signed grant (needs the trust root); **§9.5** online-root SPOF (intermediate-issuer
  split); **§9.4** newt-git push-gate (blocked: no production push site yet).

> **▶ Resume — next session (Monday 2026-06-22): start §11.2 `PresenceCaveats`.** The one
> remaining *unblocked* forward build step: a presence-floor lattice in newt-core, a sibling
> of `GitCaveats`/`SshCaveats` (`meet` = MAX-of-floors, non-amplifying — design §3), carried
> across the mesh envelope. Branch `feat/presence-caveats` off `main`. **Build/push note:**
> the workspace NFS (ontap-sim) can't hold a full build — prefix git push with
> `CARGO_TARGET_DIR=/home/hartsock/.cache/newt-cargo-target` (local 936G disk) so the
> pre-push gate doesn't hit the quota wall. Then §11.3 ceremony → §11.4 `pre-receive` → genesis.

**Follow-on (after BOOT + teeth):**

- **Provenance plane (#490)** — sign config / commands / prompts; the seam is 23.3's
  content-addressed `commit_to_branch` → sign it with the mesh key.
- **`MeshCrewRunner` (#488, remote)** — a resident Newt/Wyvern *parked* on a project
  receives `CrewTask{goal, caveats, workspace_ref}` over agent-mesh and returns
  `CrewResult{diff, status, ledger}`; caveats attenuate per hop (`meet`, never widen)
  so recursion is safe by construction. A `CrewRunner` swap, not a rewrite; remote
  *amplify* needs `attest`, the push-back rides the `pre-receive` teeth. Transport =
  the SSH-CA / iroh dual plane. (wyvern-agent#42.)

---

# Phase 24 — Context-manager reliability + UX (bulletproof summarizer · indicators · configurable managers)

The compression summarizer is the single most failure-prone LLM call in newt and
it fails *silently* into a lossy static marker (observed in the #548 session: a
DGX cold-reload blew the 60s timeout → the conversation middle was replaced by a
one-line marker, irrecoverably). This cluster hardens that call, adds the missing
context-budget TUI indicators, and adds a named-strategy selector seam that
**#546** plugs into. **Umbrella: #559** (decomposition by Beaver). The
`progressive`/`distributed` managers and the retrievable-card store are **owned by
#546** — this phase owns only the reliability (Part 1), the indicators (Part 2),
and the `standard` selector seam (Part 3). *(Numbered 24.x: #559's comment
proposed 23.x assuming 22.x was the top, but Phase 23 is Crew/Team/Overseer —
this is the next free cluster.)* **Design: #559.**

**Reliability (Part 1)**

- **24.1** ✅ **done** — the summarizer request now carries `keep_alive` (mirroring the main loop, threaded from `[tui].keep_alive`) and, for Ollama, **warms the model** (POST `/api/generate` under a 600s timeout) BEFORE the short-timeout summary request, so a cold reload is absorbed off the summary timeout. Best-effort warm (errors ignored). The fix for the #548 eviction/cold-reload timeout.
- **24.2** ✅ **done** — `[tui].summarizer_timeout_secs` (default 60, replacing the hard-coded 60s) + `[tui].summarizer_retries` (default 2): the summary request retries with exponential backoff before giving up to the static marker. Summarizer knobs are consolidated into a `SummarizerOpts` struct (with `Default`) so future knobs don't re-thread the call sites.
- **24.3** ✅ **done** — optional `[tui].summarizer_model`: when the primary model's summary attempts all fail, the summary is retried once on this small/fast model (a rung above the static marker), surfacing the primary error only if the fallback fails too. Added as a `SummarizerOpts.fallback_model` field — no call-site churn.
- **24.4** ✅ **done** — chunked / hierarchical summarization in `compress.rs`: a middle that fits the per-request cap is one call (unchanged); a larger middle is split by `chunk_strings` into ≤cap pieces, each summarized in its own bounded request, then `reduce_partials` consolidates the chunk-summaries into one (recursing with a progress-guard if they still exceed the cap). Every request stays under the cap (no OOM) AND no middle message is dropped — the old single-request path truncated the oldest. A single failed chunk drops; others still land (more resilient than the prior all-or-nothing). `summary_prompt_for` is the shared prompt core extracted from `summary_request`.

**UX (Part 2)**

- **24.5** ✅ **done** — `display.rs` gauge formatters: `fmt_token_gauge` (`899k/1024k`), `fmt_tokens_compact` (`1M` = 1024k), `gauge_level` (🟢<75% / 🟡75–90% / 🔴≥90%). Pure + table-driven tests; re-exported from `newt_core::agentic`.
- **24.6** ✅ **done** — the gauge is wired into the RichTUI `header_line`: `set_runtime_context` threads `(used, budget)` (last turn's input tokens vs the resolved send budget = `max_ok_input`/`safe_context`), refreshed per turn, colored by fill. Hidden until the budget is known.
- **24.7** ✅ **done** — the compression notice now renders per-outcome: `✓ summarized` / `⧉ pruned` (amber) and a **loud red `⛔` static-marker last resort** (`summary unavailable — context compacted to a marker; re-read files if needed`) — the #548 silent-context-loss fix. The summarizer also surfaces **live** `↻ retrying (n/m)` and `⚠ falling back to <model>` notices (Option B: they clear the `compressing context…` spinner line and scroll into history, so the recovery is honest).

**Selector seam (Part 3 — `progressive`/`distributed` delegated to #546)**

- **24.8** ✅ **done** — `ContextManager` {standard, progressive, distributed} + `[context].manager` config + `/context manager [name]` command (session override → config → `standard`). Only `standard` is implemented; progressive/distributed report "not yet available (see #546)" and stay on standard. The seam #546 plugs into — its `store-raw-for-lookup` rung is what makes the static marker *recoverable* (deferred retrieval, not loss). Additional modes to add are mined from the research in #13 (paper + `docs/research/notes.txt`).

**Addendum — auto-configured fallback + dedicated backend (#548 field report)**

A field incident (#548): a 27B/120B primary summarizer on a loaded box blew the
60s timeout 3× (≈189s) and fell to the static marker, with `summarizer_model`
unset so the 24.3 fallback never engaged. Two follow-ups make the good config
the *default*:

- **24.9** ✅ **done** — when `summarizer.toml` `model`/`fallback_model` is unset
  and the summarizer backend
  is Ollama, auto-pick the first installed model from a built-in small-model
  preference list (`qwen2.5-coder:3b` → `nemotron-mini:4b` → `qwen2.5:3b` →
  `gemma:2b` → `phi3:mini`) as the fallback, probed at most once per session via
  `/api/tags` and **lazily on first primary failure** (a session whose primary
  never fails never probes). OpenAI-compatible backends skip the probe (no safe
  enumeration). `summarizer_retries` default drops **2 → 1** (each attempt can
  cost the full timeout; one retry balances transient recovery against the
  stall). Fully mocked (wiremock `/api/tags` + `/api/chat`).
- **24.10** ✅ **done** — all summarizer config now lives in a dedicated
  `~/.newt/summarizer.toml` ([`SummarizerConfig`]) with its **own backend**
  (`endpoint`/`model`/`kind`/`api_key_file`/`api_key_env`), so the summarizer can
  run on a *different, fast* box than the session model (e.g. a small model on a
  second node) instead of contending with the primary. Each field present
  overrides the session backend; absent ⇒ reuse it (and a `/backend` switch still
  carries the summarizer when no endpoint is pinned). A pinned endpoint never
  inherits the session bearer token. `timeout_secs`/`retries`/`fallback_model`/
  `keep_alive` knobs moved here from `[tui]` (breaking change — `[tui]`
  `summarizer_*` keys are now ignored; `#[serde(default)]` means stale configs
  still parse). Resolved once per session via `SummarizerConfig::resolve()`
  (`$NEWT_SUMMARIZER_CONFIG` → `~/.newt/summarizer.toml`); a missing file is not
  an error. Fully mocked unit tier (pure parse + backend-resolution tests).

**Recommended order:** 24.1 → 24.2 → 24.5 → 24.6 → 24.3 → 24.7 → 24.8 → 24.4 → 24.9 → 24.10. (24.1 alone likely eliminates most real-world failures; everything after is depth.) Each step is one PR with the acceptance contract (What / Test plan / Out of scope), a fully-mocked unit tier (wiremock the summarizer endpoint), and the coverage ratchet. Refs: #559 (umbrella), #546 (progressive/distributed substrate + the fallback rung), #548 (surfaced), #166 (DGX OOM history).

---

# Phase 25 — Markdown rendering for assistant output (#568)

Local models emit Markdown; the plain-scroller chat path showed it raw
(`**asterisks**`, pipe tables, ` ``` ` fences). Render it as styled ANSI
**scrolled lines** — never a ratatui/widget surface (the chat path is a plain
scroller per `docs/decisions/plain_scroller_tui.md`), and strippable for the
headless wyvern tier. Engine: `pulldown-cmark` parse + our own crossterm ANSI
emitter (surveyed termimad/tui-markdown/treemd/comrak — all target a widget
surface or a non-CommonMark parser). One PR per step.

- **25.1** ✅ **done** — whole-string ANSI emitter + the `markdown` default
  feature. Inline emphasis (bold/italic/strike/underline), inline code,
  headings, bullet/ordered/task lists with nesting, blockquotes, thematic
  breaks, fenced code (dim, un-highlighted), display-width word wrap. Color-off
  and the `--no-default-features` wyvern strip are byte-for-byte passthrough.
  `render_markdown(src, RenderOpts{color, cols})` in `newt-core::agentic::markdown`.
- **25.2** ✅ **done** — GFM tables: box-drawing (dim borders, bold header),
  per-column display-width fit against `cols` (shrink-widest), left/center/right
  alignment, CJK/emoji width, overflow truncation with `…`. `table.rs`.
- **25.3** ✅ **done** — `MarkdownStreamWriter` block-aware streaming: inline
  lines render per completed line, multi-line blocks (fence/table/list/quote)
  hold until they close, split markers reunite in the line buffer. `stream.rs` +
  the `newt-core` `render_md` example (`--stream`). Wired into `stream_response`
  (the raw per-token `print!` now routes through the writer; the persisted `full`
  stays raw); activation rule is "markdown ⇒ color" until the 25.4 toggle.
- **25.4** ✅ **done** — `[tui].markdown` (`MarkdownMode`) config + a resolved
  `markdown` bool threaded through `ChatCtx` (replacing the 25.3 hardcode) +
  `/markdown [on|off|auto]` command with a per-session override + non-stream
  fallback render; effective = `session ?? [tui].markdown.forced() ?? color`,
  then ∧ color. Cowork driver opts out (renders into its own frame).
- **25.5** ✅ **done** — Wyvern source-tidy: `tidy_markdown_tables(src)` aligns
  GFM table pipes in plain-text source for the headless tier, behind the optional
  `markdown-table-formatter` feature (identity when off; comrak/wasm-bindgen never
  in the default graph). Independent of the `markdown` feature (wyvern strips it).
- **25.6** ✅ **done** — `markdown-syntect` per-language code-block highlighting
  via syntect (foreground-only, theme bg suppressed), behind a feature, off by
  default. Pure-Rust (`default-fancy` = fancy-regex, no onig C dep); not in the
  default graph. `syntect.rs` seam: dim stub without the feature, real
  highlighting with it. **Phase 25 complete.**

---

# Phase 27 — Loop hardening for weak local models

Promotes the unscheduled **"Loop hardening"** track named after Step 9.7
(#214 TextMode salvage, #215 advisory drift — "the agent narrates instead of
editing", #216 effective `num_ctx`). Driven by a real failure: against a local
`nemotron-3-nano:30b` (Ollama @ dgx1), multi-step coding tasks die at the
`max_tool_rounds` cap. Forensics (`~/.newt` turns 165–167) show the model *can*
use tools (`read_file`/`find`/`list_dir`/`git status` all succeed) but **every
path to *acting* is broken or hidden**, so it thrashes and narrates: the generic
`run_command` shell is dead in this build yet advertised first; the real editor
`edit_file` is never found because the model emits `str_replace_editor` and gets
a flat "unknown tool"; `git checkout` is advertised but unimplemented. Raising
`max_tool_rounds` only lets it thrash longer. This cluster makes each round
*productive*. Home: `newt-core::agentic` (benefits TUI + ACP). One PR per step,
fully-mocked unit tier, coverage ratchet.

- **27.1** — **COMPLETE (already shipped; see the status note below).**
  **Tool-alias resolution + corrective catalog feedback**
  (`newt-core/src/agentic/tools.rs`). A `resolve_tool_alias` layer ahead of the
  dispatch match: compatible-arg aliases (`execute`/`exec`/`bash`/`shell`/… →
  `run_command`) rewrite and dispatch transparently; incompatible-arg aliases
  (`str_replace_editor`/`apply_patch`/`edit` → `edit_file`;
  `create_file`/`new_file` → `write_file`) return a correction naming the right
  tool + signature; a genuinely-unknown name returns the real tool catalog plus
  a nearest-name (Levenshtein) suggestion instead of a dead-end "unknown tool".
  `ALL_TOOL_NAMES` becomes the single source of truth for `is_hallucination`.
- **27.2** — **Embedded Git repairs: checkout, branch-delete, scoped branch listing**
  (`newt-git/src/lib.rs`, `newt-core/src/agentic/git_tool.rs`). Implement the
  advertised-but-missing ops the model reaches for; remove `pull`/`fetch`/`push`
  from the schema (newt is local-only); fix the "unknown git op" help to list
  the ops actually supported. The read-only repair adds a distinct `branch-list`
  operation for local and cached remote-tracking counts, gated by repository
  and Git metadata filesystem grants. Explain/Research/Plan expose only this
  bounded operation. Sessions with bounded filesystem read grants also expose
  only this operation in Act: legacy Git reads cannot yet honor that scope.
  Normal ReadOnly/WorkspaceEdit launches are workspace-fenced, so this also
  withholds legacy status/log/commit in those defaults; a capability-safe Git
  executor is still needed to restore the remaining workflow.
  The same required read scope gates legacy engine discovery, MCP Git, and
  optional automatic Git metadata; unavailable evidence is not clean state.
  ACP worker required index-diff capture remains a separate read-confinement
  gap, not fixed by execution hardening or by substituting an empty diff.
  Shell execution and other Git operations are not widened.
- **27.3** — **COMPLETE (dup guard shipped; the presence gate has no
  condition to gate — see the status note below).**
  **Loop/dup guard + dead-shell suppression**
  (`newt-core/src/agentic/mod.rs`, `tools.rs`). Track failed `(tool, args)` and
  short-circuit exact repeats with a redirect nudge (mirrors the existing
  `read_only_rounds` nudge); presence-gate `run_command` out of the catalog when
  the shell is unavailable so the model isn't dangled a dead tool.
- **27.4** — **COMPLETE (already shipped; see the status note below). The
  step text below is also STALE — it names tools that no longer exist and a
  backend branch that was superseded; do not implement from it.**
  **Default-on `<plan>` + `<state>` for the local loadout + plan
  nudge** (`newt-core/src/config.rs`, `newt-tui/src/lib.rs`). Make the Phase 26
  scratchpad + scheduled-plan features default-on for local/Ollama loadouts
  (cloud unchanged; explicit `[context.features]` still wins) and nudge
  `plan_set`/`plan_advance`/`state_set`, so the weak model keeps a cross-round
  checklist instead of re-deriving state every round.
- **27.5** — **Plan-aware, honest cap-exit**
  (`newt-core/src/agentic/mod.rs`, `compress.rs`). Salvage the `<plan>`/`<state>`
  ledger into the final summary; when rounds were hallucination/dead-tool
  dominated, say so rather than advising "raise max_tool_rounds".

## Step 27.6 — Explicit confined lifecycle builds (#2446)

**Branch:** `step-27.6-confined-lifecycle-builds`

Restore a usable validation route when an installed compiler is unreachable
under literal executable grants. Extend the existing `lifecycle` tool with
`action=build`, an explicit once-only build permission and the existing
calibrated `ConstrainedExecutor` fence. Resolve Cargo/Rustup and the macOS SDK
before replacing the child's home; keep target/scratch writes in the workspace.

**Acceptance:** actual Cargo compilation, build scripts and tests run under
Seatbelt; declined authority launches nothing; toolchain reads do not grant the
whole home directory; unrelated reads/writes and network remain denied. Preset,
delegation and frame-isolation boundaries still apply.

**Out of scope:** changing generic `exec:cargo` into unrestricted shell authority,
network-enabled dependency installation, mutable shared cache/target writes,
and expanding the embedded Git write surface.

## Step 27.7 — Ground fresh capability claims in current execution (#2454)

**Branch:** `step-27.7-capability-grounding`

Prevent a resumed conversation from presenting remembered toolchain failures as
fresh probes. Extend the existing capability checker with per-turn execution
evidence, independent of optional telemetry. Before accepting an unsupported
fresh-probe claim, offer one correction using the currently advertised tool
schemas. Record that intervention through Agent Frame when Smart Harness is
active. Preserve the answer and append an evidence notice if it remains
unsupported, including streaming and round-limit exits.
Cover the observed invented CI-attempt and operator-denial wording too. Make the
explicit offline build action visible in compact discovery and unavailable-run
guidance, without retrying or changing authority. Host-present shell absence
guidance distinguishes explicit confined Build for project validation from
per-binary direct execution grants, which do not grant compiler descendants.
Recurring plan reminders carry
only numeric progress and step indexes, labeled agent-maintained and advisory;
agent-authored descriptions remain in the source plan, not fresh host guidance.

**Acceptance:** the observed fabricated-probe answers are corrected or visibly
qualified on all four provider wires; history retrieval alone is not execution
evidence; returned failures and denials count as attempts; future intent and
quoted history remain unchanged. Refusals, cancellation, tool support, round
limits and permission boundaries remain effective.
Genuine permission requests can ground denial claims without establishing that
a command ran; lifecycle denials and completed execution outcomes get no build
recovery suggestion. Plan reminders preserve action guidance and the full source
plan without repeating fabricated capability or operator-denial claims.

**Out of scope:** verifying arbitrary natural-language claims or exact command
results, expanding Git authority, and changing the confinement policy.

## Step 27.8 — Retain execution evidence for Smart Harness recovery (#2457)

**Branch:** `step-27.8-frame-execution-evidence`

Carry Newt's native execution outcome into the existing Agent Frame tool-return
journal before presentation, independently of optional conversation telemetry.
Reuse the current occurrence identities, content-addressed records, verified
restore, and interruption states. Expose a derived ordered view since an explicit
turn boundary; missing historical accounting remains unknown.

Derive bounded recovery context from those records for Smart Harness
classification, narration nudges, and unsupported-probe corrections. Separate
admitted calls from native outcomes and explicit lifecycle Build requests.
Retain invocation and return references without promoting model arguments,
returned prose, or advisory plan descriptions into execution facts.

**Acceptance:** a real failing process retains its typed failure and exact
disclosed return with or without optional telemetry; all native outcomes survive
cold restore; changed journal bytes refuse admission. Current-turn reset leaves
historical and interrupted calls intact. Recovery distinguishes unknown history
from an empty accounted turn, remains bounded, and ignores fabricated outcome
text. Permission gates, cancellation, and existing round limits remain binding.

**Out of scope:** automatic legacy-conversation adoption, reconstructing absent
historical receipts, exact permission-decision provenance, arbitrary claim
verification, and a guarantee that a model chooses the suggested next action.

## Step 27.9 — Admit selected historical conversations into Frame (#2458)

**Branch:** `step-27.9-frame-legacy-admission`

Add explicit, default-off `--resume <conversation> --adopt-frame` admission for
the selected saved conversation when Smart Harness is enabled. Verify stored
history and reuse the existing persisted-compaction restore semantics. Bind
admission to the successfully resolved and owned conversation, without extending
it to unrelated tabs or selector overrides.

Represent quoted imported transcript data with a distinct `Historical` event
origin. Reuse existing addressed observations, projection, elision, and bounded
retrieval. Historical claims are inspectable sources, not current operator
instructions, new model replies, or witnessed tool executions. Publish the
conversation locator only after complete durable admission; subsequent resumes
restore that Frame without importing again.

**Acceptance:** default refusal remains; explicit launch validation and
conversation binding prevent accidental admission. Corrupt history and failed
imports publish no usable locator. Projection, restart, and retrieval preserve
historical origin and content without minting tool occurrences or satisfying
tool-output/model-verdict authority checks. The latest operator task appears
once, and existing isolation, disclosure, and permission gates remain enforced.

**Out of scope:** reconstructing missing historical execution receipts,
automatic adoption of other conversations, changing backend selection, and
guaranteeing that the resumed model completes its task.


## Step 27.11 — Accept complete navigation JSON envelopes (#2462)

**Branch:** `step-27.11-nav-json-envelope`

Reuse the existing code-fence helper to accept only a complete bare or `json`
Markdown wrapper around a navigation CID array. Record and bound the original
reply before parsing the unwrapped view. Selection admission remains the
existing kernel decision; malformed proposals receive no deterministic fallback.

**Acceptance:** bare JSON and whole fenced arrays work, including CRLF line
endings. Outside prose, incomplete fences, and other language tags refuse.
Unknown CIDs, omitted pins, split tool pairs, and oversized selections still
fail. Raw replies remain byte-exact, and retained sources remain retrievable.

**Out of scope:** classifier-verdict tolerance, deterministic selection repair,
new record formats, and changes to authority or navigation budgets.

## Step 27.12 — Complete the generated companions of a selected navigation source (#2463)

**Branch:** `step-27.12-nav-generated-companions`

The navigation catalog offers a tool call but not the generated, model-facing
result entry that frames it, so a selection of that call was refused as "splits
a tool exchange". Keep relevance selection with the auxiliary and let the host
add only the generated companions of sources it already selected, reusing
`complete_pairs`. The completed selection goes through the unchanged validator,
including its final byte budget.

**Acceptance:** with two real accounted tool batches and an older generated
result omitted from the catalog, selecting the older call yields a legal
exchange that keeps that result. Without the completion the same selection is
refused as "splits a tool exchange". An omitted source call is still refused.

The catalog is the selector's only price list and a refused selection fails the
turn, so it offers only what can be selected and charges what the host charges.
A tool exchange is offered whole or not at all, including at the catalog
window's edge, and its cards show one `pairs` set. A card's `bytes` include the
generated entries its exchange brings, each charged once. `max_bytes` is what
remains after the brackets, the entries the host adds regardless, and the
re-read pointer. A card that a required entry forces says `required`. Any
selection that includes the required cards, takes each `pairs` group whole, and
whose `bytes` sum to at most `max_bytes` is admitted; when something is elided
the prices are exact to the byte, and otherwise the unused pointer reserve is
left over.

**Known gap:** completion pairs by provider wire id, so it does nothing for the
Ollama wire format, whose results carry no id.

**Out of scope:** provenance-based pairing, failing before the auxiliary call
when the required set cannot fit, the 512-byte pointer reserve still hardcoded
in the deterministic `project` fallback, classifier-verdict parsing, and any
change to authority or to the validator.

## Step 27.13 — Operator-managed workspace profiles

**Branch:** `step-27.13-workspace-settings`

Add `/settings workspaces` with `/workspace` as its operator shortcut; keep
`/status workspace` read-only. Review canonical directory roots, a confined
command/write preset, a working directory inside the workspace, and an optional
default workspace. Save the exact reviewed snapshot with full-store CID
compare-and-set in the existing signed, encrypted approval store. Verify linked
before/after history on read and retain inverse edits. Apply saved authority only
in a new Newt process; `/restart` does not reload it. Protect operator keys,
configuration, and policy against model access and later grant expansion.

**Acceptance:** stale reviews and changed directory aliases fail closed;
unrelated missing profiles remain repairable. The model and noninteractive
surfaces cannot save profiles. Existing approvals, explicit launch choices,
network policy, and Build gates remain independently visible and enforced.
Deleting a profile neither erases its history nor revokes a running session.

**Platform validation:** native filesystem confinement is exercised on macOS.
Linux and Windows runtime qualification remains separate; this step does not
add sandbox capabilities missing from a platform backend.

**Out of scope:** live capability revocation/job draining, model-authored
authority changes, network-rule monitoring, and new platform sandbox backends.
See [saved workspace access](guide/workspace-settings.md).

### Status correction (2026-09-07) — measurement against the premise

Phase 27's premise is the nemotron-3-nano forensics, where hallucinated tool
names were the dominant failure. That forensic record is real and weak local
models remain a first-class target. What is corrected here is the *estimate of
what is left to build*. This corrects those estimates; it does not rescope the
goal.

Each row below records what was verified about one step, with the commit that
establishes it. Rows are not explained by a common cause: earlier drafts of this
note proposed three successive unifying accounts of *why* Phase 27 decayed
("written against a codebase that moved", a mis-attributed superseding issue,
and a "born stale" claim) and all three were refuted on review. The operational
facts survived every check; the explanations did not. So no account of the decay
is offered here — where two rows share no demonstrated common cause, they sit
side by side unexplained.

**One method note, because it is checkable rather than explanatory:**
`git log -S'<symbol>' --pretty='%h %ad %s' --date=short` answers "when did this
arrive" in one command, and would have settled several of the claims above
before they were written.

Rows below are in roadmap order, NOT ranked by importance. They are not of
equal weight — the `solve`-wiring row is an inactive code path while the others
are misleading sentences — but ordering them by value is a judgement about what
counts as important, which is an operator's call and has not been made. Read
them as a list, not a ranking.

- **27.1 is COMPLETE — it shipped WITH the bullet that describes it, in
  `7161c317` (#609), and was never ticked.** *(traced by reading.)* Every
  element the step describes exists and is wired ahead of the dispatch match:
  `resolve_tool_alias` and `AliasOutcome`
  (`newt-core/src/agentic/tools/catalog.rs`), called from three production
  sites in `tools.rs` (1834, 2414, 2499) and two in `catalog.rs`
  (`is_context_remaining_call`, `classify_phantom_reach`); the corrective
  `unknown_tool_message` with a Levenshtein `nearest_tool_name` suggestion,
  reached by the dispatch fallthrough arm; and `ALL_TOOL_NAMES` derived from
  `BASE_TOOL_NAMES` + `EXTENDED_TOOL_REGISTRY` as the single source of truth
  for `is_hallucination`, pinned bidirectionally by
  `tools_tests/helper_catalog.rs`. Coverage is 16 tests in
  `tools_tests/execute_aliases.rs`. The alias table spans roughly 14 families,
  well beyond the names the step enumerates.
  **What remained was one drift defect, fixed alongside this note** (a control
  test was run red-then-green; the output is not reproduced in this document,
  so treat this line as a pointer — the evidence lives in #2217)**:**
  `unknown_tool_message` restated its catalog as a string literal instead of
  deriving it, and had already drifted — nine of the ten base tools, silently
  omitting `request_permissions`. Scope, stated precisely: base tools carry no
  gate and `classify` makes them `ExposureClass::Kernel`, which exposure never
  drops, so `request_permissions` was advertised in **every** build and
  remained callable. The omission degraded only the recovery hint — the
  message a model reads once it has already lost the catalog did not mention
  the capability-grant path.

- **27.3's dup-guard half is implemented, and its presence-gate half has no
  condition to gate.** *(dup guard: traced by reading, commit date derived from
  `git show`. Absence of the gate condition: measured — `cargo tree` output
  below.)*
  `64d7b0f2` (#928, 2026-07-04) landed the repeat-call guard, and the
  identical-failed-call tracker with its redirect nudge lives in
  `newt-core/src/agentic/mod.rs`. No shell-availability gate exists anywhere in
  `newt-core` or `newt-cli` — and none is needed.

  **What the step assumes exists:** a build in which `run_command` is
  advertised to the model while the shell cannot execute anything — described
  at `tools.rs` as the stub-shell case, "the only crates.io-publishable
  configuration".

  **What was run to look for it** (resolution only; nothing compiled):

  ```
  cargo tree -p newt-agent --no-default-features -i agent-bridle-tool-shell -e features
  cargo tree -p newt-core  --no-default-features -i agent-bridle-tool-shell -e features
  ```

  **What both returned:** `agent-bridle-tool-shell` features `brush` and
  `carried-coreutils` are enabled — under the lean strip-down config and under
  newt-core's own leanest config. They come from the unconditional dependency
  edge at `newt-core/Cargo.toml`, and newt-core's `[features]` block forwards
  only `windows-appcontainer` and `macos-seatbelt` to agent-bridle, so no newt
  feature disables the shell backend. There is no `[patch]` section in the
  workspace, and `brush-ocap-core` / `brush-ocap-builtins` /
  `brush-ocap-coreutils-builtins` resolve from crates.io in `Cargo.lock`.

  **Therefore:** the configuration the presence gate would defend cannot be
  produced by any supported feature combination. A gate built for it could
  never fire, and its RED control could not be written, because the "before"
  state does not exist. The remaining half of 27.3 is not open work.

  The constraint recorded for whoever took the remaining half is retained for
  reference only: ten alias names rewrite to `run_command`, so gating it out of
  `ALL_TOOL_NAMES` would strand them on a name `is_hallucination` then rejects.

  **Addendum, 2026-11-24 UTC (#3160):** the observation above is historical.
  Core now has a default-on `confine` feature; selecting core alone without it
  removes every bridle crate from its normal/build closure and makes the confined
  shell route unavailable. This does not assert the runtime OCAP bypass; host
  admission still requires explicit bypass and the existing route/floor checks.
  Repository consumers retain core defaults. Catalog/alias and steering-text
  follow-up is separate; this addendum does not reopen 27.3 or claim the existing
  workspace patches are publishable. See
  [the feature decision](decisions/confine_feature.md).

- **27.4 is COMPLETE, and separately its TEXT is STALE — the two are different
  defects and must not be merged into one sentence.** *(derived — read from
  `git show` / `git log -S` output; traced by the 27.4 lane and re-verified
  here.)*
  *It is complete*: `5cd3257a` (#612,
  2026-06-23 17:33:17 — ten seconds after the bullet, same push) implemented
  both halves including the plan nudge. Never ticked. Do not build it.
  *The text is separately falsified*, which 27.1's is not: `e384bef7` (#715
  PR2 / #736, 2026-06-29) removed the `plan_set` / `plan_advance` the bullet
  names, six days after it was written; `7a8d176e` (#984, 2026-07-07) made
  `base_for` ignore its `BackendKind` argument (`_kind`, with the doc comment
  "defaults no longer branch on it"), superseding the backend branch the bullet
  describes, two weeks after. A stale comment at `newt-tui/src/lib.rs:8085`
  still asserts the superseded behaviour and is labelled "Step 27.4"; it was
  added by #612 itself and falsified by #984, not left behind by a later
  change. **Cite the commit `7a8d176e` / #984 for the supersession — NOT #727**,
  which is only the rationale issue named in a code comment; that conflation
  travelled through two lanes and an operator brief before anyone checked it.

- **The `headless` path never had the plan/scratchpad ledger wired in at all.**
  *(traced by reading, not executed.)* `TurnDriverConfig` carries no feature
  field; `apply_context_config` (`newt-cli/src/headless.rs:147`) does not copy
  `ContextConfig::features` — `features` appears zero times in `headless.rs`; and
  `driver.rs:583/584/604` hardcode `scratchpad: false`, `scratchpad_store:
  None`, `step_ledger: None`. This differs in kind from the rows around it:
  those are sentences that mislead a reader, this is an inactive feature set on
  the path `newt headless`, the eval harness, `newt-acp-worker`, and
  newt-as-a-wyvern-worker all take.
  **The limit of this claim, stated in the same breath as the claim:** it
  establishes the ledger was never live on that path. It does **not** establish
  that a live ledger would have prevented #2212's wasted calls — those were
  successful `text_search` / `read_file`, and nobody has re-run that task with
  features on. The gap is traced; the causal story is *believed*.

- **27.5 was the one row whose premise survived contact — and it is now
  FIXED.** *(Evidence lives in #2215 and #2216, not in this document. #2216's
  gate is reported to have been proven sensitive against the pre-fix commit
  rather than merely observed green after it — that is the grade the register
  asks for, and it is cited here, not confirmed here.)* It was a real defect (#2212): `outcome` and `status` were computed
  from the absence of an error, and a round-cap exit is not an error, so a run
  that exhausted its rounds reported itself completed. #2215 landed the fix —
  `solve_contract::outcome_label` now takes `end_reason` and matches it
  exhaustively, and `status` is derived from the outcome via `status_label`
  rather than computed beside it, so the two fields cannot drift again. This
  row is the phase's success case, not its failure: the one step whose premise
  held was actionable and got acted on.

Re-measure a Phase 27 step against the code before building it.

**Recommended order:** 27.2. **27.1, 27.3 and 27.4 are struck.** 27.1 and
27.4 are COMPLETE (each shipped in the same push as its own bullet and was
never ticked — see the status note above). **27.3 is complete too**: its
dup-guard half shipped in `64d7b0f2`, and its presence-gate half has no
condition to gate (measured — see the status note). **27.5 is also done**,
fixed by #2215.
Each remaining step carries the
acceptance contract (What / Test plan / Out of scope), wiremock'd Ollama mocks,
in-memory store fakes, and the coverage ratchet. A `newt-eval` BAT/UAT case
replays the real failing scenario ("persist context settings, then create the
branch") against a scripted model as the durable regression gate.

---

# The model-identity / card-capability train (2026-08) — #1818 → #1819 → #1820

Recorded out of step order (this ledger predates the train). It is **phase 1
of the public context seam** — the predecessor work epic #1805's
"Implementation order" sequences before #1803 and the server epic itself.

## PR 1 — model identity: names are labels, never evidence — **LANDED**

`0b3deae6` (#1818). Leading-reasoning behavior now comes from a declared
backend capability (inline `[backends.<name>.capability]`), never from
model-name matching; card-sourced capability starts in PR 2.

## PR 2 — named-card capability resolution — **LANDED**

`5228b6e0` (#1819). Exact typed card identity
(`ModelCardCatalog::resolve_exact`), slot-aligned backend resolution receipts
(declaration → operator drop-in → probe observation → CLI request),
destination-first capability decisions (`ResolvedCapabilities::for_route`),
typed refusals in the TUI and solve lanes, and `family_for_route` feeding
tenacity in both.

## PR 3 — tenacity exact-family migration — **open, CI green**

#1820 → PR #1821 (awaiting human review; GitHub wins on live state). Deletes
tenacity's model-name substring family inference; family flows only from
typed resolved-card metadata. Deliberate behavior loss (documented in
CHANGELOG): a cardless model whose name merely contains a configured
`[tenacity.families]` key now gets NO family — opt back in with a drop-in
card naming the family. Guarded by
`newt-core/tests/tenacity_exact_family_ratchet.rs`.

## Next in sequence (per epic #1805's "Implementation order")

1. **#1803 — Newt Markup**: the renderer-neutral interaction spine (first
   slice A0: inventory + ADR ratification).
2. **#1805 — pinned Codex app-server compatibility**, starting at **#1806**
   (pin the exact reference contract, traces, and compatibility matrix).

The forward sequencing lives in the root `ROADMAP.md` ("The context-seam →
server track"); this entry is the ledger record.

---

# Backlog — unscheduled candidates

Filed and triaged, not yet sequenced into a phase. Each entry links the issue and
the threads it must build *on*, so we don't grow parallel mechanisms — promote to a
phase when it's ready to schedule.

- **#3778 — semantic build fence: grant build authority at the spawn, not from
  command text** (`enhancement`, `ocap`, `harness`, GitHub milestone v0.9.0.
  GitHub wins on live state). Recognizing a build tool selects a candidate
  profile, and an existing grant or the operator's approval still decides
  whether it applies. The authorized profile is applied at the build tool's
  spawn, every other spawn and every shell file open on the line is checked
  against the ordinary grants, and the fence sets the build's environment
  instead of refusing command text. Not implemented. Build *on*, don't
  duplicate:
  - **the decision and its open questions** →
    `docs/decisions/semantic_shell_interception.md` (launchers such as `env`
    and `nice`, sandboxes that only narrow, engine coverage including
    Windows). Settle those before code.
  - **the spawn hook** → agent-bridle's `CaveatInterceptor` and
    `CommandBroker`. Do not add a second interception path or another text
    matcher.
  - **what it retires** → the build-fence selection in
    `newt-core/src/agentic/tools/build_shell.rs` and the cargo env allow-list
    from #3741. #3766 and PR #3774 are the open stopgap on that legacy path.
  - **the fork** → #3757 (upstream what the `brush-ocap` fork learned, parked
    until after v0.9.0). It lists the upstream threads for the hooks this
    depends on.

- **#565 — project skill-packs** (`enhancement`): first-class support for richer
  skill-pack layouts — `.claude/skills/<name>/SKILL.md` bridge stubs, `loads:`
  frontmatter resolving to source skills, project source trees, and `/skill-name
  args` slash dispatch — without rewriting them into a newt-specific format.
  Build *on*, don't duplicate:
  - **slash dispatch** → the command-plugin runtime's slash-registry
    (`docs/design/command_plugin_runtime.md`); `/skill-name` should route through
    that registry, not a parallel dispatcher.
  - **progressive disclosure** (index-first, bodies on demand, bridge→source) →
    coordinate with #546's `lookup`/skill-base substrate.
  - **authority** → `docs/decisions/ocap_confinement_model.md` + #560: a
    skill-pack's declared permissions/MCP are a *request*, granted only by the
    human; `loads:` must reject paths escaping the pack root (path-fence).
  - extends the existing `docs/decisions/agent-skills.md` foundation.

- **#1734 — companion train: Bridle authority ⇢ Kit + Module ⇢ events / panes /
  media ⇢ desktop + companion** (`enhancement`, design PR #1732,
  `docs/design/companion-roadmap.md`; all seven design docs are **Draft**).
  Voice I/O, a native desktop host, and an animated on-screen companion — each
  absent from the default feature set and never on the LEAN or wyvern paths.
  Centre of the design: *Kit* = what code/interface is available · *Module* =
  who is running + with what Grant · *Bridle* = what authority exists ·
  *Interface* = what can be composed · *Event* = what happened · *View* = how a
  host projects it. Merge gates are invariants, not weeks; one issue = one PR:
  - **Authority (existing, sole plane)** → Agent Bridle: host-minted granted
    `Caveats` (the *Grant*), `Gate::authorize`, `effective = granted.meet(required)`;
    principal identity + child attenuation already exist in `newt-identity`
    (`session_root` → `attenuate` → `enforced_caveats`). **Gate:** no second
    authority vocabulary anywhere in the train (no `KitPermissions`,
    `ModulePermissions`, panel topic permissions).
  - **A3 #1737 Kit + Module** → *Kit* = package / discovery / provenance
    (`newt-core/src/kit.rs` + `[bundles.*]`; manifest exports carry
    `required_authority: Caveats` as declaration only; artifact CIDs); *Module*
    = `AgentKey` principal + granted `Caveats` + kit instances + resource budget
    + mailbox + lifecycle. **Gate:** `child ⊑ parent` via `newt_identity::attenuate`;
    trust matrix stated (native dylib = trusted-only; WASM / subprocess / remote
    = constrained). *Not* `newt-kit`/`newt-module` authority crates.
  - **A1 #1735 normalized event model** → typed `ResponseEvent` stream from
    provider adapters (`newt-inference`); the tag parser (`ThinkFilter` lineage,
    config-driven per-provider table) is a compatibility adapter for text-only
    models. **Gate:** TTS never receives `Reasoning` unless explicitly routed;
    voice fails closed on malformed/unclosed markup; no duplicate re-emit.
    Grounds #1506 / #1014 / #860.
  - **A2 #1736 presentation extension** → panes declare state/events/actions;
    each host (RichTUI via a generalised `PaneOutcome`, newt-web HTMX+SSE,
    desktop WebView) owns rendering; panes receive scoped handles, not buses.
    Coordinate with #1673 / #1669. **Gate:** no ratatui types in a
    "host-neutral" contract; `plain_scroller_tui.md` carve-out amended.
  - **B #1738 / #1739 / #1740 media pipeline (speech)** → session-oriented
    STT/TTS over `AudioFrame`; `SpeechTimeline` (words/phonemes/visemes/markers);
    VAD separate from STT; capture/playback capability handles distinct from
    provider network authority; local providers on the weekly tier.
  - **C #1741 desktop** → Tauri host = sidecar newt-web server + loopback
    HTTP/SSE + WebView (HTMX); Tauri v2 capabilities = WebView→native
    boundary, Bridle = agent→resource boundary; privileged side owns mic
    capture; signed updater. Workspace-excluded crate like newt-web.
  - **D #1742 companion** → `PresenceSnapshot` of orthogonal dimensions with a
    `PrincipalId` actor; model expression tags are untrusted
    `PresentationHint`s mapped by policy to approved animations; downstream of
    `ResponseEvent` + turn state; open rig format (Cubism/Spine out).
  - **#1743** exec/MCP interrupt audit follow-ups
    (`docs/findings/2026-08-exec-mcp-interrupt-audit.md`).

- **drake-foreman dispatch:** each step's branch is the unit of work. The
  goal posted to drake should be the contents of that step's section. The
  worker LLM produces a patch on a fresh checkout of `main`.
- **Coverage drift:** the first PR (Step 0.3) installs the gate. If a later
  step would drop coverage below 80%, the CI fails and the PR cannot merge.
  This is intentional — it forces tests to land with the code.
- **Sequencing:** Phases run mostly in order. Within a phase, steps are
  usually sequential. Phases 3 and 4 can be parallel; Phases 7 and 8 can
  be parallel; Phase 12 can run in parallel with anything from Phase 8+.
- **PR review:** low-risk steps (most of these — scoped, tested, no infra
  change) follow the workspace policy: auto-merge after CI green if labelled
  `risk:low`. High-risk steps (Phase 0, Phase 11, Phase 12.3) need human
  review.
- **Bookkeeping:** as each step lands, tick it in this file or in the linked
  GitHub Project board (TBD when remote exists).

Model: GPT-6 | Harness: Codex | Operator: S Hartsock | Time: 17:30 EDT | Date: 2026-09-15

Model: GPT-6 | Harness: Codex | Operator: S Hartsock | Time: 11:30 EDT | Date: 2026-09-16

Model: GPT-6 | Harness: Codex | Operator: Shawn Hartsock | Time: 16:52 EDT | Date: 2026-09-16

Model: GPT-6 | Harness: Codex CLI v0.154.0 | Operator: Shawn Hartsock | Time: 18:19 EDT | Date: 2026-09-16

Model: GPT-6 | Harness: Codex CLI v0.154.0 | Operator: Shawn Hartsock | Time: 18:41 EDT | Date: 2026-09-16

Model: GPT-6 | Harness: Codex CLI v0.154.0 | Operator: Shawn Hartsock | Time: 21:03 EDT | Date: 2026-09-16

Model: GPT-6 | Harness: Codex CLI v0.154.0 | Operator: Shawn Hartsock | Time: 22:51 EDT | Date: 2026-09-16

Model: GPT-6 | Harness: Codex CLI v0.154.0 | Operator: Shawn Hartsock | Time: 23:19 EDT | Date: 2026-09-16

Model: GPT-6 | Harness: Codex CLI v0.154.0 | Operator: S Hartsock | Time: 15:24 EDT | Date: 2026-09-17

Model: GPT-6 | Harness: Codex CLI v0.154.0 | Operator: S Hartsock | Time: 19:26 EDT | Date: 2026-09-17

Model: GPT-6 | Harness: Codex CLI v0.154.0 | Operator: S Hartsock | Time: 21:43 EDT | Date: 2026-09-17

Model: GPT-6 | Harness: Codex CLI v0.154.0 | Operator: S Hartsock | Time: 22:47 EDT | Date: 2026-09-17
