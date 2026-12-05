---
name: progressive-refactoring
description: Repeatable large-file reduction workflow for repositories with god modules. Use when asked to scan the top refactoring candidates, set a maximum file-size threshold, extract cohesive modules by pure code motion, open one-file-per-PR refactor branches, then repeat after each merge until every tracked source file is below the threshold.
when_to_use: When the user asks for progressive refactoring, top-10 largest-file cleanup, god-module reduction, repeated <name>/refactor PR passes, or a threshold-driven plan such as "get every file below 10,000 lines".
version: 1.2.0
license: Apache-2.0
caveats:
  exec: { only: ["git", "gh", "cargo", "just", "rg", "sed", "wc", "sort", "head", "xargs"] }
  fs_read: all
  fs_write: all
  net: { only: ["github.com", "api.github.com"] }
  max_calls: unlimited
---

# Progressive Refactoring

A repeatable workflow for reducing oversized source files without behavior
changes. The unit of delivery is **one original source file per PR**.

## Operating Contract

- Treat the user-provided threshold as the line-count ceiling for tracked source
  files. If no threshold is provided, ask for it before starting implementation.
- Measure line counts with repo ground truth, normally:

  ```bash
  git ls-files '*.rs' | xargs wc -l | sort -nr | head -10
  ```

- Exclude lockfiles, binary assets, generated files, and vendored artifacts from
  the refactor candidate list unless the user explicitly includes them.
- Recompute the top-10 list after every merge. Do not rely on yesterday's list.
- Use the branch pattern `<name>/refactor` exactly as requested by the user
  (for Codex, usually `codex/refactor`).
- Keep each PR scoped to **one original oversized file**. It may add new module
  files and move that file's tests, but it must not refactor a second original
  file in the same PR.
- Prefer pure code motion. Do not mix cleanup, redesign, renaming, or behavior
  changes into the extraction pass.
- Preserve public APIs with re-exports or wrappers when needed.
- Keep test coverage the same or higher. If the user asks to increase coverage,
  add focused tests for moved seams or edge cases before opening the PR.

## When Sub-Agents Carry Out The Plan

**If sub-agents will carry out your plan (shepherd mode), this section
replaces Round Setup, Implementing One PR and PR Discipline as the source of
your plan's steps. Read it first and plan from it.**

This session plans, and separate coder and reviewer agents carry out each
step, each in a worktree the harness makes. A sub-agent is given one step's
text and nothing else, so the plan is the product.

- Skip Round Setup. The harness makes the worktrees and the branch. Do not
  plan setup, inventory, check-running, push, pull-request or merge steps: a
  step that changes no file can never pass, and a sub-agent has no network.
- If no shell is available while planning, inventory with `find` (sort by
  lines) and `grep` instead of the shell commands above.
- Plan two or three steps for the one file. One step moves ONE cohesive group
  of top-level items into ONE new module, and says so on a line of exactly
  this form:

  `MOVE <source file> => <new module name>: <item>, <item>, <item>`

  for example `MOVE newt-core/src/probe.rs => wire: WireApi, send_probe, MAX_BODY`.
  The harness makes that move itself, with a program, before any sub-agent
  starts: every item is copied byte for byte with its comments and
  attributes, so there are no line numbers to state and no size limit.
  A sentence that lists the items in parentheses and names the new module is
  read the same way: `Move the wire cluster (WireApi, send_probe, MAX_BODY)
  into new module wire`.
  - An item is a top-level name in the source file: a function, struct, enum,
    trait, type alias, constant or static. A type's name also takes every
    `impl` block for that type.
  - The new module becomes a child of the source file: for `src/probe.rs` and
    the module `wire`, the harness writes `src/probe/wire.rs` and wires it in.
    The module name must not exist yet.
  - An inline module, such as `mod tests { … }`, moves into a file of its own
    name: name it as both the module and the one item, `MOVE src/probe.rs =>
    tests: tests`. Nothing inside it changes. Do this first when the file has
    an inline test module: it is often the largest single move.
  - Take every name from a search of the file (`grep -n "fn \|struct \|enum "`),
    never from memory. A name that is not in the file stops the step, and it
    comes back to you with the reason.
- A sub-agent works on a step only when its verify command fails after the
  move, to repair what the compiler reports. Besides its MOVE line, a step's
  text needs one sentence saying what the group is.
- Give every step a verify command that compiles what it moves, tests
  included: `cargo check -p <crate> --tests`. Nothing checks a step that has
  none.
- When the operator asks for a change to the plan, call `update_plan` again
  with every step's full text and its verify command. Copy the text; do not
  shorten it.
- When the sub-agents have finished, the harness names the worktree that
  holds the result. Work there: run the repository's lint for the crate
  (`cargo clippy -p <crate> --all-targets -- -D warnings`), fix what it
  reports and commit; then do what the operator asked for next (usually: push
  the branch, open one pull request, read its checks, merge when they pass).

## Round Setup

1. Verify the worktree is clean:

   ```bash
   git status --short --branch
   ```

2. Refresh `main`:

   ```bash
   git fetch origin main
   git checkout main
   git pull
   ```

