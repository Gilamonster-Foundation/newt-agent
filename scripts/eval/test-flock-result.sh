#!/usr/bin/env bash
# #3584: a partial merge or an intermediate member branch must never be graded.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
source "$here/flock-result.sh"
repo="$(mktemp -d)"
trap 'rm -rf "$repo"' EXIT
git -C "$repo" init -q -b main
git -C "$repo" -c user.name=Test -c user.email=test@example.org commit -qm base --allow-empty
base="$(git -C "$repo" rev-parse HEAD)"
log="$repo/.plan.log"

# A completed check-only plan is a real result on the original tree.
printf '✓ plan complete\nrun-log → plan.run.toml\n' >"$log"
[[ "$(flock_result "$repo" "$base")" = "$base" ]]
git -C "$repo" branch shepherd/step
git -C "$repo" branch flock/z-earlier
git -C "$repo" branch flock/a-final
# Missing or stale consolidation evidence must not silently grade a different tip.
if flock_result "$repo" "$base"; then exit 1; fi
report='✓ LANDED on branch `flock/a-final` @ '
printf '%s%s — consolidated 1 step branch(es)\nplan incomplete\n' "$report" "$base" >"$log"
if flock_result "$repo" "$base"; then exit 1; fi
printf '%s%s — consolidated 1 step branch(es)\n✓ plan complete\n' "$report" '0000000' >"$log"
if flock_result "$repo" "$base"; then exit 1; fi
printf '%s%s — consolidated 1 step branch(es)\n✓ plan complete\nrun-log → plan.run.toml\n' "$report" "$base" >"$log"
[[ "$(flock_result "$repo" "$base")" = "$base" ]]
[[ "$(flock_landings "$repo")" = 1 ]]
echo "flock result checks passed"

# Model: GPT-6 | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 16:55 EST | Date: 2026-12-23
