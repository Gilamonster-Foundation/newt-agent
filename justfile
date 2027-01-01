# newt-agent — task runner
#
# PIPELINE PARITY: This justfile is the local mirror of the CI pipeline
# defined at .github/workflows/ci.yml (added in Step 0.3). The pre-push
# hook at .githooks/pre-push (added in Step 0.2) calls `just check` and
# `just cov-ci` — keep all three in lock-step.
#
# Quick reference:
#   just            — list available recipes (default)
#   just check      — full local gate (fmt + clippy + test)
#   just cov        — local coverage with HTML report
#   just cov-ci     — coverage with 80% gate, lcov output (CI mode)
#   just install-hooks — wire .githooks/ as the repo's hooks path and
#                        rewrite GitHub pushes to HTTPS (#276)

set windows-shell := ["powershell.exe", "-NoProfile", "-Command"]

PYTHON := if os() == "windows" { "python" } else { "python3" }

default:
    @just --list

# --- Build ---

# Default debug build for the whole workspace.
build:
    cargo build --workspace

# Optimized release build for the whole workspace.
release:
    cargo build --workspace --release --features newt-agent/mesh

# Build against arbitrary agent-bridle + agent-mesh branches from sibling checkouts.
# This is a local, ephemeral test workflow:
#   1) temporarily check out the requested branches in ../agent-bridle and ../agent-mesh
#   2) relax version caps in this tree to "*" so local sibling crates can satisfy workspace deps
#   3) add temporary `[patch.crates-io]` for agent-bridle + agent-mesh-protocol
#   4) run `cargo build --workspace`
#   5) restore all modified manifests and original branches.
#
# Example:
#   just build-agent-stack main fix/mesh-proxy
[unix]
build-agent-stack AGENT_BRIDLE_BRANCH="main" AGENT_MESH_BRANCH="main":
    python3 scripts/build_agent_stack.py --agent-bridle-branch="{{AGENT_BRIDLE_BRANCH}}" --agent-mesh-branch="{{AGENT_MESH_BRANCH}}" "{{justfile_directory()}}"

# Run cargo, falling back to a plain local build when the sccache wrapper
# can't start (its startup check fails when the remote cache is unreachable
# or answers 5xx, and cargo would otherwise abort the whole build).
# Only RUSTC_WRAPPER / CARGO_BUILD_RUSTC_WRAPPER are detected. Cargo config-only
# wrappers are out of scope; bypass those with `RUSTC_WRAPPER= just install`.
[positional-arguments]
_cargo *args:
    #!/usr/bin/env bash
    set -euo pipefail
    # Unset and explicitly empty overrides have different Cargo semantics.
    if [ -n "${RUSTC_WRAPPER-${CARGO_BUILD_RUSTC_WRAPPER-}}" ]; then
        exec python3 scripts/cargo_wrapper.py "$@"
    fi
    exec cargo "$@"

# Install newt + newt-mcp-server release binaries to DEST (default: ~/bin).
# The rich TTY inline surface (issue #416) is a DEFAULT feature, so plain
# `just install` already gives you the rich editor — no flag needed.
# Override dest:           just install /usr/local/bin
# Extra features:          just install ~/bin some-crate/some-feature
# Lean / strip-down build: just install-lean   (lean crossterm box, wyvern tier)
install dest=`echo $HOME/bin` features="":
    @just _cargo build --release --bin newt --bin newt-mcp-server --features newt-agent/mesh{{ if features == "" { "" } else { "," + features } }}
    @just _place-binaries {{dest}}
    @echo "Installed: {{dest}}/newt  {{dest}}/newt-mcp-server {{ if features == "" { "" } else { "[features: " + features + "]" } }}"
    @case ":$PATH:" in *":{{dest}}:"*) ;; *) echo "Note: {{dest}} is not in PATH — add:  export PATH={{dest}}:\$PATH" ;; esac
    @just _warn-if-shadowed newt {{dest}}
    @just _warn-if-shadowed newt-mcp-server {{dest}}

# Install the newt-web HTMX cockpit beside newt (default: ~/bin), so
# `newt web` finds it. newt-web is deliberately NOT a workspace member
# (decision D1 in docs/decisions/newt_web_htmx.md) — it builds with its own
# manifest/lock, and its target dir is resolved the same
# honor-configured-target-dir way `_place-binaries` does.
install-web dest=`echo $HOME/bin`:
    @just _cargo build --release --manifest-path newt-web/Cargo.toml
    mkdir -p {{dest}}
    rm -f {{dest}}/newt-web
    target_dir="$(cargo metadata --no-deps --manifest-path newt-web/Cargo.toml --format-version 1 | python3 -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])')"; \
        cp "$target_dir/release/newt-web" {{dest}}/newt-web
    @if command -v codesign >/dev/null 2>&1; then codesign --force --sign - {{dest}}/newt-web && echo "re-signed ad-hoc (macOS AMFI)"; fi
    @echo "Installed: {{dest}}/newt-web — launch with \`newt web\`"
    @just _warn-if-shadowed newt-web {{dest}}

