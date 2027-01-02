# Plan execution and flock members

Use `newt plan` to run a finite set of steps in a Git repository. In chat,
use `/flock` to manage members that can stay active across turns.

## Review a plan before running it

```sh
newt plan --goal "Add a regression test for empty input" --output steps.toml
newt plan steps.toml
```

The first command asks a model to write a plan. The second prints a preview
without calling a model. Review the dependencies, file permissions and
`verify` commands in the TOML. Authored plans start with restricted permissions.
Grant only the access needed for each step.

```sh
newt plan steps.toml --execute
```

This approves the file, including its acceptance commands. Shepherd assigns
a coder and reviewer to each leaf in dependency order. They work in an
isolated Git worktree. A step can succeed without a commit when the existing
tree already passes its check. A failed step stops execution.

The default limit is eight leaves. Use `--max-leaves` to set a different
limit. Once a step runs, Newt writes `steps.run.toml` next to the source and
leaves `steps.toml` alone. Changed steps land on `shepherd/*` branches.
Use the final `flock/*` branch and commit printed by a completed run to
review the combined changes.

The former `--shepherd` switch is accepted for one release. It has no
effect. Passing it with a file alone still previews that file.

## Limit each member's permissions

Use `needs` to limit a step. A `read_only` member returns findings for
review. A `build` member can read and run its named check. Neither may
edit files. Use `edit` for reading and writing, or `edit_and_build` for
editing and running the named check. The host runs the final check.

A file must grant the corresponding permissions in `caveat_policy`.
Omitted permissions stay denied. An unknown `needs` value means `deny`.
Older files without `needs` use the permissions they explicitly request.
A step with no permissions stops before opening a worktree.

```toml
[team_ceiling]
fs_read = "all"
fs_write = ["src/parser.rs"]

[[subtask]]
id = "parser"
instruction = "Handle an empty record"
needs = "edit"
context = ["src/parser.rs"]
verify = "cargo test"
[subtask.caveat_policy]
fs_read = "all"
fs_write = ["src/parser.rs"]
```

Here only the host runs `cargo test`. It needs workspace write permission
to set up the worktree. The member can edit only `src/parser.rs` inside
that worktree. Session and role limits still apply. None of these steps
requests network access.

Use `context` to assign existing files to a coder. The member's
`write_file` tool lists only those paths. The assignment cannot expand
the role, team or session permissions. A missing file or a path outside
the write grant stops the step. The host keeps the acceptance check,
even for `edit_and_build`. Retrying the step keeps the same assignment.

Omit `team_ceiling` to derive it from the leaves. Preview and execution both
reject a wider ceiling and name the excess permissions.

### Limit model calls

Set `max_calls` under `[team_ceiling]` for the run or under a step's
`[subtask.caveat_policy]` to narrow that step. A coder, its reviewer and
their retries share the step limit. All steps draw from the team limit.
For example, with two calls left a coder can use one and leave one for
review. A retry spends another call. Tool calls are counted separately.

With no explicit team ceiling, the largest leaf limit applies to the
team. A leaf without a limit leaves that axis unrestricted until the
session and role limits apply. An exhausted budget stops the next
member. If a member's attempt journal is missing or inconsistent, the
host keeps the full reservation charged and stops the step.

## Run once with an independent check

```sh
newt plan --goal "Cover empty input in the parser tests" --one-shot --locked-verify "cargo test"
newt plan steps.toml --one-shot --locked-verify "cargo test"
```

Pick one of these commands. The first authors and runs a plan, then records
the run in `plan.run.toml` in the current directory. The second runs an
existing plan with the same one-shot policy and writes `steps.run.toml`.

With `--goal`, one-shot grants worktree reads and writes within each
step's declared needs. With a file, it preserves the file's read and write
limits, including omitted permissions. Both modes deny member execution
and network access. Newt discards the plan's `verify` commands and the
host runs the independent check. Use `--execute` to run a reviewed file's
own checks.

Newt chooses the first available check in this order.

1. `--locked-verify`, which applies to every step and requires `--one-shot`.
2. `shepherd_check` under `[tui]`.
3. The project check, in order of preference. A Justfile selects `just check`,
   a Cargo manifest selects `cargo test`, and `pyproject.toml`, `pytest.ini`
   or `tox.ini` selects `pytest -x`.

If no check is available, Newt stops. Review the project check and any
formatting commands before running an unfamiliar repository.
`NEWT_FLOCK_NORMALIZE` overrides the formatter. Set it to `none` to skip
formatting.

## Work with members in chat

- `/flock` lists members. Use `/flock new [name]` or `/flock stop <name>`
  to start or stop one.
- `/flock on` and `/flock off` are short for `/flock shepherd on` and
  `/flock shepherd off`.
- `/flock tui` opens one menu with shepherding and the coder and reviewer
  seats. Choose a row to change it. Esc closes the menu.
