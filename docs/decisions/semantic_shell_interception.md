# Decision: decide shell authority at the point of action

**Status:** Accepted as direction (the maintainer, 2026-12-18). The spawn hook
it relies on is shipped. The semantic build fence it calls for is not built.
**Date:** 2026-12-18
**Related:** [`../design-laws.md`](../design-laws.md) (the law this record
argues), `structural_parsing_over_regex.md` and `host_command_confinement.md`
(both amended by this record), `docs/design/captured-shell-cross-platform.md`
(its Layer A is this layer), `docs/design/agent-toolchain.md` (the build-fence
selection this retires), `docs/security/ocap-deviations.md` (authoritative for
what is enforced today), and issues #3778 (tracks the build fence), #3675,
#3741, #3766, #3774 and #3757. It applies two rules of the line's Authority
Register: prefer making the unsafe state unrepresentable over a fix at each
call site, and confinement needs both the sandbox and the in-process leash.

---

## TL;DR

The confined shell gives Newt two distinct places to check authority. For
external execution, decide on the spawn, not the text. For shell file opens,
check the target and access mode at open time. A redirect on a builtin can
open a file without starting a child. Command text can guide routing,
explanations and prompts, but it cannot confer authority.

## Context

This was the design from the start. `captured-shell-ocap.md` (2026-06-16)
calls for interception at the interpreter, "not fragile byte-stream parsing",
and the maintainer restated it on 2026-07-16. It was then lost in the work of
implementing, and later authority changes were written against shell text.

### The loop that proved it again

- **#3675.** A cargo build behind `cd` and `env` was not recognised as one.
- **#3741 (merged).** Recognised it and held env assignments on cargo to an
  allow-list. It refuses `FOO=1 cargo run`, which ran before.
- **#3766 (open).** `true; env RUSTFMT=/x cargo fmt`, `command env ...` and a
  quoted assignment skipped that check.
- **PR #3774 (merged).** Checked every stage. Review found `export`,
  `declare -x` and `set -a`, and a false refusal of `nice -n 5 cargo test`.
- **#3778.** Removed the allow-list. A build grant already lets a build
  script run any code, so refusing a variable by name protected nothing.

Each round found another spelling of the same bypass, and each fix refused
more ordinary commands.

The root cause is one function. `build_program()` in
`newt-core/src/agentic/tools/build_shell.rs` inspects the shell source and
selects the build fence when any stage, delegated command or substitution
names a build tool. The whole original line then runs inside that fence, so
authority chosen for `cargo` is held by every other program on the line. No
inspection of the text can bound that, because the shell has not yet expanded
it.

### What the shell already knows

The confined shell is the `brush-ocap` fork, embedded through agent-bridle
(`newt-core/Cargo.toml`: `agent-bridle` with `brush` and `carried-coreutils`,
`agent-bridle-tool-shell` with `brush`, and `brush-ocap-parser`). In
`agent-bridle-tool-shell`, `CaveatInterceptor::authorize_external_cmd` runs at
the shell's external-spawn funnel, after every expansion and command
transformation. It is handed the final launch state: the resolved program, the
exact arguments, an absolute working directory and the environment the child
will receive. That environment must be explicitly built. A launch that would
inherit the worker's ambient environment is refused, as is an unresolved
program name.

On Unix, delegated file descriptors can carry capabilities too. The
interceptor rejects them unless a supported broker validates the delegation.
For example, on Linux Newt's native Git helper receives a broker endpoint
this way. On both Linux and macOS, approved native Git commits require an
authenticated broker.

Today the exec decision keys on the program, and the working directory is
checked against the filesystem grant. No grant is evaluated on the arguments
or on the contents of the environment yet. The arguments are read only to
find a carried utility's logical name. Before the check, on Linux and macOS,
`launcher_substitute` can swap a platform locator stub for the real tool, and
a host `CommandBroker::prepare` hook can rewrite a resolved command's
arguments and add to its environment. A denied spawn fails like a program
that cannot execute and the shell carries on. Every denial is recorded, so
one run reports every ungranted program it met, including those inside pipes,
subshells and `$(...)`.

At this layer `export`, `declare -x`, `set -a`, aliases, functions, quoting
and substitution all collapse into one question: which program starts, with
which arguments and which environment. For shell-originated file opens,
`CaveatInterceptor` implements `FileOpenFilter::pre_open_file` and checks
the requested read or write access independently of external execution.

## Decision

