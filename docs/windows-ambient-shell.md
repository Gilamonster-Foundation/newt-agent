# Windows ambient commands

When OCAP is explicitly disabled and a command's authority checks admit the
ambient route, Windows uses a supervised `tools/newt-ambient-brush.exe` child
by default. The path is relative to the embedding host executable, whether
that host is the CLI, a server, or another core consumer. It never re-executes
the host or searches PATH for the runner. If the runner is absent, commands
use `cmd.exe /C`, guidance names cmd syntax, and the operator sees
"carried brush not installed; using cmd" once per process. With Brush, commands
use POSIX syntax: pipelines, `;`, `$?`, redirection and quoted paths. Prefer
forward slashes or single quotes for Windows paths containing backslashes.

To restore `cmd.exe /C`, pass `--windows-cmd` or configure:

```toml
[shell]
windows_cmd = true
```

The flag overrides configuration. This preference selects syntax only; it does
not disable OCAP, bypass a broker or lease, or widen an exec floor. Confined
routes retain their existing engines and authenticated transport.

The parent puts the host executable's adjacent `tools/` directory first on
the child PATH. Descendants inherit that path. The Windows ZIP and npm CLI
package include these utilities. For a Cargo build, follow the
[staging instructions](../crates/newt-carried-tools/README.md).
The child inherits the operator's environment except Newt's stripped control
and credential variables. It reads no interactive input. Output uses the usual
live drain and command result, including exit status and timeout reporting.

Before script delivery, the parent assigns the child to a Windows kill-on-close
job. Assignment failure refuses execution. Timeout, cancellation and dropping
the supervisor close that job and terminate descendants. This ordinary ambient
runner is separate from the authenticated confined worker. The job-object
tree teardown applies to Brush; cmd retains its existing immediate-child
supervision.

## Installing the runner

The Windows release ZIP carries two names for the same interpreter.
The supervised child `tools/newt-ambient-brush.exe` reads the parent's
complete JSON command through EOF. Use `tools/brush.exe` for direct commands
and files. It accepts ordinary input and adds the adjacent tools to its own
search path. Neither installer changes the system PATH.

```powershell
.\tools\brush.exe -c 'printf "%s\n" beta alpha | sort | head -1'
.\tools\brush.exe -- "my script.sh" "two words"
```

For a source build, stage both entry points in one call to
[`Install-CarriedTools.ps1`](../crates/newt-carried-tools/README.md#build-and-stage-on-windows)
with `-BrushPath`. The installer requires a fresh destination. The removed
`newt __ambient-brush` entry point remains unavailable.

Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 14:43 EST | Date: 2026-12-28
