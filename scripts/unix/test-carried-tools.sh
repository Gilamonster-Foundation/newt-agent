#!/usr/bin/env bash
# Run the staged carried command pack (#3151): the Unix counterpart of
# scripts/windows/Test-CarriedTools.ps1. Each tool runs with ONLY the pack on
# PATH and an otherwise empty environment, so a pass shows the pack stands on
# its own, including `grep`, which needs the adjacent ripgrep.
#
#   scripts/unix/test-carried-tools.sh [--require-brush] <tools-directory>
set -euo pipefail

fail() { echo "FAIL: $*" >&2; exit 1; }

test_brush=false
if [ "${1:-}" = --require-brush ]; then
  test_brush=true
  shift
fi
[ "$#" -eq 1 ] || { echo "usage: test-carried-tools.sh [--require-brush] <tools-directory>" >&2; exit 2; }
tools=$1
[ -d "$tools" ] || { echo "test-carried-tools: no such directory: $tools" >&2; exit 2; }
tools=$(cd "$tools" && pwd)
if [[ -e "$tools/brush" || -L "$tools/brush" ]]; then test_brush=true; fi
if "$test_brush"; then
  [[ -f "$tools/brush" && -x "$tools/brush" && ! -L "$tools/brush" ]] || fail "missing standalone tools/brush"
  for name in bash sh; do
    [[ ! -e "$tools/$name" && ! -L "$tools/$name" ]] || fail "unexpected tools/$name"
  done
fi
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
fixture="$work/fixture"
mkdir "$fixture"
printf 'alpha\nbeta\nalpha beta\n' >"$fixture/data.txt"
printf 'b\na\na\n' >"$fixture/repeat.txt"
checks=0

run_tool() (
  local tool=$1
  shift
  cd "$fixture" || exit 2
  exec env -i PATH="$tools" HOME="$work" "$tools/$tool" "$@"
)

# check <stdin> <expected stdout> <expected exit> <tool> [args...]
check() {
  local input=$1 expected=$2 code=$3 tool=$4 rc=0
  shift 4
  printf '%s' "$input" | run_tool "$tool" "$@" >"$work/out" 2>"$work/err" || rc=$?
  [ "$rc" = "$code" ] || fail "$tool $* exited $rc, expected $code: $(cat "$work/err")"
  printf '%s' "$expected" | cmp -s - "$work/out" ||
    fail "$tool $* printed <$(cat "$work/out")>, expected <$expected>"
  checks=$((checks + 1))
}

check "" $'b\na\na\n' 0 cat repeat.txt
check "" $'b\n' 0 head -1 repeat.txt
check "" $'a\n' 0 tail -1 repeat.txt
check $'a\nb\n' $'2\n' 0 wc -l
check "" $'data.txt\nrepeat.txt\n' 0 ls
check "" $'a\na\nb\n' 0 sort repeat.txt
check $'a\na\nb\n' $'a\nb\n' 0 uniq
check $'b\na\n' $'B\nA\n' 0 tr a-z A-Z
check "" $'a\nb\na\n' 0 cut -c1 data.txt
check "" $'carried echo\n' 0 echo carried echo
check "" "" 0 mkdir made
check "" "" 0 cp data.txt made/copy.txt
check "" "" 0 mv made/copy.txt made/moved.txt
check "" $'alpha\nbeta\nalpha beta\n' 0 cat made/moved.txt
check "" "" 0 rm made/moved.txt
check "" "" 0 ls made
check "" "$tools/cat"$'\n' 0 which cat

# #3151: the GNU `date -d` a BSD date lacks, on the form git prints.
check "" $'1794582000\n' 0 date -u -d '2026-11-13 10:00:00 -0500' +%s
check "" $'1970-01-01\n' 0 date -u -d @0 +%F

# grep drives the adjacent ripgrep: the supported set, then -P (#3151).
check "" $'alpha\nalpha beta\n' 0 grep alpha data.txt
check "" $'2\n' 0 grep -c alpha data.txt
check "" "" 1 grep zzz data.txt
check $'x  y [origin/a: gone]\n' $'[origin/a: gone]\n' 0 grep -oP '^\S+\s+\S+\s+\K\[origin/\S+: gone\]'
check $'refs/heads/x\nremotes/y\nHEAD\n' $'refs/heads/x\n' 0 grep -vP 'remotes/|HEAD'
check $'foo=1\nbar=2\n' $'1\n' 0 grep -oP '(?<=foo=)\d'

# An option outside the supported set is refused with the supported set, exit 2.
rc=0
refusal=$(run_tool grep -q alpha data.txt 2>&1) || rc=$?
[ "$rc" = 2 ] || fail "grep -q exited $rc, expected 2"
case $refusal in *"supported:"*) ;; *) fail "grep -q gave no supported set: $refusal";; esac
checks=$((checks + 1))

if "$test_brush"; then
  # Match the portable Brush fixtures in scripts/windows/Test-CarriedTools.ps1.
  check "" "$tools/brush"$'\n' 0 which brush
  check "" $'ALPHA\nALPHA BETA\n' 0 brush -c 'grep alpha data.txt | tr a-z A-Z'
  literal="\$HOME *"
  check "" $'name with spaces\na b\n$HOME *\n' 0 brush -c $'printf "%s\\n" "$0" "$1" "$2"' \
    "name with spaces" "a b" "$literal"
  check "" "" 37 brush -c 'exit 37'

  # Preserve NUL and non-UTF-8 bytes through two external commands. Compare
  # files directly because command substitution cannot carry NUL bytes.
  printf 'abc\000\377q\n\200xy' >"$fixture/binary data"
  printf '\000\377q\n\200' >"$work/want"
  check "" "" 0 brush -c 'head -c 8 "binary data" | tail -c 5 > slice'
  cmp "$work/want" "$fixture/slice" || fail "Brush changed the binary slice"

  # No bash executable exists on this PATH. The builtin must forward the
  # script's arguments and exit status through the outer script.
  cat >"$fixture/outer script.sh" <<'OUTER'
bash "inner script.sh" "$@"
OUTER
  cat >"$fixture/inner script.sh" <<'INNER'
printf "%s\n" "$#" "$1" "$2"
exit 23
INNER
  check "" $'2\na b\n$HOME *\n' 23 brush -- "outer script.sh" "a b" "$literal"
  check "" "" 17 brush -c "bash -c 'exit 17'"
fi

echo "PASS: $checks packaged native command checks"

# Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 14:43 EST | Date: 2026-12-28