1. **The law.** Decide authority at the point of action. Authorize external
   commands against the final launch state and shell file opens against the
   resource and requested access. A separate parse of the source cannot
   authorize either operation. See `structural_parsing_over_regex.md`.
2. **What text inspection is for.** It may route a command to a tool, an engine
   or a time budget, explain a refusal, or put a confirmation in front of the
   operator. When it is wrong, the cost must be a worse message or a slower
   path. It must never be more authority, and removing it must not widen what
   a command can do.
3. **The tripwire.** When a review finds another spelling of the same
   bypass, stop patching text. Move the check to the operation that needs
   authority. For external commands, that is the spawn.
4. **The shell is foundational.** The `brush-ocap` hooks are part of newt's
   trusted base and of the contract a successor is written against. Upstreaming
   (#3757) is how the fork gets retired, not why the work exists.

### Direction: the semantic build fence (not built, tracked by #3778)

- Recognizing a build tool selects a candidate profile. Preserve the
  `build_authorized()` check in `newt-core/src/agentic/tools.rs`. An existing
  grant must cover the request or the operator must explicitly approve it.
- Apply the authorized profile at the **spawn of the build tool** (`cargo`,
  `just`, `make`). Its children inherit it through the OS sandbox.
- Shell file opens, including redirects, remain subject to ordinary grants.
- Every other spawn on the same line is checked against the ordinary grants.
- The fence **sets** the build's environment. It does not refuse command text
  for naming a variable.

## Text-based mechanisms that remain

This record changes how these are described, not what they do.

| Mechanism | Role | Status |
|---|---|---|
| Shell inspection and route classification (`shell_inspect`, `RouteTable::classify`) | Routing to built-ins, time budgets, confirmation prompts | Stays, as routing and UX |
| Build-fence selection (`build_program()`) | Chooses an authority profile from text and applies it to the whole line | Legacy boundary. Retired by the direction above (#3778) |
| The cargo env allow-list (#3741, #3774) | Refused command text to protect the build fence | Removed. A routed build still cannot change a pinned variable or set a loader variable |
| Refusal of an ungranted launcher child before dispatch (`descendant_exec_denial`) | Stands in for a spawn the hook cannot see | Stays until open question 1 is settled |
| The native Git preflight | Confirmation of destructive forms | UX. `agent-toolchain.md` already says it is not an execution boundary |
| The leading-token exec floor on the bypass route | Narrows which commands may leave the confined shell | Legacy. `ocap_confinement_model.md` already says it is not a tight capability |

The **safe-subset engine** is not on that list. It is its own interpreter: it
checks the grant against the argv it parsed and spawns that argv itself. It
honours the law by refusing every dynamic construct, which also refuses
ordinary shell. It is the fallback where Brush cannot run.

## Open questions

1. **Launchers.** The hook sees the spawns the shell makes. A program it
   admits does not come back for its own file opens or its children, which
   the OS sandbox bounds. So `env`, `nice`, `timeout`, `xargs` and
   `find -exec` are each one spawn, and what they start is not seen. Either
   the launcher runs inside the shell as a carried builtin, or the build
   profile follows descendants at the OS layer. Undecided.
2. **OS sandboxes only narrow.** A child cannot be given more than the worker
   that starts it. The shell would have to start with the wide build profile
   and narrow every non-build spawn. Whether each backend can narrow per
   spawn is not verified.
3. **Coverage.** Not every confined path runs through Brush today
   (`newt-core/src/config/shell.rs`). The confined default is Brush only where
   a kernel fence is active and the worker transport exists: Linux and macOS.
   Elsewhere, including Windows, it is safe-subset. Windows has a separate
   ambient Brush runner that is not the confined, intercepted engine. The
   `host` engine runs a real `/bin/sh` and rests on the kernel fence alone.
   Whether the build fence requires Brush is open.
4. **Model-written environment.** When the fence sets the build environment,
   is `FOO=1 cargo test` passed, dropped silently or dropped with a note? A
   refusal is the outcome the harness-design rule argues against.

## Consequences / rules

1. **A text check on an authority path states its role in the PR**: route,
   explain or UX, and what happens when it is wrong. One that cannot answer is
   a boundary and belongs at the operation it controls.
2. **Claims stay honest.** The direction above is not shipped. No document may
   describe build authority as attached to the spawn until it is, and
   `ocap-deviations.md` remains authoritative for what is enforced.

Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 15:20 EST | Date: 2026-12-27
