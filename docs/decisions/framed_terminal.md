# Framed terminal history (experimental)

This decision supersedes [the plain scroller decision](plain_scroller_tui.md)
only for the opt-in Framed viewport in the Rich terminal. It addresses
[#3509](https://github.com/Gilamonster-Foundation/newt-agent/issues/3509)
and [#3807](https://github.com/Gilamonster-Foundation/newt-agent/issues/3807).

## Why the session needs a viewport

A tall approval can move part of a table into terminal scrollback. Closing
the approval cannot pull those rows back. Painting another copy into the
primary screen duplicates the table in terminal search. The existing
bounded history reader can already show the intact table, even while the
live screen shows a gap.

## Scrollback decision for v0.9.0

Keep Docked as the default on capable interactive terminals. The terminal
owns committed history, including output from foreground shell commands.
It provides native search, selection and copying. The Rich presenter keeps
a bounded window for actions such as opening an older folded prompt. Once
a row leaves that window, the terminal can still show the text.

Framed remains experimental. Operators can opt in when a fixed header and
a stable viewport across resizes matter more than searching the live
transcript in the terminal. Rich can offer that choice because the same
session already owns the draft, pending decisions and retained rows. This
exception applies to the Rich terminal alone. Stream, pipes and headless
clients keep line-oriented output.

With the built-in layout, use `/settings presentation docked` to return
to native scrollback. Add `--save` to keep the choice. In a custom layout,
use `pin: scroll` on the banner. For a single plain session, launch with
`NEWT_TUI_PRESENTATION=stream`.

## Framed viewport

Use the session's existing reader as the live body in Framed mode. The
presenter owns the header, history window and footer through one terminal
lease. Keyboard navigation works with mouse capture off. The same draft,
permissions, pending question and activity records survive changes in
presentation. A shorter pane can reduce the header without changing the
chosen size.

The built-in layout takes its pinning from `/settings presentation` and
its maximum header height from `/settings header`. Full uses eight lines,
compact uses three and one-line keeps only model and status. An explicit
layout still owns its banner placement. Saving a size never rewrites that
file. Existing installations keep the Docked default.

Keep the recent window bounded. Anchor a page to a retained occurrence
and its wrapped line. New output follows the end until the operator pages
back. Indicate when older rows have expired and let the operator return to
the live end. The saved conversation remains available through F8.

The presenter publishes a complete report and then its activity summary.
Within the recent window, keep the approved Markdown for whole documents
so the reader can reflow them at the current width less the scrollbar.
Expire that source as soon as the first row of a document leaves the
window. The reader never edits the primary terminal's saved rows. Streamed
output still belongs to the stream that wrote it.

The reader uses the alternate screen. Only committed output belongs in
native history. Return the primary terminal to foreground commands, which
may write sensitive output outside the session. Never capture or replay
those bytes. Restore terminal modes and the primary screen on exit.

A blocking window opens [inside the frame](#blocking-windows). Where it
cannot, and for an inline approval in Docked mode, redraw only the portion of
the terminal that the presenter can reconstruct from its retained rows.
Reserve that space in place and restore it when the approval closes.
When a dialog reaches older shell output, scroll to make room and leave
that output to the terminal.

## Blocking windows

A permission request, a question or a command window such as `/settings`
borrows the rows at the foot of the history. The header above it, and the
plan and the prompt below it, stay on screen. The working row does not: the
turn waits for the operator. A header of several lines folds to one while the
window needs its rows. F6 folds a request to one row and gives the others
back to the history.

The presenter waits in the window, so the frame around it is a still picture.
The footer's clock and the list of sub-agents move again when it closes.

A window that opens over the full-screen history view shows the newest output
above it. The view comes back where its reader left it. An excerpt unfolded in
place folds, and stays folded.

A window keeps its Docked placement during startup, and when the history has
fewer rows than the window asks for and fewer than the 12 a decision needs.
So does a request that arrives while the session does not hold the mouse.
Many terminals then send the wheel to the alternate screen as arrow keys, and
those would move the selection in a permission request. A command window the
operator opened has no such risk.

## Scope and fallback

Framed is experimental and requires an explicit choice. Docked keeps its
scrolling launch marker and native history. Stream, pipes and headless
clients retain line-oriented output. A layout change affects presentation
only. It does not restart the session, switch models or grant authority.

Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 23:16 EST | Date: 2026-12-26
