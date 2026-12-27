# One hit test for a review window

The [component inventory](../../newt-tui/WIDGETS.md) tracks the Rich
surfaces. For #3810, the only duplicate pointer path left in command review
was the panel driver's top-row check. A press beside the title could resize
the review. The [NewtUI window](../../newt-tui/src/modal/window.rs) already
knows the title, close button, content and margins. Use its title capture
until release. When a window fills its reserved rows, dragging the title
changes that reservation. A shorter window can still move inside it.

## What changed

* Removed the extra press state and mouse handler from panel controls and
  deleted the eleven-line `modal_size` re-export. Callers import NewtUI's
  size policy directly. The change removes 70 lines and adds 37 across
  production Rust files before authorship footers. The sizing tests stay.
* The presenter still reserves and restores terminal rows. During the loan
  [the modal reader](../../newt-tui/src/interaction_view.rs) handles input.
  A real resize cancels pointer capture. No extra reader, raw-mode guard or
  approval path is involved. The host owns the prefix and permission policy.
* The locked dependency graph is unchanged. Compare sorted, unique
  `cargo tree --locked -p newt-agent -e normal --prefix none --format '{p} {f}'`
  output before and after, removing checkout paths. On Linux this gave 636
  package and feature combinations by default and 538 with
  `--no-default-features`. Only the former adds the NewtUI 0.2.1 editor and
  layout documents.

## What stays

Keep Stream for plain output, lean builds, pipes and limited terminals.
Keep the per-turn Rich driver for Windows and `NEWT_NO_COCKPIT=1`. The
standalone live spill feature still needs its scrollbar without Rich.
Docked keeps native history. [Framed](framed_terminal.md) remains an
opt-in experiment.

See [presentation settings](../../newt-tui/README.md#choose-a-terminal-presentation)
for overrides. To recover from a bad layout at startup, unset
`NEWT_TUI_LAYOUT` and restart. During a session **Ctrl+Space** then **l**
keeps the last valid layout if reload fails. Use `--plain` to return to Stream.

Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:27 EST | Date: 2026-12-27
