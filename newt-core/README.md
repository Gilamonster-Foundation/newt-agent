# newt-core

Newt-Agent core types and errors.

The tier router is the `newt-router` crate. It is the NeMoCode inheritance: it
classifies an incoming turn into a `Tier` (FAST / STANDARD / COMPLEX / REVIEW)
and the configured backends are asked which can serve that tier. `newt-core`
itself carries the shared configuration
model (`~/.newt/config.toml`; a project `.newt/config.toml` cannot set
inference endpoints, credentials or other control-plane keys; the MCP servers
it declares are kept but marked untrusted, which does not let them connect),
session and memory types and metrics used across the workspace. The capability
caveat extensions moved to `newt-policy` (#3160). MCP server configuration is
the `newt-mcp-config` crate. Terminal capabilities, widths and frames are in
`newt-tty`, and the pure OCAP verification and disclosure types are in
`newt-ocap`.

The `confine` feature enables the confinement backend and is on by default.
Consumers disabling defaults must request `features = ["confine"]` to retain it.
See the [feature decision](../docs/decisions/confine_feature.md) for behavior and scope.

Turn metrics distinguish an answer from a question awaiting the operator and
from incomplete narration. `TurnEndReason::AwaitingOperator` serializes as
`awaiting_operator`; both narration exits report incomplete work. These are
control outcomes, not evidence that a claimed external action succeeded.

The no-progress brake is configured in `[initiative.no_progress]`. `steer_after`
(default 8) and `stop_after` (12) count rounds without fresh evidence, an observed
workspace change, or a newly verified check. `evidence_only_stop_after` (48)
also stops `act` turns after that many consecutive rounds without a workspace
change or newly verified check, even if reads keep returning fresh bytes.
Research, explain, and plan turns are exempt from this additional ceiling.
Each threshold accepts `0` to disable it. Operator steering restarts both
counters; context summarization does not. A stop ends the turn as `no_progress`
with a harness-written notice and leaves existing workspace changes in place.

Pending-action and plan-update matching score paraphrases against the whole
reply. A configured example gets a boost only if its opening phrase appears.
This reduces false narration warnings from shared nouns in completed reports.

Newt also checks for a short cycle of repeated promises to call a built-in
tool. It can stop a Chat Completions stream early and retry within the
existing recovery budget. The saved transcript remains available on resume.
The broader [generation repetition limit](../docs/design/context-window-admission.md#generation-bounds-2782)
is opt-in.

Saved plans and workflow reminders guide execution; newer operator instructions
can correct the plan or request a stop or report-only response. Recovery guidance
allows an exact permission request when the operator has not declined it and a
grant is available, or an alternative within existing authority. An unresolved
blocker remains incomplete work. These reminders neither grant permissions nor
replace the tool gates or cancellation and round-budget limits. Recurring plan
reminders show progress and step indexes as agent-maintained, advisory state.
Step descriptions remain in the source plan rather than being repeated as host
claims about tool availability or operator decisions.

To customize publication advice for the parent agent, put the reminder in
`guidance/publication.md` under `$NEWT_CONFIG_DIR` (default `~/.newt`).
Remove the file to restore the built-in advice. Blank or unreadable files
also use the default. Members keep their assigned brief. This setting
changes reminder text and grants no permission to publish.

Recovered capability claims are historical context, not current observations.
Explicit claims of freshly completed toolchain probes or CI attempts receive one
bounded correction when this turn has no returned execution attempt. The correction
uses current tool schemas and preserves permission gates; an unsupported final
claim carries a visible harness evidence notice. Failed and denied attempts
count as attempts, but do not prove availability or the claimed command result.
This narrow check covers the observed probe wording, not arbitrary prose.
When no tool ran, Newt also checks reports opening with “All edits applied.”
and listing project paths, or “Commit created and verified.” If the report
persists after one correction, Newt keeps it and shows the empty tool history.
Where available, the commit check also reports HEAD movement and pending changes.
Receipt-shaped lifecycle denials also require an observed execution or permission
request. Lifecycle discovery and unavailable-run results advertise the explicit
offline build action. Host-present shell absence guidance distinguishes this
project-validation route from per-binary direct execution grants, which do not
grant compiler descendants or their filesystem access. This guidance never
retries or grants authority itself.

Smart Harness also retains native execution outcomes in Agent Frame's existing
verified occurrence journal, before display and independently of optional turn
telemetry. Classification and recovery nudges receive bounded current-turn
facts derived from that journal, with references to the actual occurrences and
returns. Model-authored plans and summaries cannot establish these outcomes.
An absent historical record remains unknown; only an explicitly accounted turn
can establish zero calls. A recorded denial does not itself identify an operator
decision, and a direct executable denial does not establish a confined Build
denial. This evidence supplies context without changing authority or guaranteeing
that the model chooses an available action.

Navigation selections also accept a complete bare or `json` Markdown fence
around the CID array. The raw auxiliary reply stays recorded; unknown CIDs,
missing protected inputs, split tool exchanges, and over-budget selections
remain refused. Prose and incomplete fences are not repaired, and classifier
verdicts retain their strict JSON-string protocol.

When a navigation selection includes a tool call, the host adds the generated
result that frames it, so the model does not have to name harness-generated
entries. A selection that omits the call itself is still refused, and the
completed selection is validated against the byte budget like any other. The
catalog prices that in: a card's `bytes` include the generated results its
exchange brings, `max_bytes` is what is left after pinned entries and the
re-read pointer, and an exchange is offered whole or not at all, so a selection
that adds up is not refused for size or for a missing half.

A successful built-in permission grant releases cached capability failures and
typed failed native shell/lifecycle executions so the original operation can be
checked again. A native execution receipt permits re-evaluation; it does not
prove that permissions caused the failure. Refused or unavailable permission
requests leave the cache unchanged. Untyped native error text and ordinary
failures from other tools remain cached; every retry still passes through the
normal tool gate, and executed-failure history is retained.

For compiler/test subprocesses that cannot run under a literal executable grant,
call `lifecycle` with `{"phase":"test","action":"build"}` (or `check`, `lint`,
`format`). This requests explicit, once-only confined build authority. The
resolved command and calibrated read roots are shown before approval. Build
scripts and tests inherit workspace-only writes and denied network access;
Cargo uses installed toolchains, cached dependencies and a workspace-local
`target`. The ordinary `run` action and raw shell grants remain unchanged.
Restricted preset/delegated ceilings and Smart Harness frame isolation still
apply. Dependencies must already be cached; this action does not authorize
network installation or shared-cache writes. Network denial includes loopback:
tests that start localhost servers need a separately authorized execution
policy. This action does not promise that a project's entire test suite can
run offline.

Confined builds also accept operator-signed directory roots from
`<user-config-dir>/ocap/toolchains.toml`. Each root provides a `bin/` directory
and an optional `expected_tree` using the exact CID from `newt caps digest`.
The host verifies the whole ordered policy with the existing operator identity,
checks ownership and every model write grant, and admits the roots before either
argv or Brush builds enter confinement. They add read/execute access and ordered
PATH entries, with no additional writes or ordinary-shell authority. Host reports
identify verified pins or unpinned roots. Missing policy means no extra roots;
invalid policy or changed policy bytes refuse builds. Restart after operator
policy changes. Linux retains held root descriptors; macOS reports its path-only
binding. Platforms without ownership/confinement checks refuse configured roots.
`newt doctor --sign-toolchains` reviews exact ordered roots and optional pins,
requires explicit operator-terminal approval with an existing identity, and saves
a private backup before atomic replacement. It never signs at startup or through
a model tool. Changed policy, key, or pinned tree during review refuses signing.
`toolchains::launch` answers which of a repository's build programs lie outside
the roots a build may read. `toolchains::with_root` composes the unsigned policy
a guided admission proposes, and `toolchains::review_proposal` runs the same
admission checks on it before it is on disk.
Embedders call `toolchains::initialize` once at host startup
and prepare build requests with `ExecRequest::with_operator_toolchains`, passing
the complete session write scope.

Confined shell and lifecycle calls refresh standing session and verified durable
grants before starting a child, so a grant applies to the next call in the same
turn. Refresh starts from the caller's baseline before adding standing grants
and retains preset, delegation, denial, and private-frame boundaries;
it never consumes or publishes pending allow-once grants.

For native filesystem access, `run_command` accepts optional `fs_read` and
`fs_write` arrays of absolute paths. These request additions for that invocation
and can consume matching pending allow-once approvals from `request_permissions`.
Unrelated calls leave those approvals pending. All paths are validated before
approval; call-local authority survives later executable or network approval,
while incomplete returned authority prevents the child from starting. Existing
directory containment, caller bounds, and permission ceilings still apply.
An invocation can consume approvals even if a later approval is refused; it
never publishes them for later calls. Native stderr does not infer authority.

Verification uses the existing bounded workspace snapshot to avoid requiring
unrelated code suites for an unchanged workspace, such as a permission-only
turn or a report written elsewhere. Explicitly named checks and attempted
checks remain eligible, including failed and denied runs. A changed or unknown
workspace remains conservative. Isolated `.worktrees` are excluded; workspace
documents and Newt instructions still affect verification state.

File-tool schemas accept absolute or workspace-relative paths within granted
access and tell the model to preserve supplied absolute paths. Final path checks
distinguish missing workspace files from unverified external references. The
checker retains its lexical boundary and existing symlink behavior; it does not
inspect lexically external paths or establish completion of external edits.

Shell and lifecycle child environments include the parent's `TZ` by default,
alongside `HOME` and `USER`. The value passes through unchanged: absent stays
absent, and explicit empty stays empty. A custom `[shell] env_passthrough` list
can omit `TZ`; unrelated environment variables remain excluded. The operating
system/runtime interprets the timezone, and a `TZ` file path grants no filesystem
access. Stdio MCP children use the same timezone default with per-server
environment overrides retaining precedence.
Under `--ambient` (or `--yolo`), a `run_command` on the host shell gets the
parent's full environment instead, minus newt's own secrets and switches.

It also hosts the shared agentic tool executor used by the TUI and headless
paths. Built-in file tools include `read_file`, `write_file`, `edit_file`,
`delete_file`, `list_dir`, and `find`, all mediated by the same caveat and
prompted-permission checks.

`tool_search` discovers tools by keyword and loads a hidden schema when queried
with its exact name. The schema appears on the next provider request; search
never executes the operation or grants permission. At the 128-function wire
limit, the shared exposure controller replaces the oldest optional schema,
preserving Kernel tools and queued activations. Evicted schemas stay searchable
and can be loaded again. Fuzzy, unknown, and already-loaded searches do not
change the tool list. Normal permission and context-budget checks still apply.

File mutation results use NewtUI's shared diff model and Markdown projection
for authorized UTF-8 changes observed around each operation. Verification runs
before an optional build check, so its failure does not erase the tool's diff.
Unavailable preimages and receipt limits are named explicitly without emitting
partial patches. Snapshots are capped at 1 MiB per version; small changes in
large files still get complete diffs within the budgets in Step 13.2. Durable
observations retain their disclosure and secret-redaction policies. The
session-only spill archive keeps its terminal sanitization and size limits; it
does not promise secret redaction. Retained text is not a byte-exact patch
export. See [Step 13.2](../docs/ROADMAP.md#step-132--observed-file-changes-in-tool-results).
Terminal displays visibly escape source controls and identify that projection;
the canonical returned result keeps the source bytes.

The [Rich decision dialog](../newt-tui/README.md#decisions-in-the-timeline)
uses `[tui].dialog_style` and `[tui].dialog_layout` to present the choices
the harness offers. The defaults are `menu` and `auto`. Both preferences
leave the offered scopes, shortcuts and decision IDs unchanged.

Rich displays receive a one-shot typed hint tied to the exact receipt in that
raw result. NewtUI supplies safe numbered source cells; the optional existing
Syntect parser supplies full-file syntax foregrounds without reinserting raw
source. The shared Markdown renderer uses the same parser. Unsupported glyphs
are visibly substituted, and the styled view is identified as unsuitable for
raw patch application. Text observations and spill retention keep their
existing limits and redaction behavior.

The offline pre-push worker can encounter tests that require a nested sandbox
or a local listening port. When the hook reports a matching permission error,
Newt stops before staging the push and explains the restriction. The operator
can verify the cause, review the commit and push from their own terminal with
the original hook enabled.

Harness-owned Git subprocesses share `git_hardening::hardened_git`, which
returns a fallible command builder with repository config gadgets disabled and
the child environment scrubbed. On macOS it resolves Git from PATH before
spawning, avoiding the fork/pre-exec path in parallel launches. Missing or
unusable PATH fails closed; it does not substitute another Git installation.

The native Git broker carries the interactive session's live permission
clock into its worker. Repository probes and hook configuration reads check
the original grant against that clock, including after a revocation.
When a command runs inside a nested checkout, a successful commit there
leaves the parent branch attached. A subdirectory of the same checkout
still uses the session's existing branch and worktree permissions.

## Stream component progress

Supply a `LiveOutput` sink in `ChatCtx.live_output` to see incremental
output. Other producers can call `LiveOutputSession::start` with the
same kind of sink and pass `session.relay()` to their callbacks. Use
`relay.write(LiveOutputStream::Stdout, bytes)` for progress. The foreground
navigation builder uses this path for indexing stages. A background build
keeps no terminal writer.

The session drops its frame on exit. Call `finish` to close it earlier.
The bounded queue may drop updates when rendering falls behind. A stalled
or panicking sink loses its generation so delayed callbacks cannot repaint
it. Keep each authoritative result separate. The renderer controls display
sanitization and retention. Terminal sinks register with the arbiter so a
permission prompt can suspend and restore the frame.

Pass `None` for completion-only output. Existing consumers should rename
`LiveToolOutput` to `LiveOutput`, `ToolOutputStream` to `LiveOutputStream`,
`ChatCtx.live_tool_output` to `ChatCtx.live_output` and `LiveHooks.tool_output`
to `LiveHooks.output`.

Part of [Newt-Agent](https://github.com/Gilamonster-Foundation/newt-agent), a
free, friendly, local agentic coder.

## License

Apache-2.0






## Command time budgets

`run_command` has a 60-second wall-clock budget. Set
`NEWT_RUN_COMMAND_TIMEOUT_SECS` before session setup to change its default.
The session captures that value once for both the tool description and execution.
Embedders can supply `RunCommandBudget` through `TurnDriverConfig` or `ChatCtx`
without mutating the process environment. Pass `timeout_secs` for one call; both are capped at 300 seconds. Invalid or zero defaults fall
back to 60 seconds, and a zero per-call value uses the configured default.
On expiry the executor terminates the command group and returns an explicit
`TimedOut` result naming the applied budget, with bounded partial output.
Commands that leave the owned process group are outside that group-kill mechanism.
An escaped descendant holding an output pipe can also delay reader completion
and return after timeout (agent-bridle#420); Windows cleanup currently covers
the direct child, without a proven process-tree guarantee.
SafeSubset stages share one invocation deadline; expiry stops later stages and
joins the script owner after terminating/reaping active groups.

Prepared shell commands containing classified build work (for example,
`cargo check --workspace && echo checked`) retain the 30-minute build budget.
Version/help probes do not extend a following search. A positive per-call
override still narrows a build shell to the requested, capped budget.
When Newt routes a command such as `cargo test 2>&1 | tail -20` to the
confined build tool, it applies `timeout_secs` and trims the captured
output itself. A shorter positive `timeout N` wrapper still takes precedence.
Direct `build_exec` and `lifecycle` calls with `action=build` retain their own
budgets. Permission and confinement checks are independent of time-budget selection.

The pure shell inspector projects one literal `timeout` wrapper using a
[bounded GNU coreutils 9.4 grammar](https://github.com/Gilamonster-Foundation/agent-bridle/blob/main/agent-bridle-tool-shell/README.md):
recognized options precede a finite, nonnegative duration and a static child
program. `--` is supported before the duration; a child program beginning with
`-` is refused even when quoted or escaped. Unsupported `-f`/`-p` options and
runtime-dependent child program words are refused. Failed inspection selects no build
projection and grants no commit-broker authority; ordinary confined execution
still owns admission, and lexical refusal guards remain conservative tripwires.

Without `--foreground`, GNU `timeout` gives its command a separate process group,
so it can outlive Newt's own timeout or cancellation. The inspector reports this
caveat. Projecting a descendant says nothing about its lifetime and does not
make its native execution independently intercepted or brokered.

## Running a script in a confined session

On Linux and macOS, the Brush worker handles `bash script.sh` and
`bash -c 'commands'` with the session's file and command grants. Arguments
and redirects carry through. An explicit path such as `/bin/bash` requests
an external executable. Windows keeps the restricted shell for confined
commands. Run the [standalone interpreter](../crates/newt-carried-tools/README.md)
only for work you intend to run with your own account's permissions.

## Running Newt during worktree cleanup

Brush starts each shell worker from the running Newt executable. If you
run a local build from a checkout, Newt checks direct `git worktree remove`
requests before showing the confirmation. It refuses removal of the checkout
containing that executable. Restart from a build outside the checkout before
removing it.

If another process moves or deletes the executable, the current conversation
can stay open and file tools can still work. Shell commands need a restart
from an available build. Additional permissions cannot restore the executable.

## Worktree adoption with ambient execution

Verified task-worktree creation protects the original checkout in confined
sessions. With OCAP explicitly disabled (`--disable-ocap`, and so `--yolo`,
which includes it), adoption does not arm that protection: the operator
receives a notice and existing permissions still apply. Full filesystem grants
alone do not disable protection when execution remains confined.

To lift an armed guard, the operator uses `/permissions worktree-lift`.
`request_permissions` rejects that reserved target; an executable grant cannot
perform the operator command.

Context composition is experimental and disabled by default, even when smart
harness is enabled. Opt in with `[smart_harness.adjudication]`
`composition_enabled = true`; `composition_max_bytes` (default 262144) bounds the
complete rendered request. The `propose_context` tool reads bounded catalog pages
when `changes` is absent, or queues include/park changes with catalog, expected
head and reasons. Primary and auxiliary proposals use the same host validator.
Queued is not accepted: current pins, complete tool exchanges and final request
bytes are rechecked before dispatch. `summarise` is refused. Cancellation,
unavailable sources or invalid selection never trigger a legacy-summary fallback.
`re_read` is unchanged. This mode makes no claim of measured model improvement.

Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 14:43 EST | Date: 2026-12-28