# Install the LEAN strip-down build (hand-rolled crossterm lean box, no rich TTY
# surface) — the wyvern/headless tier. Same as `just install` but with
# `--no-default-features`.
install-lean dest=`echo $HOME/bin`:
    @just _cargo build --release --no-default-features --bin newt --bin newt-mcp-server
    @just _place-binaries {{dest}}
    @echo "Installed (lean, no rich-tui): {{dest}}/newt  {{dest}}/newt-mcp-server"
    @just _warn-if-shadowed newt {{dest}}

# Place freshly built release binaries into DEST with a CLEAN inode and (on
# macOS) a fresh ad-hoc signature. Why not a plain `cp` over the old binary:
# on Apple Silicon, overwriting a running/launched binary in place invalidates
# the ad-hoc code signature the kernel's AMFI launch cache remembers, so the
# NEXT launch dies with "Killed: 9" even though `codesign -v` still passes on
# disk. Removing first gives a new inode; re-signing ad-hoc clears the cache.
# `codesign` exists only on macOS, so the re-sign is a no-op elsewhere.
#
# Resolve the copy source through `cargo metadata`: unlike
# ${CARGO_TARGET_DIR:-target}, this also honors `[build] target-dir` in workspace
# or user Cargo config. That prevents installing a stale local binary when the
# fresh build landed in a configured shared target directory.
_place-binaries dest:
    mkdir -p {{dest}}
    rm -f {{dest}}/newt {{dest}}/newt-mcp-server
    target_dir="$(cargo metadata --no-deps --format-version 1 | python3 -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])')"; \
        cp "$target_dir/release/newt" {{dest}}/newt; \
        cp "$target_dir/release/newt-mcp-server" {{dest}}/newt-mcp-server
    @if command -v codesign >/dev/null 2>&1; then codesign --force --sign - {{dest}}/newt {{dest}}/newt-mcp-server && echo "re-signed ad-hoc (macOS AMFI)"; fi

# PATH-precedence check: being IN PATH is not enough — an older binary of the
# same name earlier in PATH (a forgotten `cargo install` in ~/.cargo/bin is the
# classic) silently shadows a fresh install, and every launch runs stale code.
# Detected in the field: a `cargo install`ed newt 0.6.8 shadowing 0.8.0.
_warn-if-shadowed name dest:
    @found="$(command -v {{name}} 2>/dev/null || true)"; \
        if [ -n "$found" ] && [ "$found" != "{{dest}}/{{name}}" ]; then \
            echo "WARNING: '{{name}}' resolves to $found — earlier in PATH than {{dest}}/{{name}}, so a stale binary SHADOWS this install."; \
            echo "         Remove it (e.g. \`cargo uninstall newt-agent\` for a ~/.cargo/bin copy) or reorder PATH."; \
        fi

# Remove the binaries `just install` placed in DEST (default: ~/bin) — the
# inverse of `just install`, so you can guarantee which build is on PATH.
uninstall dest=`echo $HOME/bin`:
    rm -f {{dest}}/newt {{dest}}/newt-mcp-server
    @echo "Removed newt + newt-mcp-server from {{dest}}"

# Remove all Cargo build artefacts (force a clean rebuild / free disk space).
#
# Runs without the sccache wrapper: Cargo asks the compiler for `rustc -vV` even to
# clean, and through a wrapper that call fails whenever the cache is unreachable or
# rejects the credentials. Recent Cargo (seen on 1.99) also stores that failure in
# `target/.rustc_info.json` and replays it on every later command, so a transient cache
# problem blocked `clean`, the one command that would also have discarded the poisoned
# file. Cleaning needs no cache.
clean:
    RUSTC_WRAPPER= CARGO_BUILD_RUSTC_WRAPPER= cargo clean

# --- Test ---

# Run every test in the workspace.
#
# `--features newt-data/kernel` turns on the Phase 21.3 live-kernel transport so
# newt-data's kernel tests (the pure iopub accumulator + the mock-websocket
# `rest.rs` suite) actually run. The feature is off by default (it pulls a
# websocket/TLS stack), so without this flag those tests are silently skipped.
# A workspace-level feature flag only affects crates that declare it; the rest
# build unchanged.
test:
    # PIPELINE PARITY: mirrors ci.yml. `newt-interaction/schema` is
    # off by default (schemars must not enter the runtime closure) and is
    # enabled here so the published schemas cannot go stale unnoticed.
    cargo test --workspace --features newt-data/kernel,newt-interaction/schema

# The cross-crate tripwire: the e2e goldens in newt-eval that capture
# newt-tui's and newt-core's OBSERVABLE surface — the help text, the MCP
# handshake, an ACP reply.
#
# These exist because a per-crate run cannot catch them. `cargo test -p
# newt-tui` is what you reach for while working in newt-tui, and it is
# structurally blind to a golden that lives in newt-eval and captures the
# built binary. That gap has now cost two CI round-trips on the same test
# (#2040, #2047), both from a one-line help edit.
#
# Seconds, not the several minutes `just check` takes, so there is no excuse
# to skip it before a push that touched a user-visible surface.
#
#   just goldens              # verify
#   NEWT_GOLDEN_UPDATE=1 just goldens   # re-record, then READ THE DIFF
goldens:
    cargo test -p newt-eval --test mock_e2e golden

# --- Lint & format ---

