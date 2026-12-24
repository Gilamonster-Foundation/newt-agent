#!/usr/bin/env bash
# One throwaway repository per run. A dependency merge can create several
# flock/* refs. Only the final consolidation identifies the result to grade.
flock_landings() {
  git -C "$1" for-each-ref --format='%(refname)' refs/heads/shepherd/ | wc -l | tr -d ' '
}

flock_result() {
  local repo="$1" base="$2" log="$1/.plan.log" report branch short tip
  [[ -f "$log" ]] || return 1
  # The final status follows the consolidation, before the optional run-log path.
  report="$(tail -n 3 "$log" | sed '/^run-log → /d')"
  [[ "$(printf '%s\n' "$report" | tail -n 1)" = '✓ plan complete' ]] || return 1
  if [[ "$(flock_landings "$repo")" = 0 ]]; then
    # Every step verified without changes. Grade the baseline on its merits.
    git -C "$repo" rev-parse --verify "$base^{commit}"
    return
  fi
  read -r branch short < <(printf '%s\n' "$report" | sed -nE \
    's/^✓ LANDED on branch `(flock\/[[:alnum:]_-]+)` @ ([[:xdigit:]]+) — consolidated .*$/\1 \2/p' | tail -n 1) || return 1
  tip="$(git -C "$repo" rev-parse --verify "refs/heads/$branch^{commit}")" || return 1
  [[ "$tip" = "$short"* ]] || return 1
  git -C "$repo" merge-base --is-ancestor "$base" "$tip" || return 1
  printf '%s\n' "$tip"
}

# Model: GPT-6 | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 16:55 EST | Date: 2026-12-23
