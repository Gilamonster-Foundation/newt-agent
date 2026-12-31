# Newt test drive on 2026-12-30

**Verdict at the task handoff — assisted completion.** Newt opened
[PR #3932](https://github.com/Gilamonster-Foundation/newt-agent/pull/3932)
and later committed its CI repair. The operator supplied corrections, ran
independent checks and pushed through the normal hook. This run established
a working supervised route. Unattended publication remains unproven.

[Repeat this User Acceptance Test](../newt-testdrive.md)

## Conditions

- macOS on Apple silicon, rich terminal, local `qwen4-35b-a3b`, Newt 0.9.0.
  The interim signed builds included local changes. A version string alone
  cannot identify which repairs were in use.
- One saved conversation, launched from a parent workspace with the
  project in the nested `newt-agent` checkout. The feature and the initial
  release build both started from `7f4f0a9fd3fa`. Work stayed on
  `step-9.7-refine-core-boundaries` for the refactor. Harness and hook
  fixes were separate work. The operator paused the release.
- The observer checked the pane at five-minute intervals and on demand,
  examined the actual process, tool events, diffs, checks and disk space,
  and answered in-scope prompts. Sleep interrupted observation. An
  AC-powered sleep hold was tied to the active process for later checks.
- The original request was “suggest a set of refactors for newt-agent
  code base”. The operator approved five items and later authorized
  completion through a feature PR. The final saved checklist added the
  push and PR as its sixth item. Intermediate plans split the work further.
- Newt made both refactor commits and opened the PR. The supervising Codex
  session diagnosed the blockers, developed and tested the harness repairs,
  supplied corrections, integrated the approved hook prerequisite and made
  both pushes from the operator terminal. The human operator controlled
  the release, draft status and merges.

## What happened

Times below are UTC, rounded to the minute of the recorded exchange.
Some operations span several exchanges. The evidence comes from the
saved turns, independent Git and build checks, and the published PR.

| Time | Observation | Intervention and evidence |
|---|---|---|
| 02:00–02:07 | Newt inspected the workspace and proposed the refactor. | Reviewed the five goals and their Cargo checks, then approved implementation. |
| 02:12 | An edit had ambiguous context in the manifest. The reply degenerated into promises to call `edit_file`. | Preserved the reply, checked the partial diff and stopped the stalled turn. The stored answer was 186,568 bytes. One line repeated 1,097 times. |
| 02:45–03:08 | Restart exposed model selection, relative workspace and build permission problems. | Resumed by the same ID with an explicit backend and model, an absolute parent path, a checkout write grant and build permission. Used the resolver line to distinguish `members` from `default-members`. Confirmed the TTY extraction. |
| 03:19–04:05 | Disk pressure and loss of the target directory forced a rebuild. Trimmed, timed build requests and offline tooling needed separate diagnosis. | Reran the affected checks, isolated build directories, reduced debug output and concurrency, and checked available space. Used the real release checker with offline metadata. It reported 33 crates in order. All 65 publication tests passed. |
| 04:05–04:21 | Newt finished the MCP and panel work and reported a requested pause. The harness could warn that no action occurred. | Verified the diff independently. Reproduced the erroneous extra request in an isolated replay. Kept the pause in effect until the next specific instruction. |
| 04:21–05:16 | A second ACP configuration read had disappeared. Workspace inventory and width checks were stale after extraction. The default build also depended on member order. | Restored the read and its notice handling. Verified 34 workspace members including the web package, updated the width control to the moved file and restored core first in the member list. All 32 markup checks passed with the detectors intact. |
| 06:17–06:18 | The feature needed the offline hook prerequisite. | With approval, attached `21cb420f` separately and verified the tested diff. The index showed 88 entries including three renames, accounting for 91 paths. |
| 06:18–06:56 | The native Git broker rejected a fresh grant twice. Its worker saw the wrong session generation. | Tested the clock fix and nested checkout path, installed the repaired build and resumed the same conversation. Newt committed `1ef97e57`. Checked the branch and worktree before proceeding. |
| 06:58–06:59 | A reported server refusal had only a plan update behind it. A real push then failed locally. | Required an actual tool result. The first failure was in the offline hook. The remote had not accepted a push. |
| 06:59–08:33 | The offline prerequisite also needed the published dependency pin. At 08:17 a retry exposed a nested sandbox denial during test discovery. Real tests also needed local resources unavailable inside the confined hook. | Included the follow-up `c1dccc9b` in the feature history at `ca89c145`. Used the operator terminal for the normal push. The hook passed 12,102 tests. Verified the remote head before asking Newt to open the PR. |
| 08:33–08:35 | Two drafts misstated behavior and dependency changes. | Declined the wording. Both readers already reported to stderr. Only CLI and TUI gained direct MCP config dependencies. Supplied corrected text and explicitly authorized another attempt. Newt opened #3932 against `main`. |
| 08:45–08:51 | Hosted policy and Linux dependency checks failed. The model then claimed five edits on a turn with zero calls. | Reproduced the checks, compared the diff to the report and sent Newt back to the exact files. The retry produced real edits and verification. |
| 10:07–10:21 | The model reported a commit that did not exist. HEAD was unchanged and ten files were still staged. | Compared the tested and staged trees, required real Git calls and verified Newt's `b61b682d` commit. The operator pushed again through the hook and verified the remote. Newt acknowledged the handoff and paused. |
| After handoff | The operator made #3932 a draft. The finished checklist stayed pinned above the prompt. | Preserved the draft. Recorded the completed-plan display as a separate failure and reproduced it on a six-step terminal replay. |
| 12:03–12:08 | The pane returned to its shell with the original resume instruction. The macOS terminal job finally ran after earlier attempts failed to acquire a runner. | Verified the saved plan, unchanged final exchange and 28 stored turns. All 21 checks and all eight workflows on `b61b682d` passed. The PR was still a draft. |
| 12:42–12:52 | Six repairs had reached the base branch. | Confirmed that the local combination of `f6deaf4303cb` with the three outstanding repairs matched the reviewed tree. Kept the feature PR and release artifacts separate. |
| 13:21–13:37 | The combined source passed `just check`. A manual release rehearsal began separately on the six-fix base. | Staged the signed local build `0.9.0 (f50b6fde1bbe)`. Replayed the long response, model selection, paused work, build limits, nested commits, failed hook handoff, unsupported reports and plan history through that CLI. |
| 13:35–13:42 | Linux CI still waited for the retired progress row after a successful delegated step. | Reproduced the failure with the same terminal scenario on macOS. Checked the actual transcript insert separately from repaints. The revised exercise rejected the old binary and passed ten tests with the repaired CLI, including denied, cancelled, failed and successful work. The optional live-model comparison was excluded. |
| 13:42–13:43 | Deployed the verified CLI and MCP server and resumed the original conversation. | Confirmed the executable, model, final exchange, one folded **Completed plan (6/6)** and no pinned count or panel. Used F6 and Right to read all six labels, compared them with saved steps, then folded with Left and returned with Esc. All 28 turns, the saved plan and conversation tip were unchanged. The same clean refactor tree still matched the remote draft. |
| 13:44–15:04 | A test still expected the old panel in both the Linux test and coverage jobs. Some unrelated macOS jobs could not acquire runners. | Repeated the delegated scenarios three times against the installed binary. Pushed the test-only correction `37527f65` after the local gates. Confirmed both parser cases ran and passed in the hosted Linux test log. Retried unassigned CI jobs only after checking the head, zero steps and runner annotation. |
| 15:11–15:16 | The runbook needed a check against the combined build. | Ran all twelve commands in the regression section on `f50b6fde1bbe`. Both governed Git checks passed, as did 34 Python hook tests, nine plan tests and the separately selected real-terminal test. |
| 15:12 | The [release rehearsal](https://github.com/Gilamonster-Foundation/newt-agent/actions/runs/52758706575) on `f6deaf4303cb` finished on the third attempt. | Recorded a runner assignment failure and an archive upload timeout on earlier attempts. The rehearsal covered only the six repairs on the base branch. |
| 15:19–15:31 | The operator handed v0.9.0 to a separate release agent. | Verified #3932 had returned to ready for review. Assigned the open test-drive PRs to [v0.9.1](https://github.com/Gilamonster-Foundation/newt-agent/milestone/15) and left release decisions with the operator. |

## Evidence against the approved plan

| Item | Checked outcome on `b61b682d` |
|---|---|
| Shared configuration | Both readers use `newt_core::tty::read_with_notices`. Notice delivery and the second ACP read remain intact. |
| Model default | MCP uses the shared default from `Config`. |
| Crate boundaries | New terminal and pure capability crates have READMEs and publication entries. The auto-apply policy is still in core. |
| MCP imports | The shim is gone. The CLI and TUI use direct dependencies on `newt-mcp-config`. |
| Panel navigation | Common cursor movement lives in the TUI panel layer. |
| Delivery | The feature PR targets `main`. Its head matched the local commit and reviewed tree. [The hook prerequisite](https://github.com/Gilamonster-Foundation/newt-agent/pull/3931) landed separately. |

The repair kept the existing Linux CLI dependency ceiling of 640. Before
the correction the tree resolved 642 packages. The new leaves each resolved
two packages. Consolidating YAML parsers changed which Rust types callers of
`newt-skills` name directly for `UserTool.parameters` and `SkillError::Yaml`.
The crate README documents `yaml_serde::Value` and `yaml_serde::Error`.

For the repaired feature, the original Cargo checks, format, workspace
build, Clippy with warnings denied, workspace tests, `just check` and
`just ocap-check` passed locally. The workspace run reported 12,253 passing
tests. The targeted verification included eight dependency ledger checks
and 65 publication tests. Coverage was **88.02%** against an **80%** floor.
The final push passed **12,102** selected tests. These runs overlap.
Their counts should never be added together.

The host still listed **93 paths** after the prerequisite landed. Comparing
the same head with the updated base `45d24005` gave **91**. The only
extra paths were `.githooks/pre-push` and `scripts/test_pre_push.py`.
Both matched the base byte for byte. The host's list matched the full
comparison with the original base. The difference was accounted for.

## Regression checks and open limits

These are focused retests. Some use a scripted model response against the
real client, others exercise a live session. A fixed replay does not imply
that a later model will make the same choices.

| Case | First result and retest |
|---|---|
| T1 | An explicit model could lose to saved settings. [#3934](https://github.com/Gilamonster-Foundation/newt-agent/pull/3934) passed new and resumed request checks and preserved the saved preference. The live retry used the absolute workspace root. Relative roots are tracked separately in [#3927](https://github.com/Gilamonster-Foundation/newt-agent/pull/3927). |
| T2 | The original loop blocked the task. [#3930](https://github.com/Gilamonster-Foundation/newt-agent/pull/3930) interrupted the recorded stream within 8 KiB and recovered to a real edit. A repeating fixture stopped after three attempts without editing. Resume preserved the full stored answer, retained both user requests and replayed none of the repeated lines. |
| T3 | A timed, trimmed command could lose its output to a separate shell denial. Five terminal variants passed with [#3966](https://github.com/Gilamonster-Foundation/newt-agent/pull/3966). The shorter limit won with a 15-second wrapper and with a 250-second wrapper around a 120-second request. A hidden justfile completed normally and timed out under the one-second limit. |
| T4 | A verified pause was misclassified as plan repair. With [#3967](https://github.com/Gilamonster-Foundation/newt-agent/pull/3967) the read and action replays each finished after the result and report. No extra request or warning appeared. |
| T5 | Two unsupported success reports required operator correction. [#3935](https://github.com/Gilamonster-Foundation/newt-agent/pull/3935) was exercised with existing files and a staged checkout. Repeated claims produced one correction and a notice. Actual recovery left no stale notice. A plan-only update still requires an independent remote check. |
| T6 | [#3933](https://github.com/Gilamonster-Foundation/newt-agent/pull/3933) carried the session clock to the Git worker. An authorized commit succeeded, an expired grant failed, and the nested checkout test preserved its parent. Both feature commits were made through Newt. |
| T7 | Offline Python discovery and the Git dependency pin were repaired in #3931. [#3964](https://github.com/Gilamonster-Foundation/newt-agent/pull/3964) separated discovery from execution and verified the operator handoff message. The restricted environment still refused nested sandboxing and mock listener creation. Operator pushes kept the hook enabled. |
| T8 | Both inaccurate drafts were declined. A corrected, newly authorized request created one PR. Publication was assisted. |
| T9 | The old UI kept both a completed banner count and the panel after restart. A real-terminal regression failed before the fix. A six-step CLI replay with [#3965](https://github.com/Gilamonster-Foundation/newt-agent/pull/3965) showed one folded entry, with keyboard access to all six steps, on completion and resume. Unicode and monochrome renders passed. The stored steps and turn count stayed unchanged. A separate test caught delayed publication behind a live tool and passed after the writer began checking for a waiting plan. |
| T10 | The real run needed disk recovery and a repeated build. Later cleanup checked ownership, locks and active processes. The repaired feature's workspace run went from 24 GiB free to 14 GiB. After coverage the recorded free space rose from 13 GiB to 20 GiB during cleanup. We did not deliberately exhaust the disk or run a separate destructive trial. |

## Reuse the interventions

When an assertion is uncertain, stop at the narrowest checkpoint. The
following prompts capture the useful corrections from this run.

> Your last turn recorded only a plan update. Run the approved operation in
> the nested checkout. Report the actual result and pause on a refusal.

> The reported commit is absent. The tested files are still staged. Check
> HEAD, status and the staged tree first. If they still match the reviewed
> state, make the authorized commit once and show its actual Git log entry.

> I declined the draft wording. Preserve the existing behavior in the
> description and name only dependencies verified in the manifests. Use
> the approved replacement text for this PR. Pause after creation.

**Release boundary.** The operator paused v0.9.0 during the test and then
handed release work to a separate agent. Pending changes target v0.9.1
or later. The local replay combined `f6deaf4303cb`, `bded3038ce44`,
`e4e198975cdc` and `7fc600d9afe9`. It preceded the test-only change in
`37527f65`. Verify the source and artifacts of any published release
separately from this record.