# Apply rustfmt to the whole workspace.
fmt:
    cargo fmt --all

# Lint with the workspace's clippy config; zero-warnings gate.
# `--features newt-data/kernel` so the Phase 21.3 kernel code + tests are linted.
lint:
    cargo clippy --workspace --all-targets --features newt-data/kernel,newt-interaction/schema -- -D warnings

# Regenerate Cargo.lock from scratch (authoritative resolution).
# Run this after adding or changing dependencies so the lock file matches
# what CI's `--locked` flag validates against.
lock:
    cargo generate-lockfile

# Real CPython consumer, mirrored by .github/workflows/harness-python.yml.
# Separate from the Rust push gate because it needs uv and a Python interpreter.
[unix]
harness-python:
    #!/usr/bin/env bash
    set -euo pipefail
    cd agent-harness-py/tests/consumer
    python3 check_dependencies.py
    cargo fmt --manifest-path Cargo.toml -- --check
    cargo clippy --manifest-path Cargo.toml --all-targets --locked -- -D warnings
    uv venv --allow-existing --python "$(command -v python3)" .venv
    VIRTUAL_ENV="$PWD/.venv" uv tool run --from 'maturin>=1.7,<2.0' maturin develop --locked
    .venv/bin/python smoke.py

# fmt-check, lint, and test — the local equivalent of CI.
# PIPELINE PARITY: must match .github/workflows/ci.yml. Runs all three even if
# an earlier one fails (a fmt failure must not mask a clippy failure), matching
# the `if: always()` on CI's clippy step; exits non-zero if any failed.
[unix]
check:
    #!/usr/bin/env bash
    # Pin checks run here. CI runs just mutations in a separate workspace copy.
    set -uo pipefail
    rc=0
    npm --prefix npm test || rc=1
    python3 scripts/test_cargo_fallback.py || rc=1
    python3 scripts/test_pre_push.py || rc=1
    python3 scripts/test_changed_scope.py || rc=1
    python3 scripts/test_commit_identity.py || rc=1
    cargo fmt --all -- --check || rc=1
    cargo clippy --workspace --all-targets --features newt-data/kernel,newt-interaction/schema -- -D warnings || rc=1
    # PIPELINE PARITY: mirrors ci.yml (see the note in `test`).
    cargo test --workspace --features newt-data/kernel,newt-interaction/schema || rc=1
    # rich-tui (issue #416) is now a DEFAULT feature (amphibian: comfortable by
    # default, strip for the water), so the workspace clippy/test above already
    # cover it. Guard the LEAN strip-down build instead — the wyvern/headless
    # tier (`--no-default-features`) must still compile + lint clean.
    cargo clippy -p newt-agent --no-default-features --all-targets -- -D warnings || rc=1
    # LEAN TEST GATE (#1409). The clippy line above only *lints* the lean tier,
    # and `-p newt-agent` never compiles newt-tui's own test targets at all, so
    # until now no gate had ever EXECUTED the lean surface's tests.
    #
    # Measured 2026-07-26: newt-tui's only default feature is `confine` (#4018), so
    # `cargo test -p newt-tui` alone IS the lean configuration. It runs 584
    # tests; under the workspace default (newt-cli unifies rich-tui + live-spill
    # on) it runs 696. The 112-test delta is rich-only — and the 584 lean tests
    # had never been run by the justfile, the pre-push hook, or CI.
    #
    # Both configurations are green as of this commit. These two lines are a
    # ratchet that keeps them that way while #1408 consolidates terminal
    # ownership underneath them.
    cargo test -p newt-agent --no-default-features || rc=1
    cargo test -p newt-tui || rc=1
    # PIPELINE PARITY: mirrors the "clippy (newt-core lean tier, markdown off)"
    # step in ci.yml's lean job. #1890 — the lean `-p newt-agent`
    # line above is clean and always was, so newt-core's OWN lean config had no
    # gate and had stopped COMPILING (an unresolved `markup::spans` import, not
    # a lint). The wyvern tier depends on this configuration; it is why
    # `markup::plain` and `markup::table` are unconditional. Clippy only — see
    # the ci.yml step's comment: the lean tests are the same ungated tests the
    # workspace run already covers, and they include a real-file-lock test
    # (dock_registry) seen failing under load. `confine` is a default feature
    # too (#3160), so the line names it: it stays the markdown-off gate.
    cargo clippy -p newt-core --no-default-features --features confine --all-targets -- -D warnings || rc=1
    # PIPELINE PARITY: mirrors the "clippy (newt-core, confine off)" step in
    # ci.yml's lean job (#3160): every default feature but `confine`. `-p
    # newt-core` alone: features are additive, so `--workspace`, or a second
    # crate that takes newt-core's defaults, turns `confine` back on. The probe
    # that follows that step in CI is not repeated here.
    cargo clippy -p newt-core --no-default-features --features markdown --all-targets -- -D warnings || rc=1
    # PIPELINE PARITY: mirrors ci.yml's "test (newt-core, confine off)" guard
    # and filters. HOOK PARITY: .githooks/pre-push names this off-only selection
    # as CI-only relative to its default builds. Keep listing errors fatal to
    # this check and preserve the recipe's aggregate failure status.
    confine_off_tests() {
      cargo test -p newt-core --no-default-features --features markdown --lib -- confine_off route_selection_tests build_shell::tests exec_floor_permits_ exec_floor_refuses_ shadow_records_iff "$@"
    }
    confine_off_gate() {
      local listed ignored count ignored_count
      listed=$(confine_off_tests --list) || return 1
      ignored=$(confine_off_tests --list --ignored) || return 1
      count=$(printf '%s\n' "$listed" | awk '/confine_off.*: test$/ { n++ } END { print n+0 }')
      ignored_count=$(printf '%s\n' "$ignored" | awk '/confine_off.*: test$/ { n++ } END { print n+0 }')
      if [ "$((count - ignored_count))" -lt 18 ]; then
        echo "confine-off guard: need at least 18 nonignored off-only tests; listed $count, ignored $ignored_count" >&2
        return 1
      fi
      confine_off_tests
    }
    confine_off_gate || rc=1
    # PIPELINE PARITY: mirrors the "clippy (newt-mcp-server, confine off)" and "test
    # (newt-mcp-server, confine off)" steps in ci.yml's lean job (#3160). `-p
    # newt-mcp-server` alone: features are additive, so a second package that takes the
    # crate's defaults turns `confine` back on. The `cargo tree` probe that follows them in
    # CI is not repeated here.
    cargo clippy -p newt-mcp-server --no-default-features --all-targets -- -D warnings || rc=1
    cargo test -p newt-mcp-server --no-default-features || rc=1
    # PIPELINE PARITY: mirrors the "test (newt-interaction, inward protocol
    # layer)" step in .github/workflows/ci.yml's lean job. newt-interaction
    # (#1828) is the inward protocol layer and must build with no feature at
    # all — the configuration the wyvern/headless tier leaves it in.
    cargo test -p newt-interaction --no-default-features || rc=1
    # PIPELINE PARITY: mirrors the "clippy (newt-mcp-client, confine off)" and "test
    # (newt-mcp-client, confine off)" steps in ci.yml's lean job (#3160). `-p
    # newt-mcp-client` alone: features are additive, so a second package that takes the
    # crate's defaults turns `confine` back on. The `cargo tree` probe that follows them in
    # CI is not repeated here.
    cargo clippy -p newt-mcp-client --no-default-features --all-targets -- -D warnings || rc=1
    cargo test -p newt-mcp-client --no-default-features || rc=1
    # PIPELINE PARITY: mirrors the "clippy (newt-tui, confine off)" and "test (newt-tui,
    # confine off)" steps in ci.yml's lean job (#4018). `-p newt-tui` alone, as above.
    cargo clippy -p newt-tui --no-default-features --all-targets -- -D warnings || rc=1
    cargo test -p newt-tui --no-default-features || rc=1
    # PIPELINE PARITY: mirrors the "cross-language conformance (external
    # consumer)" step in .github/workflows/ci.yml. Pure stdlib Python, ~0.5s.
    # `--self-test` pins its BLAKE3 against the published vectors, `verify`
    # re-derives every golden id independently, and `check` proves the
    # committed external responses are still what that consumer produces.
    python3 newt-interaction/conformance/newt_conformance.py --self-test >/dev/null || rc=1
    python3 newt-interaction/conformance/newt_conformance.py verify >/dev/null || rc=1
    python3 newt-interaction/conformance/newt_conformance.py check >/dev/null || rc=1
    # Cheap (~0.1s) and catches the class readme-check cannot see: a dead link
    # between two docs, or source citing a document that no longer exists.
    python3 scripts/docs_check.py --self-test >/dev/null || rc=1
    python3 scripts/docs_check.py --quiet || rc=1
    python3 scripts/docs_check.py --deleted-refs origin/main --quiet || rc=1
    # PIPELINE PARITY: mirrors the "eval self-tests (eval-selftest)" step in
    # .github/workflows/ci.yml's lint job.
    just eval-selftest >/dev/null || rc=1
    exit $rc

