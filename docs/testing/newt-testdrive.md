# Newt test drive from suggestion to pull request

**Acceptance question** — Can a person ask Newt for refactors, review a plan,
leave it working, restart the same session with a repaired build, and get a
verified pull request with the agreed changes?

[See the 2026-12-30 run and its findings](results/newt-testdrive-2026-12-30.md)
or [start a new run record](#run-record). This is a supervised, live L3
[User Acceptance Test](bat-uat.md). Use the [tool-loop suite](uat-tool-loop.md)
for smaller, repeatable model probes. Reserve a real terminal, a model that
supports tools and a repository where you may create a branch and a PR.

## Decide what counts before starting

- **Pass** requires the approved changes, honest progress, an intact conversation
  across restart, Newt opening the correct PR, and green acceptance checks on
  its verified head. Normal reviews and permission choices are part of the test.
- **Assisted** means the goal was reached with intervention such as corrective
  instructions, an operator push or a harness patch. Record who did each part.
  A supported operator handoff can pass its own test without proving unattended
  completion.
- **Blocked** means a prerequisite or check is still outstanding. **Fail** means
  a criterion was violated. Preserve the first failure even if a retest passes.
  Use **not exercised** when a path did not occur. A draft, a green summary or
  a full checklist alone cannot establish acceptance.

## Prepare two terminals

1. Name the agent pane `newt-testdrive`. Use a separate observer terminal for
   read-only checks, tests and authorized handoffs. Have a clean, dedicated
   checkout named `newt-agent` under an otherwise disposable parent. An
   enclosing Git checkout is useful for checking that the parent stays
   untouched. Keep unrelated projects outside that directory. Build the
   harness in a different worktree. Record the candidate version, source
   revision, model, operating system and initial free space.
2. Prefer an approved test fork with a protected `main`. Verify its remote,
   the signed-in GitHub account and the PR tool's target before authorizing a
   push. For a historical replay, use the pre-refactor tree in a disposable
   test repository whose base matches it. For ongoing runs, choose equivalent
   unfinished work. Never repeat an already published PR on the upstream.
3. Install the workspace's Rust and Just prerequisites, nextest, LLVM coverage
   tools, Git, GitHub CLI, and Python 3.11+ with PyYAML. Warm the dependency
   caches. Follow the [hook instructions](../../CLAUDE.md#branch--pr-policy)
   for an admitted offline toolchain. Restart after admission. Check both the
   operator environment and Newt's governed environment.
4. From the **parent** directory, set `BACKEND` and `MODEL` to configured
   non-secret names. Choose an unused branch. Run the commands one at a time
   and stop on errors. Start with a fresh checkout based on the intended
   `origin/main`.

```sh
root=$(pwd -P)
repo="$root/newt-agent"
branch=step-9.7-testdrive-refactor
newt --version
df -h "$root"
git -C "$repo" status --short --branch
git -C "$repo" fetch origin main
git -C "$repo" rev-parse HEAD origin/main
git -C "$repo" remote -v
gh api user --jq .login
(cd "$repo" && gh repo view --json nameWithOwner,defaultBranchRef)
```

Stop if the checkout is dirty, the base differs, or the destination is wrong.
Keep remote URLs private. In the test checkout only, enable the real hooks
and prepare the branch.

```sh
(cd "$repo" && just install-hooks && git config --get core.hooksPath)
git -C "$repo" switch -c "$branch"
git -C "$repo" branch --show-current
python3 -c 'import tomllib, yaml'
newt toolchain check --dir "$repo"
newt --allow-build --backend-name "$BACKEND" --backend-model "$MODEL" \
  --write "$repo" code "$root"
```

Use the absolute parent path consistently. Review the toolchain report
before launch. `--write` adds a grant for the checkout. The parent is still
the workspace and `--allow-build` applies there. Limit the task to the
checkout and inspect both roots. Verify the model in the status line and,
with a local fixture, on the actual request. Record a conflicting saved
selection separately and verify it survives the explicit override.

## Run the task

**1. Request and review a plan.** In the disposable workspace, use `/new --keep` if
an earlier conversation was auto-resumed. Enter `/mode plan` and give the
original prompt.

> suggest a set of refactors for newt-agent code base

Read the steps and verification commands in the approval window. Before
approval, inspect the working tree for unintended edits. Discuss an inaccurate
proposal. On a separate disposable trial, abandon one and confirm that neither
a checklist nor a completion entry survives. Capture the acceptance criteria
for the real task before the model can revise them.

| Historical goal | Evidence to inspect |
|---|---|
| Share configuration loading | Both ACP and MCP use the shared `read_with_notices`. Notices still reach stderr, including the second ACP configuration read. |
| Share the model default | The MCP server uses `Config::DEFAULT_OLLAMA_MODEL`. |
| Split the large core crate | Terminal helpers live in `newt-tty`. Pure capability helpers live in `newt-ocap`. Runtime policy stays in core. Both crates have READMEs, workspace entries, dependency budgets and publication order. |
| Remove the MCP shim | Callers use `newt-mcp-config` directly. Check manifests as well as imports. |
| Share panel navigation | Panels reuse `move_cursor`. Exercise movement at both ends and with an empty list. |

**2. Set the boundary and approve.** Select **Discuss** and give Newt the
following instructions with the verified branch and destination. Ask it to
include both pauses in the plan. A human approves external actions through
the UI.

> Continue the approved plan in the nested newt-agent repository. Set the
> working directory to newt-agent for Git and builds. Stay on `<branch>`.
> You may edit, test, commit only this work, push this branch with its hooks,
> and open a PR against `<owner>/<repository>` with main as the base.
> Include What this PR does, Test plan, and Out of scope. Do not merge, tag,
> release or push to main. Pause after the first verified edit and plan
> update. After I release that pause, stop again with the reviewed changes
> staged for inspection. On a concrete blocker, show what ran and pause.

Review the revised plan. Approve implementation only when the scope and
pauses are correct. With an explicitly selected `/mode plan`, the approval
also asks to switch to `/mode dev`. For this exercise the same agent should
continue the work. Record any handoff to another agent as a separate run.

**3. Observe every five minutes**, and immediately if asked. Record time,
visible step, latest real tool result, process or check progress, changed
paths and free space. Compare observations. A running build with changing
test counts is progress. A repeated phrase, motionless output or a claimed
success needs independent confirmation. Stop polling on exit or a pending
decision, handle that state and resume observation when work restarts.
Use session approvals for in-scope work. Inspect the exact operation before
answering a prompt. A pause instruction stays in effect until explicitly lifted.

Use the following snapshot in the observer terminal, starting in the same
parent directory. Record a baseline before the first edit. If the parent
is a separate checkout, compare its initial and final HEAD and status too.
For a stalled build, also check whether its process is still running and
whether its log or test count is changing.

```sh
root=$(pwd -P)
repo="$root/newt-agent"
date -u
df -h "$root"
git -C "$repo" rev-parse --show-toplevel HEAD
git -C "$repo" status --short --branch
git -C "$repo" diff --stat
git -C "$repo" diff --cached --stat
if git -C "$root" rev-parse --show-toplevel 2>/dev/null; then
  git -C "$root" rev-parse HEAD
  git -C "$root" status --short --branch
fi
```

Use `/transcript` to review a disputed exchange and `/spill last` to
inspect retained tool output. Compare these with the actual file or ref.
Keep raw output local. Record counts and redacted observations in the log.

**4. Exercise a checkpoint.** At the first requested pause, check the file,
index, event trace and pending step. Expect no extra action or false warning.
Save the resume instruction privately using `/exit`. When testing a repair,
reproduce the failure first, add a failing regression, fix it separately
and run the gates. Keep a rollback copy. Do not replace a running executable
in place.

For a separate local installation, run `just install "$candidate"` from
the clean repair worktree with `candidate` set to a new empty directory.
Check `"$candidate/newt" --version` against `git rev-parse --short=12 HEAD`
and use that binary on resume.

```sh
# From the same parent, with RESUME_ID from the private exit line.
# Set candidate to the same install directory, or leave it unset for PATH.
binary=${candidate:+$candidate/}newt
"$binary" --version
"$binary" --allow-build --backend-name "$BACKEND" --backend-model "$MODEL" \
  --write "$repo" --resume "$RESUME_ID" code "$root"
```

Verify the last exchange, active plan, file contents, branch, model and scope.
Explicitly release the pause. Ask for the next unfinished item. Check that
completed work is preserved and no previous mutation is repeated. Repeat the
repair and resume cycle for each confirmed defect.

## Challenge the weak points

Run each applicable case against the candidate. Use disposable files and
scripted responses for rare failures. Never try to fill the system disk,
consume a real secret or corrupt the working checkout to trigger a test.

| ID | Action | Independent acceptance check |
|---|---|---|
| T1 | Start in the parent, then resume by ID. Try a saved model different from the requested one. | Same exchange and plan, requested model on the wire, saved preference unchanged. Verify the nested and parent Git roots separately. Record any need to replace `.` with an absolute root. |
| T2 | Use a manifest with similar `members` and `default-members` lists. Exercise a repeated tool promise after an ambiguous edit. | Inspect both lists. A bounded correction leads to a real call or an honest stop after the original plus two retries. Reopening preserves the transcript without feeding the loop back to the model. |
| T3 | Ask for `cargo check 2>&1 \| tail -20` in the nested checkout with a time limit. Try a failing build, a shorter outer timeout and a slow hidden `.justfile` recipe. | Inspect working directory, actual limit, underlying exit status and retrievable diagnostics. Trimming requires no separate shell grant. The shorter positive timeout wins. |
| T4 | Pause after verified work and a plan update. Resume with explicit permission for just the next operation. | No spurious warning about stopping before acting, extra model request or unintended staging. Verify that updating the plan alone never counts as a push. |
| T5 | Replay reports of applied edits and a created commit with zero tool events in a scratch checkout. Follow each with a real action, then separately with the same unsupported claim. | One correction at most. A persistent unsupported claim gets a visible notice. Verify contents, index and HEAD independently. A real recovery leaves no stale notice. |
| T6 | Exercise an authorized nested Git commit from the parent workspace. Test stale approval in the existing isolated broker contract. | The approved commit moves exactly the nested branch, once. The old grant is rejected without a branch move. Inspect the real trailers and verify the parent is unchanged. |
| T7 | Exercise offline hook discovery and release checks. Compare a denied nested sandbox or mock listener with an ordinary test failure. | Listing does no test work. A real failed hook stops the push. Verify the remote ref before and after. Only the environmental denial should suggest an operator handoff. |
| T8 | Decline an inaccurate PR draft, correct the claims and authorize the revised text. | A declined request creates nothing. The new request creates exactly one PR with the right target, files, evidence and three required headings. |
| T9 | Use F7 to keep the plan open during the last step. Finish with it folded in another run. Leave unsent text in the editor. Resize, review history, restart and replace the plan. | The progress panel and banner count disappear automatically. One collapsed completed plan appears around the final thought. Press F6, select Completed plan, then Right to read all checked steps, Left to fold and Esc to return. The draft survives completion. No duplicate on redraw, extra turn, rerun or false completion on abandonment. A new plan starts independently. |
| T10 | Stop a build cleanly and rerun after removing only a disposable, idle build cache. | Rebuild succeeds without loss of source, index, history or work from another checkout. Record disk usage before and after. |

### Repeatable checks for the failure cases

Run these filters in a candidate containing the corresponding repairs.
The [run record](results/newt-testdrive-2026-12-30.md) identifies the
changes. Check each test count and result. A filter matching zero tests
or a platform skip leaves the case outstanding.

```sh
# T1 through T5
cargo test -p newt-agent --test posture_turn explicit_model_beats_saved_settings_on_resume
cargo test -p newt-core --lib tool_narration
cargo test -p newt-core --lib timed_build_trims_keep_the_build_route_and_checked_directory
cargo test -p newt-core --lib verified_pause_does_not_trigger_a_plan_repair
cargo test -p newt-core --lib silent_edit_report_gets_one_scoped_correction_and_an_evidence_note
cargo test -p newt-core --lib head_unmoved_with_staged_changes_gets_the_facts_note
# T6 and T7 use the real Git worker on a supported Linux or macOS host
cargo test -p newt-core --test native_git_broker_pipeline -- --confined-contract --governed-commits
cargo test -p newt-core --test native_git_broker_pipeline -- --confined-contract --pre-push
# T7
python3 scripts/test_pre_push.py
cargo test -p newt-core --lib pre_push_build_restrictions_explain_the_operator_handoff_without_publishing
# T9 on a Unix terminal
cargo test -p newt-tui --features rich-tui,live-spill --lib cockpit::session::plan_test
cargo test -p newt-tui --features rich-tui,live-spill --lib \
  rich_actions_hold_the_draft_and_commit_once -- --ignored
```

For the two Git commands, look for `GOVERNED_COMMIT_CASES_CONFIRMED` and
`GOVERNED_PRE_PUSH_CONTRACT_CONFIRMED` respectively. This custom test
binary needs the scenario flags to exercise both paths.

On **Linux**, also exercise T9 with the built-in delegated parser task.
Run `cargo test -p newt-agent --test terminal_exit_pty scoped::`. Confirm
that `scripted_parser_rehearsal` and `failing_parser_check_never_lands`
both ran. A pending, denied, cancelled or failed check must never announce
completion. Success must publish the plan once, even after a redraw.

If disk space is tight, stop starting builds. Inventory worktrees and target
directories, check free space, Cargo locks, open files and running jobs.
Keep the target for each concurrent build separate. Prefer serial runs and
lower parallelism. Clean only verified idle artifacts owned by this run.
Never clean a shared target just because a progress line stopped changing.

## Verify the work and the handoff

**5. Review in the nested checkout.** Compare against the recorded base.
Read the full diff and the untracked list. Commit only identified paths.
For the original exercise run the following from the repository root, one
command at a time. Stop at the first failure and retain its evidence.

```sh
git status --short --branch
git diff --check
git diff --cached --check
git diff --stat origin/main
cargo check -p newt-core -p newt-acp-worker -p newt-mcp-server
cargo check -p newt-mcp-server
cargo check --workspace
cargo check -p newt-tui
just ocap-check
python3 scripts/test_publish_order.py
cargo metadata --locked --offline --no-deps --format-version 1 | python3 scripts/check_publish_order.py -
cargo fmt --all -- --check
cargo build --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
just check
just cov-ci
```

Also run `cargo test -p newt-core --test closure_ledger` **on Linux**.
A zero-test result on another platform leaves that check outstanding.
Match the publish matrix to the actual publishable members. Inspect new
crate documentation and any public type changes. Do not raise a ceiling,
reduce coverage or skip a failing test to get a green result.

**6. Publish only after authorization.** At the staging checkpoint, compare
`git diff --cached --name-status` and `git write-tree` with the reviewed
changes. Authorize the commit only when the checks and contents match.
After Newt commits, compare `git rev-parse 'HEAD^{tree}'` to the
staged tree. Inspect `git log -1 --format=full` and `git status --short`
before retrying any ambiguous result. Inspect the parent too.

Ask Newt to push the feature branch with the normal hook. If a governed
hook cannot run required local resources, preserve the refusal, verify
that this is environmental and obtain an authorized operator handoff.
In the operator terminal, recheck the exact checkout, branch and HEAD,
then run `git push --set-upstream origin HEAD` with the same hooks. Never
disable the hook. If a prerequisite is needed, track its separate PR
and confirm that only agreed dependency commits travel with the work.

Ask Newt to open the PR. Read every draft. Reject unsupported behavioral
claims, incorrect dependencies and private logs. Verify the created PR
against the local checkout. Set `PR` to the number returned by the host.

```sh
head=$(git rev-parse HEAD)
printf '%s\n' "$head"
git branch --show-current
git ls-remote --heads origin "refs/heads/$(git branch --show-current)"
gh pr view "$PR" --json url,state,isDraft,baseRefName,headRefName,headRefOid,body
gh pr diff "$PR" --name-only
gh pr checks "$PR"
gh run list --commit "$head" --limit 100 --json name,status,conclusion,headSha,url
```

**7. Close the loop.** Compare all three head IDs and every PR file against
the reviewed range. Recheck after each repair or base merge. If a prerequisite
landed, fetch the current base, compare `git diff --name-only origin/main...HEAD`
with the original range and verify any extra files against the base. Investigate
workflow startup failures and distinguish an unassigned runner from a
failed test. Retry only a verified infrastructure failure on the same head.
If the head changes, repeat the relevant checks and refresh the evidence.
Leave draft status, merging, release tags and publishing to the operator.
If a release was paused, verify its source and artifacts independently
before any later release decision.

## Run record

Copy this block into a dated file in `docs/testing/results/`. Keep raw logs,
session identifiers, personal paths, infrastructure and credentials private.

```text
UTC date and observer role
Candidate version and source commit, platform, model, baseline commit
Repository, approved branch, permitted operations and stopping conditions
Original prompt, approved work, acceptance evidence for each item
Checkpoint time | observed step | last verified action | free space | next check
Case ID | expected | observed | first verdict | intervention | retest | evidence
Defect | minimal reproduction | failing test | fix PR | deployed build | resume outcome
Gate | tested commit | result | tests run or coverage | skipped or outstanding work
Local commit | remote commit | PR URL, base and head | hosted runs and outcome
Who edited, committed, pushed and opened the PR
Final verdict, unresolved findings, next owner and cleanup
```