- Use `/flock shepherd on` before planning a task with an explicit file list,
  even for one step. Only a flock can enforce the list. If none is available,
  Newt asks before it works without the limit, in every mode. Where nobody can
  answer, it stays in plan mode and starts no work.
- To continue a flock's plan without the flock, use `/flock shepherd off`. Newt
  asks about the waiting plan again and keeps its finished steps.
- If a plan is stuck, `/plan` shows what it waits for. `/plan run` asks for
  approval again, and `/plan clear` drops it.
- With shepherd on, a coder and reviewer also handle approved multi-step
  plans. With `/flock shepherd off` (the default), the planner can implement
  plans without a file list. CLI plan execution always uses shepherd.
- `/settings shepherd-coder` and `/settings shepherd-reviewer` select member
  routes. To save a choice, set `shepherd_coder` or `shepherd_reviewer`
  under `[tui]` with a configured backend and optional model. With neither
  set, both members use the session's backend and model. That also happens when
  a model is set with no backend, and Newt says so before you approve. See the
  [interactive controls](../../newt-tui/README.md#shepherd-mode-and-the-sub-agent-list).
- For a plan with an explicit file list, compare the listed paths and host
  checks with your task before approving it. For an ordinary coding step
  with no `verify`, the dialog shows `shepherd_check` from `[tui]`. If neither
  command is set, ask the planner to add a check before work can start.
  Turn on `/context record on`
  before the planning turn to [inspect a member result](context-browser.md#reopen-a-member-result)
  with `/context result`.

## Rehearse one scoped parser repair

On Linux with the Rust toolchain installed, run the same deterministic
test that the workspace CI job runs.

```sh
cargo test -p newt-agent --test terminal_exit_pty scoped:: -- --nocapture
```

Each scenario starts in a disposable Git checkout with one failing Rust
test. The operator denies one plan, cancels a running check, then approves
a repair. A separate case makes a partial repair and verifies that a
failing check prevents a landing.

For a release, choose one installed model on a trusted local,
OpenAI-compatible server. Set `NEWT_REHEARSAL_ENDPOINT` to the server
origin without a path or credentials. Set `NEWT_REHEARSAL_MODEL` to the
exact model name. Capture the comparison in a private log.

```bash
set -o pipefail
umask 077
log=$(mktemp)
echo "$log"
cargo test -p newt-agent --test terminal_exit_pty -- --ignored --exact \
    scoped::local_model_matches_scripted_parser --nocapture 2>&1 | tee "$log"
```

The release test runs the same three operator decisions with scripted and
local replies. It compares the members, edited paths, check results,
verdict and landing. Each run also verifies the retained draft, model
inputs, original checkout and sibling workspace. The log identifies
the model and each trial by its journal head. A failed comparison blocks
the release. Review the log before sharing it. A failed test can include
terminal output and local paths.

A member’s writes are limited to its worktree and any approved build
scratch space. Your saved write approvals stay with your own session.
A read-only reviewer gets neither write permission.

## Send a brief to a named worker

In interactive chat, turn on `/flock shepherd on` and run
`/flock new reader`. Ask the lead model to use the bundled
[`herding` skill](../../newt-tui/assets/bundled-skills/herding/SKILL.md)
to send `reader` a short, specific task.

Review the worker, route, access and brief. **Send once** sends the brief
and shares the worker’s reply with the lead. **Deny** refuses it. Dismiss
the dialog to leave it pending, then use `/flock review reader` to reopen it.
The worker keeps its existing limits. Check the result independently before
relying on a worker’s report.

Type `/flock` for progress. A busy or unavailable worker receives nothing.
Newt also stops for ambiguous names. It keeps each dispatch receipt for
the session, so reconnecting to a pending request or retrying the same
brief for that task never sends it twice. If the session ends, the workers
and pending reviews end with it.

### Review dispatch feedback

Persistent chat compares a brief with your last 30 days of decisions for
the named worker in this workspace. The question flags a change of brief,
route, permissions or tools. Mixed decisions reduce confidence. A familiar
request still waits for **Send once**. Closing a question records nothing.

The review gives the ID of the latest decision for this exact brief and
access. Run `/flock triage` for all active decisions, newest first. Use
the first ID on a row to update feedback. These commands leave permissions,
pending questions and worker inboxes alone.

| Command | Effect |
| --- | --- |
| `/flock triage correct ID denied` | Replace one decision. Use `approved` to correct the other way. |
| `/flock triage retract ID` | Withdraw one decision. |
| `/flock triage forget ID` | Remove every match for that worker, brief, route, access and tool set. |
| `/flock triage reset` | Archive this workspace’s journal and clear its active feedback. |

Newt stores a separate journal for each workspace under
`~/.newt/herding/` or the configured user directory. Rows contain the
worker name, time, decision, write status and content IDs. The brief,
file names and replies stay out of the journal. Corrections and removals
append to the audit trail. Removed and expired evidence has no effect
after restart.

When a save would take the journal past 8 MiB, Newt leaves it readable
and skips the save. Use `/flock triage reset` to start fresh. This keeps a
private `.archive` copy alongside the journal. The new journal records the
copy’s content ID. Earlier decisions no longer affect reviews.

Ephemeral chat skips the journal. If Newt cannot verify or update feedback,
it still asks for your decision.

## Migrate old configuration

Newt rejects `[crew]`, `[crews.<name>]`, `crews/*.toml` drop-ins and the
`crew` flag in persona front matter, including `false`. It leaves the
original files in place. There is no automatic translation of permissions.

1. Check the user and project configurations, adjacent drop-ins and active
   personas. Save a copy of any settings you intend to replace.
2. Review limits on files, commands, network access and calls. Preserve
   required restrictions in role profiles and permissions before using the
   new commands. If a limit cannot be represented, keep that workflow paused.
3. Move old drop-ins out of the active directories. Remove the old keys
   after review. Use `newt config` to confirm that configuration loads.

Use the member controls above in place of `/crew` and the old `/team`
guidance. For standalone tasks, replace `newt crew` with a reviewed plan or
an explicit one-shot run. The old `crew` and `compose_roster` tools are
gone. Setting `NEWT_TEAM` has no effect. Remove it from launch scripts.

## Read headless events

`newt headless --events` writes a contract record with
`contract_version = "3"`. Inspect `effective_config.flock` and, when
present, `receipt.features.flock`. A headless worker can serve as a member
but cannot start additional flock members. It reports `off` and `unsupported`,
including with `--obsessive`. Requiring `flock` stops before inference.

A headless member reports its loadout ID and a map of permitted tool
names to content IDs in `member_loadout`. The map includes discoverable
tools. Each tool ID covers its definition and grant. A reviewed Python
tool's source ID contributes to its tool ID. The reviewer and specialist
check their receipts in process. This receipt identifies the permitted
tools. Decisions on individual calls do not change the loadout ID.

An embedded host can call `TurnDriver::retain_member_tools` to remove
tools from the current brief. The next request omits those tools.
Adding tools requires a new brief. A durable member takes session
permissions at launch and keeps its call budget across messages.

Use `LiveHooks` to observe progress and command output. For one member
brief, pass a `newt_core::agentic::MemberToolHook` to
`TurnDriver::submit_with_member_hook`. In `before_call`, return
`MemberToolAction::Cancel` to skip one call. Use `LimitReadLines(n)` to
lower the line count for one `read_file` page or `LimitGrepResults(n)`
to lower the match count for `grep`. SmartHarness omits `grep`.
A larger cap preserves the caller’s count or the tool’s default. A zero
cap or a cap for a different tool cancels the call.

Return true from `redact_result` to withhold completed text from the
model. The tool's effects and any output already streamed to the
operator remain.

See [the tool set comparison](member-tools-comparison.md) for a worked
example and [reviewed tools](user-tools.md) for the separate opt-in that
lets a shepherd request a read-only Python specialist.

## Give a headless run fewer permissions

A program that starts `newt headless` for one task can hand it less than the
confined lane allows:

```
newt headless --instruction-file task.md --grants grants.json --require-fence --events run.jsonl
```

`grants.json` names every axis. Each is `"all"` or `{"only": [...]}`:

```json
{
  "fs_read": "all",
  "fs_write": {"only": ["/work/repo/src"]},
  "exec": {"only": ["cargo", "git"]},
  "net": {"only": []},
  "max_calls": "unlimited",
  "valid_for_generation": "all"
}
```

The run holds what both the file and the confined lane allow, so a path outside
the workspace stays closed even when the file names it. `--grants` selects the
confined lane, and nothing in the environment can widen it.

The first line of `--events` is a `grants` record, written before the model is
asked anything. It states the permissions in force, and whether the system can
hold programs the run starts to the write grants. Linux needs Landlock for
that, and macOS has it built in. Windows cannot do it. There newt refuses any
program it would have to run unconfined, and `--require-fence` stops the run
before it starts.

## Offer MCP tools to a headless run

`newt headless --mcp` connects the servers in `mcp.toml` and offers their
tools to the model. Offering is not authorizing: a call needs a grant. Name
the tools that may run on the launch command line, one flag per exact
`server__tool` name:

```
newt headless --mcp --mcp-grant noca__ping --mcp-grant noca__run
```

Every MCP tool not named is refused, and a name no connected server offers
stops the run with an error naming it, so a typo cannot silently grant
nothing. Grants come from the command line only: configuration files can
never mint them.

Branch on the contract version when reading archived runs. Versions 1
and 2 used `crew` for a different runner. Keep those measurements separate.

Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 22:44 EST | Date: 2026-12-27