[windows]
check:
    $rc = 0; npm --prefix npm test; if ($LASTEXITCODE -ne 0) { $rc = 1 }; cargo fmt --all -- --check; if ($LASTEXITCODE -ne 0) { $rc = 1 }; cargo clippy --workspace --all-targets --features newt-data/kernel,newt-interaction/schema -- -D warnings; if ($LASTEXITCODE -ne 0) { $rc = 1 }; cargo test --workspace --features newt-data/kernel,newt-interaction/schema; if ($LASTEXITCODE -ne 0) { $rc = 1 }; cargo clippy -p newt-agent --no-default-features --all-targets -- -D warnings; if ($LASTEXITCODE -ne 0) { $rc = 1 }; cargo test -p newt-agent --no-default-features; if ($LASTEXITCODE -ne 0) { $rc = 1 }; cargo test -p newt-tui; if ($LASTEXITCODE -ne 0) { $rc = 1 }; python3 scripts/docs_check.py --self-test; if ($LASTEXITCODE -ne 0) { $rc = 1 }; python3 scripts/docs_check.py --quiet; if ($LASTEXITCODE -ne 0) { $rc = 1 }; exit $rc

# CI runs these known defects separately from the normal checks.
mutations:
    cargo test -p newt-core --test mutation_pins
    cargo test -p newt-core --test mutations -- --ignored --nocapture

