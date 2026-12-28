# Decision: decide shell authority at the point of action

**Status:** Accepted on 2026-12-18. Implemented for compound builds in the
confined Brush worker on Linux and macOS (#3778).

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
- **#3766.** `true; env RUSTFMT=/x cargo fmt`, `command env ...` and a
  quoted assignment skipped that check.
- **PR #3774 (merged).** Checked every stage. Review found `export`,
  `declare -x` and `set -a`, and a false refusal of `nice -n 5 cargo test`.
- **#3778.** Removed the allow-list. A build grant already lets a build
  script run any code, so refusing a variable by name protected nothing.

Each round found another spelling of the same bypass, and each fix refused
more ordinary commands.

The original `build_program()` in `newt-core/src/agentic/tools/build_shell.rs`
identified a possible build from the shell source. Newt then ran the whole
line with the build's permissions. The parser could identify a reason to ask
for permission, but only the interpreter knew which programs would start.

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

The worker checks the resolved executable and working directory. It also
uses the final arguments to identify supported launchers and to decide
whether Git needs the commit broker (#3784). On Linux and macOS the host
can resolve a platform launcher and prepare a brokered command before the
final checks. A refusal at launch can happen after earlier stages ran.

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

### How the worker applies a build grant

1. Newt uses `build_program()` to route possible builds to
   `build_authorized()`. A covering grant or operator approval is required
   before the worker starts. A refusal here stops the whole command.
2. The worker starts with the approved build limits. Brush checks each shell
   file open against the ordinary grant, including redirects on builtins.
3. At launch the worker matches the resolved program against the configured
   `cargo`, `just` and `make` paths. The selected build and its descendants
   inherit the approved sandbox. The worker restores pinned settings such
   as `PATH` and Cargo's offline mode. It removes reserved variables that
   the host left unset and preserves unrelated variables.
4. Every other program needs ordinary execution permission. On Linux the
   worker can further restrict the child's filesystem access. On macOS an
   ordinary child can inherit an identical Seatbelt profile. If it needs a
   narrower profile the worker refuses that launch.

### Limits

- Brush sees programs it starts. The OS sandbox bounds their descendants.
  The worker recognizes direct build tools and specific forms of `nice`,
  `nice -n` and `timeout` with a resolved build tool. Other external
  launchers receive ordinary permissions. They cannot request Build access
  for an unseen child.
- Compound builds require the confined Brush worker, even if the ordinary
  shell uses another engine. On platforms without that worker, including
  Windows, use `build_exec` for a single build command. The safe-subset
  interpreter continues to check and execute its own parsed arguments.
- Shell inspection still guides routing, prompts, time budgets and advice.
  The native Git preflight asks for confirmation of destructive forms.
  The commit broker and the worker enforce the commit decision at launch.
- The leading-token check on the bypass route still limits which commands
  may leave the confined shell. It cannot bound descendants.

## Consequences / rules

1. **A text check on an authority path states its role in the PR**: route,
   explain or UX, and what happens when it is wrong. One that cannot answer is
   a boundary and belongs at the operation it controls.
2. **Document the limits.** Keep `ocap-deviations.md` authoritative for
   enforcement claims. Distinguish what the interpreter checks from what
   the OS enforces for child processes.

Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 19:44 EST | Date: 2026-12-27
