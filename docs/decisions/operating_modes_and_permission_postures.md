# Decision: separate operating modes from permission postures

**Status:** Accepted
**Date:** 2026-07-24

Newt has two independent session controls:

| Control | Command | Purpose | Authority effect |
|---|---|---|---|
| Operating mode | `/mode` | Guide how the harness and model approach work | None, except `plan` and `diagnose` may narrow the turn to read-only |
| Permission posture | `/posture` | Apply configured skill/framing and an optional OCAP permission floor | A configured floor is meet-only; never widens |

The old `/mode <configured-name>` permission surface overloaded behavior and
authority. That made a phrase such as "developer mode" ambiguous: did it mean a
workflow, a permission grant, or both? The split makes the security claim
visible in the command vocabulary. An operating mode never grants permission,
and a posture never silently changes the requested workflow.

## Operating modes

`/mode` lists the active mode and a human-readable description of every choice:

- `chat` — collaborative default.
- `dev` — TDD, worktree-safe Git behavior, targeted tests, and the workspace's
  full preflight before proposing or pushing a PR.
- `admin` — do no harm, make minimal changes, respect privacy, and treat
  elevated power responsibly.
- `plan` — write a plan without mutating files or external state.
- `diagnose` — gather evidence and identify root cause, then ask whether to
  switch to `plan`.
- `auto` — let the model select `chat`, `dev`, `admin`, `plan`, or `diagnose`
  for a later action-shaped turn through the presence-gated
  `select_operating_mode` tool. The transition is conversation-local and
  next-turn-only: it cannot change the disposition, caveats, or permissions
  already frozen for the current turn. Protected ask, research, explanation,
  and plan intake wins over a stored action style. Before the model makes a
  selection, a deterministic fallback maps action, research, explanation, and
  plan intake to `dev`, `diagnose`, `chat`, and `plan`, with explicit planning
  or administration language selecting those bounded styles.
- `full-auto` — carry safe, in-scope work to completion with minimal
  interruption; it still cannot bypass permissions or unresolved human
  decisions.

The human-selected mode is session-scoped and survives `/new` because it is
composed into the ephemeral system prompt on every turn. A model-selected Auto
style is conversation-scoped and is cleared at a conversation boundary or by
an explicit human `/mode` selection. Neither is appended to the frozen
conversation prompt.

`plan` and `diagnose` are enforced, not merely suggested. The same effective
`PromptIntake` feeds the model card, durable artifact, advertised catalog, and
dispatcher:

- `plan` uses a dedicated Plan disposition. It permits reads and the
  harness-owned `update_plan` ledger. It may also exit a model-entered legacy
  plan phase, which only removes that self-clamp and cannot override a human
  `/mode plan`. It denies workspace writes, command execution, network access,
  permission grants, and generic MCP tools.
- `diagnose` uses the bounded Research disposition and cannot update the plan
  ledger. It may gather remote read-only evidence when the underlying network
  posture permits it, but cannot write the workspace or spawn commands.

Both modes also meet the turn's caveats with a read-only clamp. Plan's clamp is
offline; Diagnose preserves only the session's existing network reach for
read-only evidence. The catalog and caveat layers therefore fail closed if a
model fabricates a mutating tool call, without advertising `web_fetch` in
offline Plan.

The older model-entered `enter_plan_mode` phase is still recognized. It is
reported to the model as the effective `plan` style so guidance and enforcement
agree, and its clamp applies immediately to later tool calls in the same
inference round. Its state is injected per TUI session rather than stored
process-wide. Any explicit human `/mode` selection, new conversation, or
restored conversation clears that task-scoped phase before applying the
selected operating mode.

`dev` and `full-auto` supply explicit TDD, worktree-safety, verification, and
preflight guidance to the model. This decision does not claim that prose is a
push interceptor: a mandatory harness-owned `/preflight` gate is separate work.

## Permission postures

`/posture <name>` resolves the existing configured binding and atomically
applies every component it names: skill, framing, and an optional permission
preset. A binding may intentionally contain only skill or framing; in that case
it does not alter authority. An explicitly named preset or skill that cannot be
resolved is still a hard error. For compatibility, these bindings remain stored
under `[modes.<name>]`; changing that public TOML schema requires a separate
migration.

Posture skill text, custom framing, and the computed permission-floor summary
when present are also composed from live state on every turn. Consequently:

- `/posture off` removes both enforcement and model guidance;
- switching postures cannot accumulate contradictory prompt fragments; and
- `/new`, resume, or persona prompt rebuilds cannot silently discard the active
  posture.

The OCAP rule is unchanged: effective authority is
`session_base.meet(posture_clamp)`. With no configured preset the clamp is the
identity, so authority is unchanged; a configured preset can only narrow.

## Future advanced planning and crew orchestration

Advanced orchestration is an explicit opt-in layer, not default `/mode plan`
behavior:

- A **Plan** is an ordered, executable unit of work.
- An **Epic** is a plan of Plans.
- A `crew` tool may receive a bounded context capsule plus a prompt for an
  entire Plan or one Plan item. A delegated crew may recursively call `crew`
  for its own Plan items.
- Each delegation pushes the caller's conversational context and memory onto a
  harness-owned stack. When the child returns, the harness records its bounded
  result, pops the stack, and restores the caller's exact context and memory
  before continuing.
- A crew may reuse the current model or select among configured backends under
  explicit orchestration policy. Merely entering `plan`, `auto`, or `full-auto`
  never enables recursive delegation or cross-backend selection.

That design needs explicit depth, context, token, authority, cancellation, and
failure-propagation bounds before runtime implementation.

## Out of scope

