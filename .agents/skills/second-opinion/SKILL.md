---
name: second-opinion
description: Get an independent, read-only code review from a different model by running `newt headless` against a checkout of the change. Use when a Claude Code or Codex session wants a reviewer that does not share its context or its model family before merging, or to calibrate how well a model reviews.
---

# Second opinion with `newt headless`

A reviewer that shares your context tends to confirm your conclusions. `newt
headless` runs one turn on any configured backend, in a directory you choose,
and prints the model's reply. That makes it a cheap way to ask a *different*
model to review a change.

The reply is a lead, not a verdict. Check every finding against the code before
acting on it.

## Steps

1. **Check out the exact commit under review, detached.** The reviewer reads
   this tree, so it must not be a tree anyone is editing:

   ```sh
   git worktree add --detach ../review-<sha> <sha>
   ```

2. **Write the prompt to a file.** `newt headless` takes it only through
   `--instruction-file`. Say it is read-only, name the base, and ask for ranked
   findings with a concrete failing scenario and `file:line` each. Give no hint
   about what you expect it to find; a hint makes the review worthless.

   ```markdown
   READ-ONLY review. Do not edit files, build, run tests, or change git state.
   Your final message is the deliverable.

   This checkout holds <what the change does>. See it with
   `git log --oneline <base>..HEAD` and `git diff <base>...HEAD`.

   Find anything that should block a merge: correctness, security and
   authority bugs, data loss, and tests that pass without exercising what
   they claim. Report only problems in this change's scope.

   Deliverable: findings ranked Blocker / Should-fix / Nit, each with a
   concrete failing scenario and file:line. If nothing material remains, say
   "no material findings". Under 700 words.
   ```

3. **Run it.** Pick the backend with `NEWT_PROVIDER` (a backend name from
   `~/.newt/backends/`) and the model with `--backend-model`. Keep the event log
   so a failed run can be diagnosed:

   ```sh
   NEWT_PROVIDER=<backend> newt headless \
     --backend-model <model> \
     --cwd ../review-<sha> \
     --max-rounds 120 \
     --events review.jsonl \
     --instruction-file review-prompt.md > review.out 2>&1
   ```

   The review is the text after `## Model explanation` in `review.out`. The
   `solve_result` event in `review.jsonl` carries `end_reason`, `tool_calls` and
   any backend `error`.

4. **Verify, then act.** Open each cited `file:line`. Keep a finding only if the
   code shows it; route the survivors to whoever fixes them.

5. **Clean up:** `git worktree remove ../review-<sha>`.

## Examples

A hosted model on ollama.com:

```sh
NEWT_PROVIDER=ollama-cloud newt headless --backend-model glm-5.4 \
  --context-window 200000 --cwd ../review-<sha> --max-rounds 120 \
  --events review.jsonl --instruction-file review-prompt.md > review.out 2>&1
```

An OpenAI model:

```sh
NEWT_PROVIDER=openai newt headless --backend-model gpt-5.5 \
  --cwd ../review-<sha> --max-rounds 120 \
  --events review.jsonl --instruction-file review-prompt.md > review.out 2>&1
```

A model on your own inference server (a backend file you configured, e.g. with
`newt setup`):

```sh
NEWT_PROVIDER=<your-local-backend> newt headless --backend-model <model> \
  --cwd ../review-<sha> --max-rounds 120 \
  --events review.jsonl --instruction-file review-prompt.md > review.out 2>&1
```

From Codex, run the command with network access, since the backend is remote.
From Claude Code, run it as a background command and read `review.out` when it
exits.

## Known problems

- **A long review can end with no reply (#3500).** A read-only review can be
  classified as an action turn, and the action-only stall ceiling
  (`[initiative.no_progress] evidence_only_stop_after`, default 48) then stops it:
  `end_reason` is `NoProgress` and the explanation is empty. Until #3500 is
  fixed, give the review its own config directory. It needs everything your
  `~/.newt` has (backends, keys) plus the override, so link the rest in:

  ```sh
  mkdir review-home
  for f in ~/.newt/* ~/.newt/.[!.]*; do
    [ "$(basename "$f")" = config.toml ] || ln -s "$f" review-home/
  done
  { cat ~/.newt/config.toml
    printf '\n[initiative.no_progress]\nevidence_only_stop_after = 0\n'; } > review-home/config.toml
  ```

  and add `--config-dir review-home` to the command. (If your config already
  has an `[initiative.no_progress]` table, add the key there instead. A top-level `[no_progress]` table is ignored without a warning.) Do not change your
  everyday config to get past one review.
- **Compaction on a large-context model (#3501).** If `--context-window` is not
  given, newt may compact far below the model's real window. On Kimi K3 the
  compacted history was rejected (`tool message 1 has no resolvable tool
  name`). Pass the model's real window, or a large share of it.

## Calibrate before you trust a reviewer

A reviewer that reports "no material findings" is only useful if it would have
found something. Before relying on a model as a gate, run it blind on a commit
whose problems are already known, and count what it finds. In one such run on
this repo, four hosted models reviewing through `newt headless` each missed both
known blockers that a different review harness had found. Treat any reviewer as
additional findings until it has passed a calibration like that.
