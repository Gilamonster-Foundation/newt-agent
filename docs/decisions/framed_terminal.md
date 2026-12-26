# Framed terminal history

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

## Decision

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

For an inline approval in either presentation, redraw only the portion of
the terminal that the presenter can reconstruct from its retained rows.
Reserve that space in place and restore it when the approval closes.
When a dialog reaches older shell output, scroll to make room and leave
that output to the terminal.

## Scope and fallback

Framed is experimental and requires an explicit choice. Docked keeps its
scrolling launch marker and native history. Stream, pipes and headless
clients retain line-oriented output. A layout change affects presentation
only. It does not restart the session, switch models or grant authority.