- Persisting an operating mode across process launches.
- Letting a model select `full-auto` implicitly.
- A `/tdd` workflow command or mandatory `/preflight` push gate.
- Runtime Epic execution, recursive `crew` calls, and context-stack restoration.
- Dispatch topology (`single`, `crew`, `mesh`, `remote`). That is an orthogonal
  future control and must not overload either `/mode` or `/posture`.

## Demonstrating DevOps in Herdr

Start an interactive Newt session inside Herdr on macOS or Linux (including WSL).
Type `/devops on` for a side-by-side shell or `/devops on horizontal` for
a shell below Newt. To share an existing shell in the same tab, use
`/devops on attach PANE` with its Herdr pane ID. The shell stays alive when
you leave DevOps.

Ask Newt “Help me find the biggest directories in my home folder.” It should
give you a command to run, explain the flags and output, and wait for you.
A request for a runbook should produce steps you can follow. To have Newt
type a particular step, ask it explicitly to type in your shared shell.

1. In the operator pane run `printf 'service healthy\n'`. Ask Newt what the
   terminal shows. Its `devops_pane` tool reads rendered text and recent
   scrollback on demand. Try “take a look, what do you think?” after granting
   session typing in step 2. Newt should explain the visible output and leave
   your prompt alone.
2. Enter `/devops drive`, then ask “Find the largest directory under ~/workspaces.”
   Once the result appears, ask “What’s the largest folder under that directory?”
   Drive can propose a command for each investigation, including follow-ups. “Take a look” still only reads. Switching into drive
   starts with a fresh typing approval. The approval shows the
   literal text and whether Enter will be sent. Choose **Allow once** or
   **Allow typing in this pane for this session**. The input runs with your
   shell's permissions. Use `/devops revoke` to end the grant; `/devops resume` shares again and prompts for typing.
3. Use `/devops pause` before displaying private output. `/devops resume`
   resumes observation. Changing conversations or leaving the mode ends the grant.
4. With Pi installed and configured, enter `/devops pi on`. Ask Newt to
   delegate a focused task to Pi and read back its result. Herdr opens a
   separate interactive Pi pane using your Pi configuration and permissions.
   You can watch and steer the worker directly. `/devops pi off` blocks further
   delegation and reads from Newt. Pi and its current task remain visible.
5. Enter `/devops watch 2` in Newt. In your shell run
   `for n in 1 2 3; do echo "Finished stage $n"; sleep 5; done`.
   Watch for a progress comment in Newt while the loop runs. With no argument,
   `/devops watch` samples every 10 seconds. The allowed range is 2–300
   seconds. The small `[· pane 10s]` marker beneath the chat prompt pulses
   on each sample. Polls use no transcript rows or model calls. Changed output goes to your selected HTTP model. Idle screens
   generate no requests. The watch can explain progress, errors, or completion
   without receiving any typing or delegation tools.
6. Enter `/devops watch off` and repeat the loop. Comments should stop.
   Pausing sharing, selecting another pane, switching model or conversation,
   and leaving DevOps also stop the watch. Start it explicitly to resume.

You can enter either `/devops watch` or `/devops drive` directly from normal
chat. Each opens a shell if needed and reuses the selected pane otherwise.
Watching can stay on while you drive. Use `/devops on` to return to coaching.
Use `/devops status` to inspect sharing and grants. `/devops off` ends
sharing. `/mode default` returns to normal chat from any mode.
The previous `/mode devops` and `/devops watch on` commands remain available.
The Pi workflow follows the visible-helper pattern in
[Shepherd's Pi](https://github.com/hartsock/shepherds-pi).

### Triage tools and runbooks (#3547)

DevOps can also help with an incident without typing anything. `devops_read_pane`
reads the shared screen and takes no arguments, so it cannot type. The
`runbook` tool lists, reads and saves Markdown runbooks under
`.newt/runbooks/` in the workspace. The tool uses the same filesystem
permissions and prompts as `list_dir`, `read_file` and `write_file`.

To use another directory, set `dir` under `[runbook]` in your user
configuration. Relative paths start at the workspace root. You can also
use an absolute path or a path starting with `~/`. A configured directory
inside a Git worktree requires `allow_git_worktree = true` in that same
section. To keep using the old workspace `runbooks/` directory, configure
it explicitly. Existing files can also be moved to `.newt/runbooks/`.

The operator chooses which MCP tools join the session, in their own config:

```toml
[runbook.tools]
"docs__search"  = "read"   # runs without a prompt
"tickets__note" = "ask"    # prompts on every call
```

`/devops runbook setup` builds this table for you from the tools your connected
servers offer. It proposes Read for lookups and metrics queries, Ask first for
anything whose name sends outward (send, post, notify, reply, publish,
broadcast), and Off for everything else, and `test N` tries one read tool. The
proposals are hints from tool names and server annotations; only your answer
becomes a level. A tool that sends outward is held at Ask first even if the file
says `read`. Setup also pins each tool to its definition and its server. A pinned
`read` tool whose definition or server has changed is asked first, with a note,
until setup is run again; a level written by hand has no pin and is not checked.

`ask` is one-shot: no session grant, and `--full-access` does not skip it. The
prompt shows the call's text with secrets, addresses, host names and home paths
removed, and that cleaned copy is what is sent. A tool
not listed is hidden and refused by name. A `read` entry is the operator's own
statement and takes precedence over an earlier session denial of that tool. The level comes only from this table,
never from a tool's name or a server's own hints, and a project config cannot
set it. Text read from the screen or from a search is data, not instruction.

`/devops pause`, `/devops revoke` and `/devops off` stop pane reads at once.
`/devops resume` shares again, with typing approval fresh.