3. Clean up the previous refactor branch after its PR is merged:

   ```bash
   git branch -d <name>/refactor
   ```

   If the local branch is already gone, continue. If safe delete fails because
   Git cannot prove the merge, verify the PR merge first; do not force-delete
   without evidence.

4. Create the next round branch from current `main`:

   ```bash
   git checkout -b <name>/refactor
   ```

5. Print the current top 10 tracked source files and identify which files are
   still above the threshold.

## Choosing The File

- Pick the largest file above the threshold unless the user directs otherwise.
- If two files are close in size, prefer the one with the clearest cohesive
  extraction seams and the least cross-module risk.
- Load or apply the `functional-cohesion` skill before deciding seams.
- Name extracted modules by job, not by category. Avoid generic `utils`,
  `helpers`, or `types` buckets unless the existing codebase already uses that
  vocabulary for a cohesive subsystem.
- A good first extraction target has:
  - a cluster of functions used together for one job,
  - tests already adjacent to the cluster,
  - a narrow caller surface,
  - little or no public API exposure.

## Implementing One PR

1. Inventory the target file:

   ```bash
   rg -n "fn |struct |enum |mod tests|#\\[cfg\\(test\\)\\]" path/to/file.rs
   ```

2. Select one or more cohesive clusters from that **same original file**.
3. Move whole items (including their attributes, docs, and closing delimiters)
   and co-located tests into new module files. Keep the move mechanical.
   For top-level free functions, prefer `write_file {path, content: "", move_from: {path, items}}` over retyping them with `edit_file`.
   It moves named function bodies verbatim to the new file, wires the module, parses both files, and rolls back both if `cargo check` fails.
   For a struct with its `impl`, methods, or line ranges, move whole items manually and follow the recovery rule below.
   After moving an item, search non-source files (registries, manifests, docs) for its name and old file path and update them, then run the repository's own reference or docs linter if it has one: such an entry passes build and tests and fails CI.
4. Rebalance imports and visibility:
   - make only the reached items `pub(crate)`,
   - keep module-private internals private,
   - re-export public API items from the original module if callers depend on
     their old path.
5. Add focused tests only where they improve safety or satisfy a coverage
   requirement. Good tests cover parser edges, formatting branches, overflow
   branches, or public re-export compatibility around the moved code.
6. After each meaningful extraction, run at least:

   ```bash
   cargo build --workspace
   ```

   Read the full compiler output for the first error and its location. Don't
   pipe the build through `tail` or `grep`. If the same error survives
   two edit cycles after an extraction, restore the source file from Git to
   its last known-good version and undo the matching changes in the new module.
   Redo the move in smaller steps. Preserve unrelated edits; if you can't
   separate them safely, stop and ask before restoring.

7. Before commit, run the local acceptance gate:

   ```bash
   cargo fmt --all
   just check
   just cov-ci
   ```

   If coverage changed, report the before and after percentages. Coverage must
   not go down.

## PR Discipline

- Commit only after verifying the exact staged diff.
- Include the required co-author trailer for LLM-authored work when this repo
  requires it.
- Push the branch:

  ```bash
  git push -u origin <name>/refactor
  ```

- In a confined Newt session, use `run_command` with `cwd` set to the task
  worktree (not the original checkout). Run this standalone command, replacing
  the placeholders with the actual default branch, checked-out branch, title,
  and body. Newt brokers the call with the operator's credentials:

  ```bash
  gh pr create --base <default-branch> --head <current-branch> --title '<title>' --body '<body>'
  ```

- Put these sections in the PR body: `What this PR does`, `Test plan`, and
  `Out of scope`. State:
  - the original file targeted,
  - the extracted module files,
  - the new line count of the original file,
  - the threshold,
  - the coverage result.

- From the task worktree, use standalone `gh pr checks <n>` to inspect CI and
  `gh pr view <n>` to inspect PR state, with the numeric PR number in place of
  `<n>`. Check again as needed; do not pass `--watch` or use `gh auth status`.

- To request a squash merge, run standalone `gh pr merge <n>` from the task
  worktree, with no flags. The PR must be open, not a draft, and opened by this
  session after it pushed the unchanged head. All checks must be successful,
  the merge state clean, and the operator must approve this merge. If the base
  branch uses a merge queue, leave it to the operator. Do not start the next
  round until the merge is confirmed.

## Repeat Loop

After the PR merges:

1. Confirm the merge is on `origin/main`.
2. Delete or stop tracking the previous `<name>/refactor` branch as appropriate.
3. Refresh local `main`.
4. Recreate `<name>/refactor` from current `main`.
5. Recompute the top-10 tracked source files.
6. Start the next one-file PR for the largest remaining file above threshold.
7. Stop when every tracked source file is below the threshold or when the user
   ends the run.

## Reporting Format

When reporting candidates, include a compact table:

| Rank | Lines | File | Above Threshold? | Suggested Next Cut |
|---:|---:|---|---|---|

When finishing a round, report only:

- PR link,
- commit hash,
- target file and resulting line count,
- tests and coverage,
- next candidate above threshold.