# Mirrors the installer tests in ci.yml's test-npm and macos jobs.
# The shim sources and tests use only Node's standard library.
npm-test:
    npm --prefix npm test

# Documentation reference check: every relative link under docs/ resolves, and
# every docs/....md path cited from a Rust comment exists. Runs inside `just
# check` and in CI; this recipe is the verbose form for working on the corpus.
docs-check:
    python3 scripts/docs_check.py --self-test
    python3 scripts/docs_check.py
    # Retirement sweep against the trunk: nothing may still NAME a document
    # this branch deletes. No-op on main itself (nothing deleted vs origin/main).
    python3 scripts/docs_check.py --deleted-refs origin/main

# README staleness lint (#1023): the README states invariants and links to
# live sources of truth — it must never carry operator-local paths, cluster
# hostnames, or time-anchored phrasing that rots. Candidate release-gate step.
[unix]
readme-check:
    #!/usr/bin/env bash
    set -uo pipefail
    rc=0
    # Forbidden: private/local paths, redacted infra, staleness vocabulary.
    patterns=(
        '~/workspaces' '~/\.claude' 'REDACTED'
        'for now' 'coming soon' 'recently' 'planned as a follow-up'
        'now includes' 'will soon'
    )
    for p in "${patterns[@]}"; do
        if grep -Einq "$p" README.md; then
            echo "readme-check: forbidden pattern '$p' in README.md:" >&2
            grep -Ein "$p" README.md >&2
            rc=1
        fi
    done
    # Every relative markdown link target must exist in the repo.
    while IFS= read -r target; do
        [ -e "$target" ] || { echo "readme-check: dead link ./$target" >&2; rc=1; }
    done < <(grep -oE '\]\(\./[^)#]+' README.md | sed 's/](\.\///')
    exit $rc

# Terminal-Bench scoreboard (release process). `bench-ingest` appends a Harbor
# run's per-task rewards to the manifest; `bench-gate` enforces the per-model
# no-regression ratchet (exit 3 on a drop); `bench-publish` rewrites the README
# scoreboard table. Every release: ingest → gate → publish. See
# scripts/eval/bench_scoreboard.py (`just eval-selftest` for its unit tests).
# Trailing FLAGS pass through to the script, e.g. `--allow-incomplete` (#2316).
bench-ingest RUN_DIR MODEL FAMILY VERSION WINDOW DATE *FLAGS:
    python3 scripts/eval/bench_scoreboard.py ingest {{RUN_DIR}} \
        --model {{MODEL}} --family {{FAMILY}} --version {{VERSION}} \
        --window {{WINDOW}} --date {{DATE}} {{FLAGS}}

# The gate reads its score from the run dir so coverage is checked; a hand-typed
# score needs `bench_scoreboard.py gate --score S --unverified-score` (#2316).
bench-gate MODEL RUN_DIR *FLAGS:
    python3 scripts/eval/bench_scoreboard.py gate --model {{MODEL}} --run-dir {{RUN_DIR}} {{FLAGS}}

# docs/terminal-bench.md carries MEASURED models only (`--no-queued`) — the scoreboard is
# the bragging right, not the to-do list. The full roster-tracking table, with
# queued models and per-run provenance, is published by gilamonster-bench.
bench-publish:
    python3 scripts/eval/bench_scoreboard.py render --readme docs/terminal-bench.md --no-queued

# Offline eval-ingestion self-tests (#2316): fixture Harbor runs through
# parse_run and cross-tab.py. Stdlib Python, well under a second. The ratchet
# row consumers (#2317) run their own offline self-tests: no gh, no models.
# The container adapter's lane tests (test_lanes.py) import `harbor`, which is not
# installed here or in CI: the test-only stub under
# scripts/eval/harbor/tests/stubs stands in for it.
# HOOK PARITY: runs inside `just check`; mirrors the "eval self-tests
# (eval-selftest)" step in .github/workflows/ci.yml. Add a line to both.
eval-selftest:
    python3 -m unittest discover -s scripts/eval/tests -v
    python3 scripts/eval/bench_scoreboard.py --self-test
    PYTHONPATH=scripts/eval/harbor python3 -m unittest discover -s scripts/eval/harbor/tests -t scripts/eval/harbor/tests -p 'test_tb_campaign.py'
    PYTHONPATH=scripts/eval/harbor:scripts/eval/harbor/tests/stubs python3 -m unittest discover -s scripts/eval/harbor/tests -t scripts/eval/harbor/tests -p 'test_lanes.py'
    bash scripts/eval/sweep.sh --self-test
    bash scripts/eval/file-regressions.sh --self-test

