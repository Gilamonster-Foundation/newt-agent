# newt-agent CLI

The `newt-agent` crate provides the `newt` command and CLI entry points for the
local coding agent. The [workspace README](../README.md) covers installation,
configuration, and interactive use.

Use `--backend-model <model>` to select a model for this launch, including
when you resume a conversation. This choice takes precedence over the saved
model in `settings.toml` and leaves the saved setting intact.

`newt headless` asks the server for the model's context window and applies a
configured `num_ctx`. Pass `--context-window <tokens>` to set the window yourself.

`newt headless --grants <file>` narrows what one run may read, write, execute and
reach. Add `--require-fence` to stop the run where the system cannot hold child
programs to the write grants. The [flock guide](../docs/guide/flock.md) shows the
file format.

`newt doctor` reports how many tokens the system prompt and tool schemas need
before any task text. When the configured `num_ctx` is too small for them, it names
the smallest window that fits and exits with an error.

Release binaries include `/dock server` and `/dock client`. A Cargo build leaves
them out to keep the default dependency graph small. Add `--features mesh` to
include them.

The [portable command pack](../crates/newt-carried-tools/README.md) includes
`tools/brush` (`tools/brush.exe` on Windows). Run it with `-c 'commands'` or a
script path. It uses your account's permissions and looks for bundled tools
first. A Cargo build calls the interpreter `newt-ambient-brush` until you stage
the pack.

With Smart Harness enabled, `newt --resume <conversation> --adopt-frame`
explicitly admits that selected saved conversation into Frame. The saved
history is verified and retained as quoted historical context; old tool claims
do not become new execution receipts. Later resumes follow the admitted Frame
without importing again. The option requires an explicit interactive resume,
does not authorize other tabs, and leaves backend selection and permission
gates unchanged.

`newt mcp import` names each rejected server, respects the config locks it
already holds, and reports each adopted server's readiness the same way as
`newt doctor`, `newt auth` and `/mcp`.

`newt mcp import --merge --grant-net` skips existing servers without creating
an empty authoritative config or granting their imported hosts. Adopted
servers and exact host grants share the existing atomic config transaction.
Import preserves existing settings, comments, and a symlinked config target;
the TOML editor may insert new tables before a trailing comment.

The serial `mcp_cli` real-resource tests ground the parser, config-edit, and
permission fixtures. They run in the scheduled, dispatched, and called
`mcp-import-real` workflow. The composed recovery test explicitly approves one
exact remote tool while retaining the baseline execution caveats.

`newt doctor --sign-toolchains` signs the user directory's `ocap/toolchains.toml`
with the existing operator identity after showing the ordered roots, PATH entries,
optional content pins, policy identity, and key fingerprint. It requires explicit
terminal approval, saves an owner-only backup including comments, and refuses
concurrent policy/key changes or failed root admission. It never creates a key,
auto-signs, or exposes a model tool. Restart sessions after changing policy.
The explicit serial acceptance harness uses only disposable keys:
`cargo test -p newt-agent --test toolchain_signing -- --sign-toolchains-3327`.

`newt toolchain check` lists the programs this repository's build launches that
the confined build lane cannot launch. `newt toolchain admit [program|dir]` is
the guided form of the steps above (with no name it takes each such program in
turn, one review and one signature each): it copies the toolchain into a curated
directory (default `~/.local/share/newt/toolchains`, or `--into <DIR>`) as
regular files and directories with no group or other write bits, turning a link
to an executable into a small wrapper script; computes the tree id; proposes
the policy with the new root pinned, after the approved roots or in
`--replace <root>`'s place; and runs the same review and signing step. It
requires a terminal and an existing operator key, has no unattended flag, and
removes the curated copy when the policy is not signed. A changed toolchain is
a new directory with a new tree id, a new review and a new signature.

License: see [LICENSE](../LICENSE).

Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 14:43 EST | Date: 2026-12-28
