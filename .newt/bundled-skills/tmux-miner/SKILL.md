---
name: tmux-miner
description: Read and mine content from an existing tmux session — local or remote via SSH — without disturbing it. Captures scrollback from all windows or a specific window, lists sessions, or queries window names. Pure read-only; never sends keys, never kills anything.
when_to_use: When you need to extract state, logs, or command history from a live tmux session you did not create — e.g. a long-running investigation session on a remote server, a shared ops session, or a session a human left running. Also when you want to enumerate what sessions and windows exist before deciding what to read. Complements tmux-drive (which drives a program you launched); this skill only reads.
version: 1.0.0
license: Apache-2.0
caveats:
  exec: { only: ["bash", "ssh", "tmux"] }
  fs_read: all
  net: { only: ["ssh"] }
  max_calls: unlimited
---

# Mine content from a live tmux session — read-only, local or remote

A running tmux session may hold hours of investigation output, rebuild logs,
process state, or command history that is not in any file. This skill lets you
read that content without touching the session — no send-keys, no kill, no
attach. The human's session is never disturbed.

## The helper — `scripts/tmine.sh`

All operations go through `tmine.sh`. It accepts an optional `HOST` env var for
remote sessions (SSH); without it, it targets the local tmux server.

```bash
TM=.newt/bundled-skills/tmux-miner/scripts/tmine.sh

# List all sessions (local or remote)
bash "$TM" ls

# List windows in a session
SESSION=myses bash "$TM" windows

# Capture one window (last N lines of scrollback; default 500)
SESSION=myses WINDOW=0 LINES=2000 bash "$TM" capture

# Capture all windows in a session
SESSION=myses LINES=1000 bash "$TM" capture-all

# Remote: prefix any command with HOST=user@host
HOST=user@remote-host SESSION=myses bash "$TM" windows
HOST=user@remote-host SESSION=myses LINES=2000 bash "$TM" capture-all
```

## State file

`tmine.sh` writes a state file at `/tmp/tmine-$SESSION.env` (or
`/tmp/tmine-$SESSION-$SAFEHOST.env` for remote sessions) after the first
`windows` or `capture-all` call. Subsequent calls in the same agent run can
omit `SESSION` if the file exists, but explicit `SESSION=` is safer across
tool calls because shell variables do not survive between calls.

## Key properties

- **Read-only by construction.** The script contains no `send-keys`,
  `kill-window`, `kill-server`, or `new-session`. It can only `ls`,
  `list-windows`, and `capture-pane`. There is nothing to undo.
- **Non-attaching.** `capture-pane -p` reads the rendered pane buffer
  without attaching to the session. The human sees no change.
- **SSH-transparent.** `HOST=user@host` wraps every tmux call in a single
  `ssh` invocation. No persistent connection is required; each call is
  stateless on the wire.
- **Scrollback-aware.** `-S -$LINES` pulls history beyond the visible
  screen, up to the server's `history-limit`. Default 500 lines; set
  `LINES=5000` for deep investigation sessions.
- **ANSI-stripped.** Output is piped through `sed` to remove escape
  sequences so the agent reads clean text.

## Worked example — mine all windows of a remote session

```bash
TM=.newt/bundled-skills/tmux-miner/scripts/tmine.sh

# See what sessions exist on the remote host
HOST=user@remote-host bash "$TM" ls

# See the windows in a named session
HOST=user@remote-host SESSION=myses bash "$TM" windows

# Capture all windows (2000 lines each) for analysis
HOST=user@remote-host SESSION=myses LINES=2000 bash "$TM" capture-all
```

## Worked example — read a specific window

```bash
TM=.newt/bundled-skills/tmux-miner/scripts/tmine.sh

# Read window 3, last 500 lines
HOST=user@remote-host SESSION=myses WINDOW=3 bash "$TM" capture
```

## Gotchas

- **`LINES` is scrollback lines, not terminal rows.** The server's
  `history-limit` caps what's available. If output is truncated, the
  session may have been created with a low limit; there's nothing to do.
- **ANSI stripping removes color but keeps content.** Progress bars and
  spinners may produce garbled lines when stripped; that's expected.
- **Remote SSH uses your local agent/key.** If the key isn't loaded or
  the host requires a password, the call fails. Run `ssh-add` or use
  `SSH_AUTH_SOCK` as needed.
- **Window numbers vs names.** `WINDOW=` accepts a number (0, 1, …) or a
  window name. Use `bash "$TM" windows` first to see both.
