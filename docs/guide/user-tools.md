# Read-only tools for one task

Give Newt a small data tool when a task needs the same calculation many
times. The operator can install a tool once, or let the shepherd ask a
reviewer to check a new Python function for one brief. Both options start
off.

| Launch setting | Tools offered to the shepherd |
| --- | --- |
| Unset | Built-in tools and the configured integrations |
| `NEWT_USER_TOOLS=installed` | Also the operator's installed tools |
| `NEWT_USER_TOOLS=reviewed` | Also `spawn_agent` for reviewed Python tools |

Set the variable in the environment that starts Newt. The session still
needs the corresponding read and interpreter grants. Use Linux on x86-64
or Arm64 with kernel confinement and a build with `confine`. Python tools
use the system Python 3 interpreter and its standard library. A missing
enforcement layer stops execution. Tools run with no inherited environment,
no writes, no network and no child processes.

## Install a Python function

Install the `newt-agent-py` Python package in the environment you use to
install tools. Save this example as a Python file and run it there. The
import name is `newt_agent`. Run only installation scripts you trust.

```python
from pathlib import Path
from newt_agent import newt_tool

@newt_tool(caveats={"fs_read": {"only": ["sample.txt"]}, "net": "none"})
def line_count(path: str) -> int:
    """Count the lines in the sample.

    Args:
        path: Sample to read.
    """
    with open(path, encoding="utf-8") as source:
        return sum(1 for _ in source)


line_count.write(Path.home() / ".newt" / "tools")
```

This writes `line_count/TOOL.md` and `line_count/run.py`, refusing to
replace an existing folder. If you set `NEWT_CONFIG_DIR`, install under
its `tools` directory instead. Keep the directory outside the workspace
and outside the session's write grants.

From a workspace containing `sample.txt`, start
`NEWT_USER_TOOLS=installed newt`. Ask Newt to use `user_line_count` on
the sample. A tool name gets a `user_` prefix on the wire. An operator
allow-list must include that name. The advertised `path` lists the
approved file and the host checks the same schema before each call.

## Write the declaration directly

A drop-in uses a directory named for the tool and one UTF-8 runner.
This equivalent `TOOL.md` uses YAML frontmatter.

```yaml
---
name: line_count
description: Count the lines in the sample.
parameters:
  type: object
  properties:
    path: {type: string, description: Sample to read.}
  required: [path]
caveats:
  exec: {only: [python3]}
  fs_read: {only: [sample.txt]}
  net: none
---
Count lines in the approved input.
```

Use `run.py`, or `run` with a Python 3 shebang. A runner reads one JSON
object from standard input and writes one JSON object to standard
output. Return `success` or `error`, with a nonempty list of text parts.

```json
{"status":"success","content":[{"text":"42"}]}
```

Use explicit read roots relative to the workspace. A grant of `.`
covers the entire workspace. Omission grants no reads. The tool must fit
the session's current authority in full. Keep each file and the JSON
response within 64 KiB. A call has a 15-second wall limit and a 5-second
CPU limit.

## Install a shell tool

An operator can also supply `run.sh`, or `run` with a `#!/bin/sh` shebang.
Use `exec: {only: [sh]}` in its declaration. The Newt CLI runs a limited
set of Brush built-ins in the same read-only sandbox. External commands
and startup files are unavailable.

For example, this runner checks for one compact JSON input. Declare
`value` as a required integer in `TOOL.md`.

```sh
IFS= read -r request
[ "$request" = '{"value":3}' ] || exit 1
printf '%s\n' '{"status":"success","content":[{"text":"received=3"}]}'
```

## Delegate to a specialist

Start `NEWT_USER_TOOLS=reviewed newt` in a workspace with `sample.txt`.
Ask Newt to write a decorated function named `sample_lines` in
`specialist.py` and delegate the count with `spawn_agent`. Pick a fresh
function name. Reviewed sessions also load installed tools, so reusing
`line_count` from the installation example would cause a name collision.

The shepherd writes one or more `@newt_tool` functions to a workspace
Python file. Leave out the `Path` import and `.write()` call from the
installation example. Newt reads the decorator and functions directly.
The shepherd can also supply a directory of Python files. Keep other
imports inside the function. Use
`str`, `int`, `float`, `bool`, `dict` and `list[T]` for parameters.

The shepherd supplies two arguments to `spawn_agent`.

```json
{"tools":"specialist.py","task":"Count the lines in sample.txt."}
```

Newt parses up to eight tools from up to eight files totaling 64 KiB.
The reviewer receives the proposed source and task and can only submit
a verdict. One completed, affirmative verdict releases that exact
snapshot to a fresh specialist. The specialist sees only its own tools
and task. It cannot spawn another member. Its reply returns to the
shepherd as untrusted data. No generated tool is installed or kept
active. The source files remain in the workspace for inspection.

A restricted tool list needs the tool that writes the file, `spawn_agent`
and each generated `user_` name. For this example,
`/settings tools write_file,spawn_agent,user_sample_lines` replaces
the list. Settings can save a name in advance. The tool still needs review
before it can run.

Sessions with a finite run allowance cannot delegate. A bounded call
grant also disables user tools so a new member cannot multiply the
available calls.

Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 18:40 EST | Date: 2026-12-27
