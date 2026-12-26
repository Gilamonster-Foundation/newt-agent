# See what Newt sent

Use `/context request` to preview the next request. To inspect a real
turn, type `/context record on`, send your task, then type `/context browse`.
The browser opens the latest recorded request. It never calls a model or
changes the conversation.

| In the browser | Action |
|---|---|
| `[` and `]` | Step through requests, including retries and tool rounds |
| `{` and `}` | Go to the first request of the previous or next recorded turn |
| `Tab`, then `Enter`, or click a source | Open the earlier messages behind a summary or a stored tool result |
| `Backspace` | Return to the page that linked to this source |
| `/` | Find text on this page |
| `Esc` | Leave search or close the browser |

In any chat mode, `/context browse 2 1` opens the first request of the
second recorded turn. Add a source number to follow a link, for example
`/context browse 2 1 3`. Each additional number follows a link on the
page you just opened. Numbers start at one.

The request ID covers the original bytes at dispatch. Check the outcome
before assuming the provider answered. The context ID covers the displayed
inputs and links to the preceding request. Structured tool calls and results
remain structured. Newt checks each compaction or tool result against its
content ID in the current session. A missing source stays unavailable.

Recording starts off. Inputs can be sensitive even after Newt masks known
secrets. The browser keeps up to 64 MiB of encoded content in memory and
reports requests it could not retain. Type `/context record` to check the
count. Use `/context record off` to clear the recording. Switching
conversations or exiting also clears it. Plain chat prints the selected
page into terminal scrollback, which can outlive the session.

Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 16:16 EST | Date: 2026-12-25
