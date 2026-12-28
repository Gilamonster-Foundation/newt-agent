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

## Reopen a member result

Turn on recording before sending a plan. With the plan approval open,
press F4 to inspect the request and Esc to return. F6 folds a pending
request. Enter reopens it without approving it. While the host checks
the worktree, press F7 and Right to see the command. Esc returns to the
draft.

Use `/context result` for the last recorded attempt or
`/context result 1` for the first. Look for the reviewed diff, the exact
check and exit code, the reviewer’s submitted verdict and the harness’s
decision. Click a member’s input or press Tab and Enter to read the
actual request. Backspace returns to the result. In plain chat, use
the `/context browse` command shown next to the member. Inspecting a
result never reruns a check.

A missing input, diff or verdict stays marked as missing. A single
member can transfer up to 8 MiB of redacted requests. A partial transfer
leaves the input unavailable, even if its check succeeded.

## Clear a recording

Recording starts off. Inputs can be sensitive even after Newt masks known
secrets. The browser keeps up to 64 MiB of encoded content in memory and
reports requests it could not retain. Type `/context record` to check the
count. Use `/context record off` to clear the recording. Switching
conversations or exiting also clears it. Plain chat prints the selected
page into terminal scrollback, which can outlive the session.

Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 16:16 EST | Date: 2026-12-25
