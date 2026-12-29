#!/usr/bin/env bash
# Check the installer's failure path without a download or a build. An optional
# pinned ripgrep archive also exercises the offline install with fixture tools.
set -euo pipefail

installer=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/install-carried-tools.sh
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir "$work/release dir"
stage() {
  local archive=$1
  shift
  "$installer" --binary "$work/multicall" --newt-directory "$work/release dir" \
    --ripgrep-archive "$archive" "$@"
}
fail() { echo "FAIL: $*" >&2; exit 1; }
printf 'multicall\n' >"$work/multicall"
printf 'interpreter\n' >"$work/brush binary"
tools="$work/release dir/tools"

# A local archive must pass exactly the same pin as a fresh download.
if stage "$work/multicall" --brush "$work/brush binary" >"$work/log" 2>&1; then
  fail "accepted a mismatched ripgrep archive"
fi
grep -q 'ripgrep archive SHA256' "$work/log" || { cat "$work/log" >&2; fail "missed the checksum check"; }
[ -z "$(ls -A "$work/release dir")" ] || fail "left partial files after rejecting the archive"
echo "PASS: rejected mismatched archive before staging any tools"

if [ "$#" -gt 0 ]; then
  stage "$1"
  [ ! -e "$tools/brush" ] || fail "staged an unrequested interpreter"
  mv "$tools" "$work/plain"
  stage "$1" --brush "$work/brush binary"
  cmp "$work/brush binary" "$tools/brush"
  [ -x "$tools/brush" ] || fail "brush is not executable"
  mv "$tools/brush" "$work/installed-brush"
  diff -r "$work/plain" "$tools"
  echo "PASS: adding Brush preserves the standalone command pack"
fi

# Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 14:43 EST | Date: 2026-12-28