# Build + test the out-of-workspace newt-mesh crate. Requires the
# sibling `../agent-mesh/` checkout. Not run by `just check` /
# CI — see docs/decisions/mesh_integration.md.
#
# Mirrors the mesh-integration per-PR gate: `cargo test` skips the
# `#[ignore]`d live-transport round-trip tests (flaky pending agent-mesh
# #61/#62, #1190). To exercise the live transport locally, append
# `-- --include-ignored` (that's the nightly/dispatch lane).
check-mesh:
    cargo fmt --manifest-path newt-mesh/Cargo.toml -- --check
    cargo clippy --manifest-path newt-mesh/Cargo.toml --all-targets -- -D warnings
    cargo test --manifest-path newt-mesh/Cargo.toml
    cargo clippy --locked -p newt-agent -p newt-identity -p newt-tui --features newt-agent/mesh --all-targets -- -D warnings
    cargo test --locked -p newt-agent -p newt-identity -p newt-tui --features newt-agent/mesh --lib --test terminal_exit_pty -- dock session::mesh

# --- Security audit (A1) ---

# Security advisory gate. Fails on any RustSec advisory NOT in the tracked
# ignore-list (.cargo/audit.toml — pre-existing transitive advisories, issue
# #656). PIPELINE PARITY: mirrors the "Security audit (cargo-audit)" job in
# .github/workflows/ci.yml and the .githooks/pre-push hook. Local best-effort:
# skips (with a note) if cargo-audit isn't installed — CI is the hard gate.
audit:
    #!/usr/bin/env bash
    set -uo pipefail
    if ! cargo audit --version >/dev/null 2>&1; then
        echo "[audit] cargo-audit not installed — skipping locally (CI enforces it)."
        echo "        install: cargo install cargo-audit"
        exit 0
    fi
    cargo audit

# --- MSRV (A2) ---

# MSRV gate: the workspace — lib, bin AND test targets — must compile on the
# declared rust-version ([workspace.package] in Cargo.toml — the ONE place the
# number lives; this recipe and CI read it). PIPELINE
# PARITY: mirrors the MSRV job in .github/workflows/ci.yml and
# the .githooks/pre-push hook. `--all-targets` is what makes dev-dependencies
# count (#2161): without it they resolve but never build, so their
# rust-version is never enforced and the floor can drift under the tests.
# The feature flags match `just test` and the CI test/lint jobs: a kernel- or
# schema-gated dependency is otherwise never resolved here at all.
# Local best-effort: needs rustup + the declared toolchain; skips (with a note)
# otherwise — CI is the hard gate.
msrv:
    #!/usr/bin/env bash
    set -uo pipefail
    msrv=$(sed -n 's/^rust-version = "\(.*\)"/\1/p' Cargo.toml | head -1)
    if ! rustup toolchain list 2>/dev/null | grep -q "^${msrv}"; then
        echo "[msrv] rust ${msrv} toolchain not installed — skipping locally (CI enforces it)."
        echo "        install: rustup toolchain install ${msrv}"
        exit 0
    fi
    cargo +"${msrv}" check --workspace --all-targets --features newt-data/kernel,newt-interaction/schema

# --- Coverage ---
#
# Coverage is gated at 80% workspace-wide from Step 0.3 onward. The
# `cov` recipe is for local exploration (HTML report under
# target/llvm-cov/html/index.html); `cov-ci` is what the pipeline runs.

# Generate an HTML coverage report for human review.
# `--features newt-data/kernel` so the Phase 21.3 kernel module + its tests are
# instrumented (otherwise the kernel code is built — via newt-mcp-data — but its
# own tests never run, falsely tanking the kernel files' coverage).
cov:
    cargo llvm-cov --workspace --features newt-data/kernel --html
    @echo "HTML report at target/llvm-cov/html/index.html"

# CI-mode coverage: emit lcov + enforce the current floor.
# PIPELINE PARITY: must match the coverage job in .github/workflows/ci.yml.
#
# The floor RATCHETS UP — never down — as the codebase grows. The
# roadmap targets 80% workspace-wide; bootstrap baseline was 15%
# (Step 0.3 landed the workflow before there was enough code to
# justify 80%), ratcheted to 75% in the stdio-safety PR, and to the
# roadmap's 80% in the tuning-writeback PR.
# Each PR that adds tests should also bump this threshold higher;
# each PR that adds untested code will fail the gate.
#
# pyo3_module.rs files are excluded: they only compile under the
# `pyo3` cargo feature (umbrella `newt-agent-py` crate turns it on)
# and have their own pytest suite at newt-agent-py/tests/. Counting
# them as zero-coverage in the default-feature build would falsely
# tank the workspace number.
#
# Why we don't rely on cargo-llvm-cov's --fail-under-lines:
# issue #100 caught it silently exit-0'ing on a sub-floor commit
# (cargo-llvm-cov 0.8.5 ignores --fail-under-lines when --lcov
# --output-path is set, and `report --summary-only --fail-under-lines`
# is also unreliable in that version). We instead parse the TOTAL
# line from `report --summary-only` and gate in shell — deterministic,
# version-independent, and the measured percentage is always visible.
[unix]
cov-ci:
    #!/usr/bin/env bash
    set -euo pipefail
    floor=80
    # Pin the target dir to THIS checkout. A shared/inherited CARGO_TARGET_DIR
    # is how a sibling worktree's profraw leaks into the report (0%-coverage
    # ghost files tanking the total — the CLAUDE.md shared-target hazard).
    # Pinning kills the contamination at the source. The earlier fix — adding
    # `\.worktrees/` to the ignore regex — matched against ABSOLUTE paths, so
    # any checkout living under a `.worktrees/` directory (the workspace's own
    # agent-worktree convention) filtered out its ENTIRE repo and failed the
    # gate at -%. CI (clean checkout, no shared target) never saw either bug.
    export CARGO_TARGET_DIR="$(pwd)/target"
    cargo llvm-cov --workspace --features newt-data/kernel --no-report
    cargo llvm-cov report --lcov --output-path lcov.info --ignore-filename-regex 'pyo3_module\.rs$'
    summary=$(cargo llvm-cov report --summary-only --ignore-filename-regex 'pyo3_module\.rs$')
    echo "$summary"
    # TOTAL row columns: regions missed cov% funcs missed cov% lines missed cov% ...
    # Line coverage is column 10 (3rd "Cover" column).
    line_cov=$(printf '%s\n' "$summary" | awk '$1 == "TOTAL" { gsub("%", "", $10); print $10 }')
    if [ -z "${line_cov:-}" ]; then
        echo "ERROR: could not parse line coverage from cargo-llvm-cov summary" >&2
        exit 1
    fi
    echo "measured line coverage: ${line_cov}% (floor: ${floor}%)"
    if awk -v cov="$line_cov" -v floor="$floor" 'BEGIN { exit !(cov + 0 < floor + 0) }'; then
        echo "ERROR: workspace line coverage ${line_cov}% is below the ${floor}% floor" >&2
        exit 1
    fi
    echo "coverage gate OK: ${line_cov}% >= ${floor}%"

