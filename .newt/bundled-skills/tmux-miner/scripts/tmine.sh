#!/usr/bin/env bash
# tmine.sh — read-only tmux session miner (local or remote via SSH)
#
# Usage: [HOST=user@host] [SESSION=name] [WINDOW=num|name] [LINES=N] bash tmine.sh <cmd>
#
# Commands:
#   ls           — list all tmux sessions
#   windows      — list windows in SESSION
#   capture      — capture WINDOW from SESSION (default: active window)
#   capture-all  — capture all windows in SESSION, with headers
#
# This script is deliberately read-only. It contains no send-keys, kill-window,
# kill-server, new-session, or any other mutating tmux command.

set -euo pipefail

CMD="${1:-ls}"
HOST="${HOST:-}"
SESSION="${SESSION:-}"
WINDOW="${WINDOW:-}"
LINES="${LINES:-500}"

# ── helpers ──────────────────────────────────────────────────────────────────

# Run a tmux command — locally or via SSH, transparently.
_tmux() {
    if [[ -n "$HOST" ]]; then
        ssh "$HOST" "tmux $*"
    else
        tmux "$@"
    fi
}

# Strip ANSI escape sequences from stdin.
_strip() {
    sed 's/\x1b\[[0-9;]*[mGKHFJsuABCDnhlp]//g; s/\x1b[()][AB012]//g; s/\r//g'
}

# Capture a single pane, stripped.
_capture_window() {
    local sess="$1" win="$2" lines="$3"
    _tmux capture-pane -p -S "-${lines}" -t "${sess}:${win}" 2>/dev/null | _strip
}

# Write a divider header for capture-all output.
_header() {
    local win="$1" name="$2"
    printf '\n===WIN%s: %s===\n' "$win" "$name"
}

# ── state file ───────────────────────────────────────────────────────────────

_state_file() {
    local safe_host
    safe_host=$(printf '%s' "${HOST:-local}" | tr -cs 'a-zA-Z0-9_.-' '_')
    printf '/tmp/tmine-%s-%s.env' "${SESSION:-nosession}" "$safe_host"
}

_save_state() {
    local f; f=$(_state_file)
    printf 'SESSION=%s\nHOST=%s\n' "${SESSION:-}" "${HOST:-}" > "$f"
}

_load_state() {
    local f; f=$(_state_file)
    [[ -f "$f" ]] && source "$f" || true
}

# ── commands ─────────────────────────────────────────────────────────────────

cmd_ls() {
    _tmux ls 2>/dev/null || { echo "(no tmux server found)"; exit 0; }
}

cmd_windows() {
    [[ -n "$SESSION" ]] || { echo "SESSION is required for 'windows'"; exit 1; }
    _tmux list-windows -t "$SESSION" \
        -F '#{window_index}: #{window_name}  [#{window_width}x#{window_height}] #{?window_active,(active),}' \
        2>/dev/null || { echo "Session '${SESSION}' not found or no tmux server."; exit 1; }
    _save_state
}

cmd_capture() {
    [[ -n "$SESSION" ]] || { echo "SESSION is required for 'capture'"; exit 1; }
    local win="${WINDOW:-}"
    if [[ -z "$win" ]]; then
        # Default to the active window
        win=$(_tmux display-message -p -t "$SESSION" '#{window_index}' 2>/dev/null) || {
            echo "Cannot determine active window for session '${SESSION}'"; exit 1; }
    fi
    local name
    name=$(_tmux display-message -p -t "${SESSION}:${win}" '#{window_name}' 2>/dev/null || echo "$win")
    _header "$win" "$name"
    _capture_window "$SESSION" "$win" "$LINES"
    printf '===END WIN%s===\n' "$win"
    _save_state
}

cmd_capture_all() {
    [[ -n "$SESSION" ]] || { echo "SESSION is required for 'capture-all'"; exit 1; }

    # Get window list: "index name" per line
    local windows
    windows=$(_tmux list-windows -t "$SESSION" -F '#{window_index} #{window_name}' 2>/dev/null) || {
        echo "Session '${SESSION}' not found or no tmux server."; exit 1; }

    while IFS=' ' read -r idx name; do
        _header "$idx" "$name"
        _capture_window "$SESSION" "$idx" "$LINES"
        printf '===END WIN%s===\n' "$idx"
    done <<< "$windows"

    _save_state
}

# ── dispatch ─────────────────────────────────────────────────────────────────

case "$CMD" in
    ls)           cmd_ls ;;
    windows)      cmd_windows ;;
    capture)      cmd_capture ;;
    capture-all)  cmd_capture_all ;;
    *)
        echo "Unknown command: $CMD"
        echo "Valid commands: ls, windows, capture, capture-all"
        exit 1
        ;;
esac
