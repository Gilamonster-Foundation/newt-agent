#!/usr/bin/env bash
# Offline plan fixture for the ratchet. A completed plan with an empty diff
# has no Git artifact. A missing input simulates a launcher that never started.
set -euo pipefail
dir=""
while [ $# -gt 0 ]; do
  case "$1" in
    --dir) dir="$2"; shift 2;;
    *) shift;;
  esac
done
[ -n "${STUB_FLOCK_DIFF:-}" ] || exit 1
cd "$dir"
if [ -s "$STUB_FLOCK_DIFF" ]; then
  git checkout -q -b shepherd/step-1
  git apply "$STUB_FLOCK_DIFF"
  git add -A -- . ':(exclude).plan.log'
  git -c user.email=stub@example.com -c user.name=stub commit -qm "stub shepherd step"
  git branch flock/plan
  git checkout -q main
  printf '✓ LANDED on branch `flock/plan` @ %s — consolidated 1 step branch(es)\n' "$(git rev-parse --short flock/plan)"
fi
echo '✓ plan complete'
echo 'run-log → plan.run.toml'

# Model: GPT-6 | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 17:02 EST | Date: 2026-12-23