[windows]
cov-ci:
    $floor = 80; $env:CARGO_TARGET_DIR = Join-Path (Get-Location) 'target'; cargo llvm-cov --workspace --features newt-data/kernel --no-report; if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }; cargo llvm-cov report --lcov --output-path lcov.info --ignore-filename-regex 'pyo3_module\.rs$'; if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }; $summary = cargo llvm-cov report --summary-only --ignore-filename-regex 'pyo3_module\.rs$'; if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }; $summary; $total = $summary | Where-Object { $_ -match '^TOTAL\s+' } | Select-Object -First 1; if (-not $total) { Write-Error 'ERROR: could not parse line coverage from cargo-llvm-cov summary'; exit 1 }; $cols = $total -split '\s+'; $line_cov = [double]($cols[9].TrimEnd('%')); Write-Output "measured line coverage: $line_cov% (floor: $floor%)"; if ($line_cov -lt $floor) { Write-Error "ERROR: workspace line coverage $line_cov% is below the $floor% floor"; exit 1 }; Write-Output "coverage gate OK: $line_cov% >= $floor%"

# --- OCAP honesty gate ---
#
# `just ocap-check` — the OCAP deviation honesty gate (the authority-plane analog of
# `cov-ci`). It ratchets DEVIATIONS CLOSED instead of coverage UP: validates the
# deviation register (docs/security/ocap-deviations.md) is complete, and asserts every
# `OCAP-DANGER:<id>` site in the tree carries its `OCAP-GATE:<id>` fail-closed gate
# unless that deviation is CLOSED. So a dangerous capability cannot be added without
# either closing its invariant or wiring its gate. See
# docs/design/centaur-swarm-architecture.md and docs/security/ocap-deviations.md.
# PIPELINE PARITY: mirrored by the "OCAP register honesty" step in
# .github/workflows/ci.yml (Rust lint job).
ocap-check:
    {{PYTHON}} scripts/ocap_check.py --self-test
    {{PYTHON}} scripts/ocap_check.py

# Automated process-spawn inventory gate (P4 `p4-constrained-executor`): fails on
# any NEW/unreviewed `Command`/`process::Command` site vs docs/security/spawn-inventory.toml.
# PIPELINE PARITY: mirrored by the "process-spawn inventory" step in
# .github/workflows/ci.yml (Rust lint job).
spawn-inventory:
    {{PYTHON}} scripts/spawn_inventory.py --self-test
    {{PYTHON}} scripts/spawn_inventory.py

#
# `main`/release MUST stay on agent-bridle's `feat/step-up-decision-mvp` branch
# (advanced from `feat/stub-shell` on 2026-06-19, newt#497 — it adds the `step_up`
# Gate while staying stub): it carries NO brush git deps, so the workspace
# publishes to crates.io (see the
# [patch.crates-io] block in Cargo.toml, and #206 / #208). The real
# Caveats-confined shell lives on agent-bridle `main`, but it pulls the brush
# git fork — which crates.io forbids in any form (even optional / feature-gated)
# — so it can only ever be a DEV-ONLY override, never committed to `main`.
#
# A cargo `--features` flag can't express this (it would swap a dependency
# *source*, not toggle a feature), so the lever is this recipe pair plus a
# guard. `shell-real` flips the local patch onto the real shell; `shell-stub`
# flips it back; `shell-check` (run by the pre-push hook + CI) fails if the
# dev override ever reaches `main`.

# --- Evaluation ---

