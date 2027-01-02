# Interactive history in a Rich session

Proposed for the Unix Rich session with mouse reporting and live spills.
This narrows the primary-screen rule in [Plain scroller](plain_scroller_tui.md)
for an overflowing pinned transcript and for explicit review in Docked
mode. The broader renderer question in #3509 stays open.

## Problem

The terminal can move rows to scrollback before delivering a resize event.
Painting a scrollbar in an empty column of a transcript row can turn that
row into a full-width line. Reflow then archives the thumb and track, and
the host cannot erase them. Handing the wheel to the terminal also loses
clicks on prompt disclosures until the next key.

## Decision

Keep the primary screen as the log. Each finished row still goes to the
terminal once. With mouse reporting on, the initial ready prompt also
borrows the inspection screen until the first turn. A vertical resize
can then discard blank layout rows without archiving startup art.
When the transcript overflows below a pinned header, the
Rich presenter borrows the same temporary screen it uses for inspection.
It draws the header, recent transcript, scrollbar and existing editor
there. Output and exit restore the primary screen. So does a blocking
question that cannot open [inside the frame](framed_terminal.md#blocking-windows).
No scrollbar glyph is written to the log.

In Docked mode the live prompt stays on the primary screen. A wheel-up
outside an open result borrows the same reader until the operator returns
to the live end. This keeps hover and click reports in the same coordinate
space as the visible controls, including in a multiplexer pane. A terminal
scrolled back through its own log cannot report which prompt was clicked.

The reader shares the presenter's limit of 512 transcript rows. A row
clipped from the live editor's replay area can still be read there. Clicks
use the original session occurrence. Expanding a prompt borrows its text
from the bounded archive and changes no saved turn.

The wheel scrolls immediately. Drag the thumb, click an arrow or seek
along the track. While reading, Home shows the oldest retained row.
End or Esc returns to the live end. Typing resumes the same draft.
History inspection, open spill windows and approval dialogs keep their
own input rules.

When a Docked pane grows, the terminal may add blank rows instead of
returning its scrollback. Newt then repaints the transcript it still holds
and wraps replies for the new width (#4093). It does so only when it holds
more rows than were visible, so it never paints over shell or command
output. The repainted rows are in native scrollback as well, the cost
accepted in #3143. Framed mode keeps its one copy per row.

## Trade-offs and exit

Terminal search and older shell history belong to the primary screen.
Alt+wheel up releases mouse reporting for native scrolling. Right returns
it to Newt without moving the caret. Disable mouse reporting to keep the
native scroller throughout.
Piped output, plain chat and the individual tools do not use this reader.
The agent needs this view because prompt editing and approval are local
interactions. It does not add a log format or a monitoring service.
