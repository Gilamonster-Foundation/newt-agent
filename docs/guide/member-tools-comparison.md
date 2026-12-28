# Compare member tool sets

A small read-only brief can save input tokens. This trial did not establish
a higher success rate. The model solved every task with each tool set.

## One local run

Newt 0.9.0 development build, `qwen4-35b-a3b`, 16,384-token context window,
12 rounds at most. Each condition used the same synthetic files, model and
questions. Six tasks cover a direct lookup, following a file reference,
selecting a region, matching configuration values, choosing a vendor and
locating a file by suffix.

| Offered at the start | Exact answers | Tool calls | Input tokens | Output tokens | Total |
| --- | ---: | ---: | ---: | ---: | ---: |
| A. Full permitted set (22 tools) | 6/6 | 19 | 89,775 | 737 | 90,512 |
| B. Assigned `read_file`, `list_dir`, `grep` | 6/6 | 21 | 31,741 | 988 | 32,729 |
| C. Start with `tool_search` | 6/6 | 40 | 83,031 | 1,644 | 84,675 |

The assigned set used about 64% fewer tokens than A and took two more
calls. Search-first used the same permitted set as A and required more
calls. One model and six successful lookups tell us little about editing
or harder tasks. This comparison does not change the default.

## Repeat the comparison

Build the CLI and set `NEWT_REHEARSAL_ENDPOINT` to the origin of a compatible
local inference server. Set `MODEL` to its served model name. Run from the
repository root with a Python virtual environment active.

```sh
cargo build -p newt-agent
python3 scripts/eval/measure_briefs.py target/debug/newt "$MODEL"
```

The script rotates through all six orders of A, B and C. It starts a
fresh, confined member for each trial with no write, execution or network
grant. A and C must report the same loadout ID. B must contain the three
named tools. The script rejects mismatched grants and writes.

An exact answer counts only after a successful finish with at least one
tool call. Each task prints its loadout ID and usage, followed by a summary
for each condition. Token counts include every round. Missing input counts
make totals unavailable. No attempt is made to equate tokens across
different providers.

Use `--keep` with a new local directory to retain the traces. These can
contain local paths, model output and the provider address. Keep them private.

Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 11:56 EST | Date: 2026-12-27