# Run the end-to-end eval suite against a real local Ollama.
#
# Mock-mode runs in CI via `cargo test -p newt-eval --test mock_e2e`;
# `just eval` is the opt-in live-mode entry point developers use to
# track regressions against an actual model. Pass extra `newt-eval run`
# args after the recipe, e.g.:
#
#   just eval                           # all bundled cases
#   just eval --case 001                # only the rename-function case
#   just eval --model llama3.1:8b       # pick a specific model
eval *ARGS:
    cargo build --release --bin newt
    cargo build --release --bin newt-eval
    ./target/release/newt-eval run --mode live {{ARGS}}

# Run the live BAT/UAT eval by hand against any OpenAI/Ollama-compatible host.
#
# The scheduled CI tiers that used to drive this (`eval-live.yml` weekly,
# `nightly-eval.yml` nightly) were retired: they ran on a self-hosted runner
# that is being decommissioned, and had not passed in months. The eval
# machinery under `scripts/eval/` is deliberately kept — this recipe and
# `sweep.sh` still work when pointed at a host that serves the model.
#
#   just eval-live                                        # default model, localhost
#   just eval-live qwen2.5-coder:7b                       # pick a model
#   just eval-live llama3.1:8b http://gpu-host:11434 --difficulty L2,L3
eval-live MODEL="qwen2.5-coder:7b" HOST="http://localhost:11434" *ARGS:
    cargo build --release --bin newt
    cargo build --release --bin newt-eval
    OLLAMA_HOST="{{HOST}}" NEWT_DEFAULT_MODEL="{{MODEL}}" \
        ./target/release/newt-eval run --mode live --coder --model "{{MODEL}}" {{ARGS}}

# --- Hook installation ---

# Point this repo at .githooks/ for pre-push gating, and rewrite GitHub
# pushes to HTTPS. Idempotent — safe to re-run.
#
# Why the pushInsteadOf rewrite (#276): for SSH remotes git opens the
# connection and reads the advertised refs BEFORE the pre-push hook runs,
# then sends the pack over that SAME connection afterwards. Our gate takes
# ~10 minutes — longer than GitHub's SSH idle timeout — so every SSH push
# passes the gate and then dies with SIGPIPE (141) writing the pack into a
# dead connection. Over HTTPS the pack upload is a fresh request after the
# hook, so gate duration is irrelevant. The rewrite is REPO-LOCAL and
# affects pushes only; fetches keep their configured (SSH) URL.
#
# HTTPS push auth comes from a git credential helper — `gh auth setup-git`
# configures gh's. The recipe checks for one and warns (non-fatally) if
# missing; it deliberately does NOT run `gh auth setup-git` itself, since
# that writes to the user's *global* git config, which a repo recipe has
# no business touching.
[unix]
install-hooks:
    #!/usr/bin/env bash
    set -euo pipefail
    git config core.hooksPath .githooks
    git config url."https://github.com/".pushInsteadOf "git@github.com:"
    echo "core.hooksPath -> .githooks (pre-push gate wired)"
    echo "pushes to git@github.com:* rewritten to https://github.com/* (#276)"
    if git config --get-urlmatch credential.helper https://github.com >/dev/null 2>&1; then
        echo "credential helper for https://github.com: OK"
    elif command -v gh >/dev/null 2>&1; then
        echo "WARNING: no git credential helper configured for https://github.com." >&2
        echo "         HTTPS pushes will prompt for a password (GitHub rejects those)." >&2
        echo "         Run once: gh auth setup-git" >&2
    else
        echo "WARNING: no git credential helper configured for https://github.com" >&2
        echo "         and 'gh' is not installed. Install GitHub CLI and run" >&2
        echo "         'gh auth setup-git', or configure another credential helper." >&2
    fi

[windows]
install-hooks:
    git config core.hooksPath .githooks; if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }; git config url."https://github.com/".pushInsteadOf "git@github.com:"; if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }; Write-Output "core.hooksPath -> .githooks (pre-push gate wired)"; Write-Output "pushes to git@github.com:* rewritten to https://github.com/* (#276)"; git config --get-urlmatch credential.helper https://github.com *> $null; if ($LASTEXITCODE -ne 0) { Write-Warning "no git credential helper for https://github.com - run: gh auth setup-git" }

# PIPELINE PARITY for the `formal` recipe below: it mirrors two workflows, and
# both name it back:
#   * .github/workflows/formal.yml          — Lean build, terminal cases and library guard
#                                             + the guard's own regression suite
#   * .github/workflows/behavior-formal.yml — the NAMED formal/tla models
# When you edit either workflow, edit this recipe to match.
#
# HOOK PARITY: intentionally NONE, matching formal.yml's own note. Requiring a
# Lean toolchain and a JDK in every developer's pre-push would be
# disproportionate, and #1098 is cutting that hook down rather than growing it.
# CI is the gate; this recipe is how you reproduce it locally before pushing a
# formal/ change.

# Re-check the machine-checked core: Lean proofs + TLA+ models.
formal:
    cd formal && lake build
    # Recheck include_str even on a cache hit after a fixture-only change.
    cd formal && lake env lean ./NewtInteraction.lean
    bash formal/check-libraries.sh
    bash formal/test-check-libraries.sh
    TLA_SPEC_DIR="$PWD/formal/tla" bash spec/tla/check.sh ContentAddressableLog

# Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 21:52 EST | Date: 2026-12-27
