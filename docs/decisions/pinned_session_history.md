# Scrolling below a pinned Rich header

Proposed for the Unix Rich session with mouse reporting and live spills.
This narrows the primary-screen rule in [Plain scroller](plain_scroller_tui.md)
for an overflowing pinned transcript. The broader renderer question in
#3509 stays open.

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
there. Output, blocking questions and exit restore the primary screen.
No scrollbar glyph is written to the log.

The reader shares the presenter's limit of 512 transcript rows. A row
clipped from the live editor's replay area can still be read there. Clicks
use the original session occurrence. Expanding a prompt borrows its text
from the bounded archive and changes no saved turn.

The wheel scrolls immediately. Drag the thumb, click an arrow or seek
along the track. While reading, Home shows the oldest retained row.
End or Esc returns to the live end. Typing resumes the same draft.
History inspection, open spill windows and approval dialogs keep their
own input rules.

## Trade-offs and exit

Terminal search and older shell history belong to the primary screen.
Choose `scroll_banner = true` under `[tui]`, use `pin: scroll` on a custom
banner, or turn off mouse reporting to keep the native scroller throughout.
Piped output, plain chat and the individual tools do not use this reader.
The agent needs this view because prompt editing and approval are local
interactions. It does not add a log format or a monitoring service.
