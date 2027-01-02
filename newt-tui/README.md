# newt-tui

Newt-Agent's terminal-facing chat, input, and active-tool presentation layer.

A lean chat + agentic-coding TUI in the spirit of Codex / Claude Code,
deliberately scoped to chat and agentic coding — not feature-rich. Splash +
chat REPL + slash commands + ocap-gated tool use. Durable configuration lives
in plain `~/.newt/config.toml` (see `newt config`), and the
setup wizards (`newt init` / `newt setup`) probe for local or remote models and
write that file plus one `backends/*.toml` drop-in per endpoint. Only the
operator's `~/.newt/backends/` is read: a project's `.newt/backends/` and
`.newt/dgx/` are ignored with a warning, and its `.newt/providers/` is never
read, so a cloned repository cannot supply an inference endpoint.

## Pick up a saved conversation

When you exit an interactive session, Newt prints `newt --resume <id> code .`
with the active conversation's full ID. Run that command from the same
workspace to pick up where you left off. Empty, unsaved conversations and
`--ephemeral` sessions leave no resume command.

You can also use `newt --resume <name> code .` or browse with `/resume`
in a session. The preview above the prompt shows the last saved
request and reply. Long exchanges are shortened to fit. Press **F8** at
the Rich prompt or enter `/transcript` to read the full conversation.
Press **q** to return to your draft. The preview and pager run locally
and do not send a message to the model. Piped input gets no preview.

## Share a session with another terminal

`/dock server` shares the current saved conversation with approved Agent Mesh
peers. It prints an address and the command to approve a peer. Compare all six
words before you approve. On the other machine, connect with
`/dock client <key>@<ip>:<port>` and refresh the transcript with `/dock view`.

Ordinary input stays local. `/dock send <prompt>` queues a prompt on the shared
session and needs an approval with `--scope mirror-inject`. `/dock stop` ends the
share, but an approval stays valid for later shares until `newt dock revoke`.
Release binaries include docking. A Cargo build needs `--features mesh`.

## Write a multiline prompt

In the Rich prompt, **Enter** sends your draft. **Shift+Enter** adds a line
when the terminal reports the modifier. If both keys send the same input,
use **Ctrl+O** in Emacs or Nano. In Vi, press **Esc** then **o** to open a
line below the cursor.

Use `/info` to see the keyboard mode. On Unix, the Rich editor asks the
terminal about keyboard support while drawing the prompt. It selects `kitty`
when the terminal reports keyboard flags, tries `modifyOtherKeys` when only
the device answers, and keeps `legacy` for silent terminals. Builds without
the extended terminal reader also use `legacy`. The editor releases its
keyboard mode for shell commands and on exit. Lean chat and pipes send no
keyboard query.

## Edit the Rich session layout

On Unix, the Rich cockpit uses NewtUI 0.2 to arrange the status banner,
history, plan and prompt. Try a copy of the [default layout](assets/session.yaml)
from the repository root.

```sh
cp newt-tui/assets/session.yaml session.yaml
NEWT_FOOTER=on NEWT_TUI_LAYOUT="$PWD/session.yaml" \
  cargo run --locked -p newt-agent --bin newt -- --ephemeral
```

Change the banner's `label`, save, then press **Ctrl+Space** followed by
**l** at the prompt. This is the redraw command, so use your configured
prefix if you changed it. The draft, open folds and reading positions
survive a reload. A broken edit leaves the previous layout in place and
reports the error. An invalid file at startup stops the session.

For a compact view, start with [plan-first.json](assets/plan-first.json).
It omits the banner and puts the plan above history. Click **▶** to expand
or **▼** to fold. **F6** opens history, **F7** opens the active plan and
**Esc** returns to the previous control. Finishing the last step clears the
progress panel. In history, select **Completed plan** and press **Right**
to read the checked steps or **Left** to fold them again.

If you are building a different keyboard scheme, change `focus_keys` in
[`Session::new`](src/cockpit/session/mod.rs). For example,
`focus_keys.replace(HISTORY, [KeyCode::F(8), KeyCode::F(9)])` makes F8
the displayed shortcut and F9 an alias. An empty list disables the shortcut.
The layout file has no access to the editor's keys.

| Control | Binding | What you can change |
| --- | --- | --- |
| `banner` | `status` in `header` | Omit it, change the label, or set `pin` to `scroll` or `on_reach`. |
| `history` | `events` | Set `window_percent` and `preview_rows`. Zero preview rows lets you scroll the whole prompt. |
| `plan` | `steps` | Set `window_percent` and `hide_when_empty`. |
| `prompt` | `draft` in `footer` | Set a positive `max_rows`. Newt also limits the editor to about half the screen. |

Keep the `session` frame and assign `body` and `above_input` to history and
plan in either order. Keep `enabled: ready` on the prompt. Newt controls
readiness, keyboard handling, colors and permissions. The file cannot add
actions or dialogs.

`NEWT_TUI_LAYOUT` accepts a regular `.yaml`, `.yml` or `.json` file up to
64 KiB. Without it, the built-in layout uses `[tui]` preferences
`scroll_banner`, `spill_window_percent` and `prompt_preview_rows`. An
explicit file supplies those settings itself. Lean, per-turn and piped
sessions ignore the file.

### Choose a terminal presentation

On a capable Unix terminal, Newt starts in **Docked** mode. The logo
scrolls up with the first reply and the editor stays at the bottom.
In `/settings` → **Session**, choose **terminal presentation** → **framed** to keep
the header visible. Framed is experimental. Choose **header size** to
change how much room the header takes. Both settings apply immediately.
Append `--save` to keep a choice for future sessions.

```text
/settings presentation framed --save
/settings header full --save
```

| Header | Rows | Contents |
| --- | ---: | --- |
| `/settings header full` | 8 | Logo, model, progress, version and state |
| `/settings header compact` | 3 | Model and state, shortcuts, progress or version |
| `/settings header one-line` | 1 | Model and state |

The size is a maximum. A smaller pane steps down through these sizes.
Below 20 columns or 8 available rows the pinned header steps aside.
Growing the pane restores your choice and keeps your draft. To let the
header scroll again, run `/settings presentation docked`.

Use `--plain`, `NEWT_FOOTER=off` or `NEWT_TUI_PRESENTATION=stream` for
**Stream**. A Stream launch ignores Rich layouts. Newt also uses Stream
for redirected input or output, `TERM=dumb`, unknown terminal size, or
when starting with fewer than 12 columns or 5 rows. If you start in
Stream, enlarge the pane and start another session to use the Rich UI.

Open **▶ Initialization** to read the startup messages and see the logo again.
You can also press **F6**, **Home**, then **Right**. **Esc** returns to the draft.

| Behavior | Built-in layout in `~/.newt/config.toml` under `[tui]` | Custom layout on `banner` |
| --- | --- | --- |
| Docked (default) | `scroll_banner = true` | `pin: scroll` |
| Framed (experimental) | `scroll_banner = false` | `pin: on_reach` |

In a scrolling session, the logo and version mark the start of the run in
terminal history. The startup messages fold into **▶ Initialization** just
below the logo. Scroll back to find the start even after Newt exits.

The `[tui]` key `header_size` accepts `"full"` (default), `"compact"` and
`"one-line"`. Set `NEWT_TUI_PRESENTATION` to `stream`, `docked` or
`framed` (experimental) to override a saved choice at launch. Set
`NEWT_HEADER_SIZE` to override the saved header size. An explicit `NEWT_TUI_LAYOUT` file owns
the banner's presence and pinning. Change `pin` and reload with **Ctrl+Space**
then **l** to switch during a chat. Re-enable `on_reach` to bring the
header back. Remove the `banner` node to start without a header.

When Newt accepts a prompt, **working…** and an elapsed timer appear above
the editor. This row shows live output while it arrives and returns to the
timer during pauses. The timer disappears when the turn ends.

### Scroll back and open older prompts

In a Rich session with mouse support and live spills, each wheel event
moves one row. Up reads older rows and down reads newer ones. Click
**▶** to open a result in place. Other results can stay open. **F6**
visits the keyboard history reader. Opening a result leaves the pinned
banner at its current size. **▸ more...** opens a longer prompt.
The scrollbar appears while you read. With a pinned header it also appears
as soon as the transcript overflows. Click either arrow or the track, or
drag the thumb. The plan, draft and footer stay in place.

In experimental Framed mode, **Page Up** also works without a mouse once the transcript
overflows. Use **Page Up**, **Page Down** or **Home** to read the most recent
512 transcript rows. New output follows the live end until you scroll up.
While you read, Newt keeps your place as output arrives or the pane resizes.
If older rows leave the window, a marker points to **F8** for the transcript.
**End** or **Esc** returns to the latest reply. Typing resumes your draft.

Formatted reports and replies rendered in full keep links on GitHub issue
numbers such as **#1761** when you scroll up in Newt or resize the pane.
Use your terminal's link gesture. In Herdr with mouse capture, **Ctrl-click**
the number. Streamed replies show the URL in the text. To see copyable
URLs beside the labels in reports too, set `NEWT_NO_OSC8=1` before startup.

In narrow panes, tables can drop the spaces beside cell borders to make
room for wide characters. If the borders and one character per column
still cannot fit, widen the pane to read the table in the history viewer.

For older lines or the original output of a shell command, use **Alt+wheel
up**, then scroll in your terminal. Terminal history is plain text. Press
**Right** to resume clicks at the prompt. Use `NEWT_MOUSE=0` to leave the
mouse with the terminal throughout the session.

### Read a long prompt

The default preview of a four-line prompt looks like this

```text
❯ one
  two
▸ more...
```

Click **▸ more...** to show the rest. Click **▾ less...** below the
last visible line to fold it. The wheel scrolls a long open prompt.
Use **F6** to revisit earlier entries. **Right** opens the selected
prompt and **Left** folds it. Set `prompt_preview_rows` under `[tui]`
to change the preview height, including the control. Zero shows all lines.

The subdued chevron marks a previous prompt. Expanded tool output uses
a separate background. Drag across the text to copy it. Newt leaves out
the chevron, padding and visual line breaks, while keeping original line
breaks, indentation and literal characters such as `|` and `+`.

## Backend failover in interactive chat

A backend can name up to three other configured backends in priority order.
Set these keys on its `[[backends]]` entry or in its backend drop-in.

```toml
fallback = ["standby", "reserve"]
fallback_policy = "fallback"
```

The default policy, `"wait"`, reports the primary's error after its usual
retries. With `"fallback"` and a nonempty chain, chat continues the turn on
the next backend after a connection failure, timeout, HTTP 408, 429 or 5xx.
This includes a 429 for depleted credit. The switch notice names the reason
and any model change. A permanent refusal stops the turn. An inference pin
blocks a switch. A hosted fallback receives the full conversation history, including tool results.
Self-references, unknown names and cycles are config errors.

Chat returns to the primary on the next turn unless a 429 supplied a future
reset through `Retry-After` or `X-RateLimit-Reset`. In that case it stays on
the fallback until the reset or 24 hours, whichever comes first, and announces the return.

## Settings and communication style

### Exact executable grants

An exec permission prompt preserves the executable's full path. Allow once
authorizes that executable for the retry; another executable with the same
name remains outside the grant. A proactive `request_permissions` approval
keeps the same exact target until the matching operation consumes it.
Session and pending one-shot approvals match the exact requested token. A bare
name does not pre-approve an absolute path with the same name; that path needs
its own decision. A different request leaves a pending one-shot grant available.
Previously saved bare-name denials still apply to matching executable names.

`--venv` and `--exec-path` grant the absolute paths of executable files in the
selected directories, including their symlink spellings. Under restricted
exec authority, invoke non-system tools by those absolute paths. Deliberate
bare-name system grants still resolve through the sandbox's trusted system
directories. These grants do not add filesystem or network access, resolve
arbitrary programs from ambient PATH, or make interpreter approval permanent.

On Unix, type `/venv` to list virtual environments under the workspace.
`/venv use .venv` selects the environment for this session and requests
execution of every executable directly in its `bin` directory. Choose
only an environment you trust. Existing denials and workspace protections
still apply. `/venv off` removes the selection and its grants. The original
launch environment and any independent grants remain in effect.

### One-shot native filesystem grants

For a native command that needs filesystem access, declare the exact absolute
paths in `run_command.fs_read` or `run_command.fs_write`. Newt asks before
starting that invocation, or consumes a matching pending allow-once approval
from `request_permissions`. An unrelated command leaves the approval pending.
The prompt shows the command context; a later executable or network prompt
retains already-approved filesystem authority for this invocation only.
Existing danger rules, preset and delegation ceilings, and frame isolation
still apply. Later calls need standing authority or a fresh approval.

### Panels

`/settings` opens with **Session** visible and the keyboard on the tabs.
The tabs run left to right and wrap onto a second row. Smaller windows
hide the shortcut labels first, then show the rows around the active tab.

Use **←** and **→** or **Tab** and **Shift+Tab** to browse. Press **Enter**
to focus the selected section, click its tab, or press its letter.
**↑** and **↓** or `k` and `j` also move between tabs. Type `/` to filter
the tabs by name. **Esc** clears the filter or leaves the tabs for chat.

Session, Audit, Themes and Inference appear below the tabs. Permissions,
Backends, MCP and Workspaces open their own dialogs when activated.
Direct commands such as `/model`, `/backends` and `/permissions` still work.

In a Rich window, drag the title to move it or the lower-right **◢** to
resize. Click **×** or press **Esc** to go back. The window stays within
the space available to it. Operator panels can move around a temporary
screen. A request that arrives during a turn stays inside its own rows.

In Session, click a row to select it and **‹** or **›** to change its
value. The arrow keys also work. **Enter** applies the edits. **Esc**
returns to the tabs and discards edits made since the last apply. Clicking
a different tab also cancels unapplied edits. In long lists, use the wheel,
click the scrollbar or drag its thumb. **Shift+↑**, **Shift+↓** and
**Ctrl+Z** change panel height or toggle zoom.

### Decisions in the timeline

Use **F6** or click the triangle beside **Pending request** to fold or
reopen a choice or clarification. Newt keeps waiting. Enter on a folded
request only reopens it.

For a decision, **Page Up**, **Page Down** and the wheel scroll the details
without changing the answer. Use the arrow keys or the displayed shortcut
to select an answer, then press **Enter**. The choices stay below the
details. By default, long labels move into a column. If only some
choices fit, click **◀** or **▶** on the bottom border to change pages.
Changing pages keeps the request open. **Ctrl+Z** zooms and restores it.

Clicking a complete caption submits that choice. If the caption ends in **…**, the
first click previews the action. Read its scope before clicking again or
pressing Enter. **Esc** dismisses the request.

In **Settings → Session**, change **dialog choice style** and **dialog
choice layout** independently. The next decision uses the new settings.
The shortcuts are case sensitive. For example, **d** denies one request
and **D** denies it for the session when the dialog offers those choices.

| Setting | Default | Other options |
| --- | --- | --- |
| `dialog-style` | `menu` accents the shortcuts and highlights the selection | `buttons` puts a background behind each caption. `plain` marks the selection with `>`. |
| `dialog-layout` | `auto` fits the choices to the available width | `row` places them side by side. `column` puts each on its own line. |

To try compact buttons in a column for the current session, enter

```text
/settings dialog-style buttons
/settings dialog-layout column
```

Append `--save` to either command outside an ephemeral session to keep
that preference. In `config.toml`, use `dialog_style` and `dialog_layout`
under `[tui]`. The session overrides are `NEWT_DIALOG_STYLE` and
`NEWT_DIALOG_LAYOUT`. These settings change how the choices appear.
The harness still decides which actions it offers.

For a clarification, click a row to select it or its checkbox to mark it.
The answer stays above the key hint while you scroll. In a session with
live spills, click a completed **Decision** to reread a short excerpt.
You cannot submit another answer there.

See the [widget catalog](WIDGETS.md) for the [window](assets/window.yaml),
[interior layout](assets/modal.yaml) and the controls in each panel.
`NEWT_TUI_LAYOUT` changes the session layout. Permission dialogs always
use the bundled layout and the choices offered by the harness.

### Shepherd mode and the sub-agent list

These choices apply to chat. [CLI plans](../docs/guide/flock.md) always
use shepherd when executed.

Use `/flock shepherd on` before asking for edits limited to a list of files.
Only a flock can enforce the list, even for a single step. Without one, Newt
asks whether to work in this session without the limit, in every mode. Where
nobody can answer, it stays in plan mode and starts no work.

With shepherd on, a coder and a reviewer handle approved file assignments and
multi-step plans. The planner stays read-only. With `/flock shepherd off` (the
default), the planner can implement plans without a file list. To switch at an
approval prompt, choose Discuss and type `/flock shepherd on`. Newt asks about
the same plan again. At the chat prompt the command changes the setting, and if
a plan still waits for your decision, Newt asks about it under the new setting.
That is how to continue a flock's plan without the flock.

`/plan` shows the session's plan and what it waits for. `/plan run` asks for
approval again, and `/plan clear` drops the plan and leaves plan mode.

`/flock tui` opens one menu for shepherding and the coder and reviewer seats.
`/flock shepherd` alone shows the state, `/psyche` shows it too, and its rich panel toggles it.
For an ordinary coding step with a file list, the dialog shows the step’s
`verify` command or the default `shepherd_check` under `[tui]`. If both are missing,
ask the planner to add a check. Approval lets Newt run the displayed checks
on the build lane your own builds use, without network. A step that lands
writes where it landed under that step in the plan; the planner is given a turn
only when a step is blocked, and a plan it submits then asks for approval
again. A run you approve after one stopped continues it from the last commit
that run landed. The planner can read the setting and ask you to change it with
its `shepherd_mode` tool; nothing changes unless you answer yes.

For a plan with an explicit file list, check that list and the exact
commands before approving. F7 and Right show the running command.
When every file edit lands, Newt returns to your draft. The main session
continues automatically only if the plan assigned it more work. To read
the diff and model inputs later, enable `/context record on` before
planning and open [the result](../docs/guide/context-browser.md#reopen-a-member-result)
with `/context result`.

`/flock new [name]` starts a durable, confined sub-agent on the session's
route and model (the answer names it). The member takes the session's
permissions and tools at launch, and narrowing the session later does not
narrow a running member. It needs the rich cockpit and the confined lane
(Landlock on Linux, Seatbelt on macOS). `/flock` lists members and
`/flock stop <name>` stops one. To talk to a member, press the prefix chord
(`ctrl+space` by default, `/settings prefix`) then `a`, select the member and
press Enter. The prefix chord then `m` returns to main.

A step lands the exact tree that was judged: the repository's formatters run
first, the acceptance commands and the reviewer see the result, and that tree
is what is committed. A reviewer's verdict comes only from one executed
`submit_verdict` call; its reply text is never read for one. Two or more
calls stop the step and go to the planner with their reasons, and no call
gets one re-ask before it stops the step. A call whose arguments are not a
single JSON object, or carry an unknown verdict word, is rejected and is not
a verdict; a repeated key is decided by the wire's JSON decoding. Neither
shipped role holds
network. To give a seat network, or any other clamp, put your own
`shepherd-coder.md` or `shepherd-reviewer.md` in your personas directory.

Each seat runs on the backend and model the session is running when the run
starts, both, unless you name its own:
`/settings shepherd-reviewer backend=<name> model=<id>` puts the reviewer on
that backend and model, and `backend=<name>` alone on that backend's own model;
`/settings shepherd-coder` does the same for the coder, and `reset` returns a
seat to its configured value. The durable form is
`[tui] shepherd_reviewer = { backend = "…", model = "…" }`. A model is named
with its backend: a seat never takes one from the session and the other from
its setting, because the session can move to a backend that does not serve the
seat's model. A backend the config does not define, or a model named with no
backend, is refused when you set it with `/settings`. If the configuration
names a model with no backend, that seat follows the session in chat, and the
plan approval says so. Members are not offered while a seat names an undefined
backend. At interactive plan approval, the rich TUI opens the flock
configuration menu when a seat cannot start. Each seat opens the same
backend and model picker used by `/settings`. The menu shows errors for each
affected seat and any shared flock error. Edits apply to this session. After
both routes validate, return to the waiting plan and approve it explicitly.
Esc keeps planning. Continuing without the flock opens a separate plan approval
for the current session. Approved flock routes carry their backend and model to
launch. A member refuses a changed destination before running the plan. Seats set to `session`
follow the active backend and model, including choices made through `/backends`,
`/model`, server adoption, the rich panel, the Codex `OPENAI_*` environment,
or the `--backend-*` flags. A member resolves the config the session did: a backend
the session chose from the config is told by name, with the session's model,
wire kind and API and the session's own `--backend-*` flags where they shaped
that backend, and the member reads the rest from the config. A backend the
config does not declare is told by its endpoint, and its key only by where it
is read from. A seat on its own backend is told it the same way, the session's
flags included where they shaped it. Members are not offered while a seat
follows a session that has no model of its own (its server picks one), whose
backend a member would know by a name the config gives another backend, or
whose undeclared endpoint carries a credential in its userinfo or in a query
value the redactor hides; nor while the session's flags shaped a seat's
backend but name none and say more than a model, or bind a card to another
model than the member runs. Choose a model with `/model`, name the backend the
flags are for with `--backend-name`, or name the seat's own backend.

On a terminal, `/settings shepherd-coder` or `/settings shepherd-reviewer`
alone opens a picker; Enter on the seat's row in `/settings` opens it once
`/settings` closes. Its first row is `session`, what the session runs now;
then come the configured backends a member can run (those with an HTTP
endpoint), each with its wire kind and its own model. A backend's models are
listed as `/model` lists them, without load or unload; when they cannot be
listed, type a model id, or press Enter for the backend's own model if it
declares one. A pick a member could not start on, as a run would settle it
now, is refused and the seat left as it was. `session` can be typed too, in
any case: unlike `reset`, it follows the session over the seat's `[tui]` entry
and its role file. A pick lasts for this session and is receipted like any
`/settings` change, and a seat with nothing set shows `role file`. The durable
form is `[tui]`'s entry, which has no `session`: a seat follows the session
there by naming nothing, in `[tui]` and in its role file.

While a run is in progress the rich surface lists, under the prompt, `main` and
each sub-agent that is still working, with the model it runs on once that is
known, and the prompt's hint names the key. A sub-agent's `○` is lit each time
it reports something (a request to the model, part of the reply, a command's
output) and fades when the reports stop, so a working sub-agent strobes and a
stuck one goes still. Its row says what it is doing, how much its model has
sent, and `quiet 45s` once nothing has arrived for a while. The `main` row says what the run is
doing (`1 of 3 landed · step 2: attempt 1 of 3`), every step outcome is a
committed line, and a sub-agent that has ended leaves the list: the line that
says it ended names where its log was kept. `main` takes no turn during a run,
so anything you type then is answered at once by the harness with the run's
status and held for `main` until the run ends. When the last step lands the
notice names the branch the work is on; the checkout is never switched. Down from the prompt's last row moves the keys to the list (so does the
prefix chord then `a`): Up and Down select, Enter shows what the selected
sub-agent was asked, its tool calls, and then what is arriving from it now,
kept current while the view is open and following the end unless you scroll
up, read-only; `x`
asks it to stop, `X` asks all to stop, and Up from `main` or Esc returns to the
prompt. The prefix chord then `k` stops all from the prompt. No key in the list
sends input to a sub-agent a shepherd run started; a durable member is the
exception: select it and press Enter to give it the prompt.

Open `/settings` → **MCP**, or `/mcp`, to manage discovered servers. The list
shows configuration sources, namespace conflicts, connection status, and tool
counts. Enter opens a server, then its tools and each tool's description and
parameter schema. Up/Down navigates; Esc returns one level and keeps selection.
Closing the manager restores the conversation. Space toggles a connected
server's model-access checkbox and saves the choice for future sessions. `[x]`
means saved On, `[ ]` saved Off, and `[~]` a session-only override; Space on
`[~]` remembers its current state. `[-]` marks an unavailable checkbox.
`/mcp on|off` remain session-only shortcuts.
Press `a` to add an HTTP endpoint or a local stdio command in the user MCP file,
then sign in or reconnect. New registrations start with model access Off.
The HTTP form accepts an optional registered OAuth application ID
(`oauth_client_id`) and callback port (`oauth_callback_port`). Leave the ID
blank for automatic registration; a configured public PKCE client must accept
the `http://localhost:PORT/callback` redirect Newt uses.
**Remove registration** previews and confirms the edit while keeping saved
sign-in; borrowed registrations are suppressed in Newt without editing their
source file. Closing a panel restores the session's mouse selection.
Connection, saved authentication, and OCAP are separate: a connected stdio
server has not necessarily authenticated its upstream services. Tool effect
hints are server metadata, never permission grants.

**Reconnect** recreates the selected connection and refreshes its tools.
**Test** requests tool metadata only; it never calls a tool. A failed test or
reconnect removes stale advertised tools. **Login** uses Newt's existing OAuth
flow for HTTP servers, with the same exact-host permission prompts as startup.
Configured Authorization references remain operator-managed. Stdio servers can
provide an explicit operator login in trusted Newt configuration:

```toml
[[mcp_servers]]
name = "documents"
command = "documents-mcp"
login_argv = ["documents", "login"]
```

The panel confirms the program and literal arguments before lending it the
terminal. Successful login reconnects the MCP child so it can read updated
credentials; failed or interrupted login leaves the connection unchanged.
Borrowed project/Claude configuration and server metadata cannot supply login
commands. Without `login_argv`, log in through the server's CLI and select
Reconnect. Lean and nonterminal sessions retain the `/mcp` text commands.

Open `/settings` → **Themes** (or press `t` on the tabs) to select
**newt**, **daylight**, **phosphor**, or one of your saved themes.
Up/Down chooses a field; Left/Right changes it.
Choose a role to edit its color, bold, dim, italic, underline, reverse, or
strikethrough. The color field also accepts `#rrggbb` or an ANSI index `0–255`.
The fixed preview shows headings, file names, human text, thinking, agent
replies, and spill output while you edit. Enter accepts a typed color; Enter
again applies and remembers the theme. Esc discards the unapplied draft and
returns to the tabs. Esc there returns to chat. To keep a named copy,
type a Save name and press Ctrl-S, then Enter to apply. Built-in names are
protected; saved custom names can be updated.

Themes live under `~/.newt/themes/`; `active.toml` stores the last applied
selection. Changes affect subsequent output immediately; committed terminal
scrollback retains the colors it had when printed. `NEWT_THEME` color overrides
still apply at startup. The default uses light-blue headings, bright-white
inline code/file names, cyan human prompts, gray agent replies, and dim-gray
thinking and spill text. Edit `thinking` independently from `agent-text` to
distinguish reasoning from replies. The thinking style covers streamed and
folded reasoning and its closing label; the `accent` role colors the background
activity indicator. Other editable roles include `human-text`,
`markdown-heading`, `inline-code`, and `spill`.

Use `/vi`, `/emacs` or `/nano` to switch the editor for this session.
`/settings edit-mode vi` does the same. Add `--save` to it to make the mode
your personal default. Applying changes in `/settings` updates the next prompt.

The Rich prompt uses the bundled [composer layout](assets/composer.yaml)
for the conversation title, command suggestions, draft, vi command line,
activity, agent list, status and tabs. When space is tight, the slash
menu keeps the highlighted command above your draft. If only one row
is available, look for **↵** beside the draft. Closing the menu
restores the surrounding information. The editor keeps its own keys
and selection when the layout changes.

Open `/model` or `/status models` and highlight a model with the arrow keys.

| Key | Effect |
| --- | --- |
| `t` | Use it for this session only, like `/model <name> --session`. |
| Enter | Remember it for this project, like `/model <name>`. |
| `d` | Use it now and save it as the default in the active backend’s user-owned file. Existing project overrides still win on startup. |

Only resident models show a
`[loaded]` badge, to the right of the name. The active session model uses the
`active-model` theme color; the badge uses `loaded-model` (for example,
`NEWT_THEME='active-model=cyan,loaded-model=magenta'`). On llama.cpp routers,
`l` loads, `u` confirms unloading, `x` confirms unloading other models and loading
the highlighted one, and `r` refreshes. Enter selects the model for chat.
In `/backends`, Down opens the selected backend’s editor. The form stays visible
while the model list loads. Esc returns to the chooser. Left/Right on the model
field cycles through models discovered from that endpoint. Enter saves the backend
configuration. Use `/model` to change the model for the active conversation.

The [Rich session](#edit-the-rich-session-layout) uses NewtUI 0.2.1 for
layout, dialogs and settings dials. Newt decodes terminal events, validates
settings and performs the writes. See the [first adoption step](../docs/ROADMAP.md#step-131--shared-panel-key-and-close-vocabulary)
for the original component boundary.

File edits in the rich surface show NewtUI's numbered added and removed rows,
with syntax foregrounds and semantic backgrounds, in committed scrollback and
the existing completed spill viewport. Resizing reprojects the captured model;
the normal scroll, expand and dismiss controls retain ownership. Theme overrides
`added`, `removed`, `added-background`, and `removed-background` tune these colors.
For example, `NEWT_THEME="added-background=#183825,removed-background=#411d20"`
sets both source backgrounds. The rich build includes the existing Syntect
syntax/theme assets; lean builds keep the plain text receipt path. The `/spill`
archive still retains bounded text; typed full inspection and exact export are
subsequent work, as recorded in
[Step 13.3](../docs/ROADMAP.md#step-133--rich-file-change-cells-in-scrollback-and-the-completed-viewport).

`/psyche` includes independent agreeableness, extraversion, warmth,
approachability, and prosocial-behavior dials. Select `steady`, `direct`, or
`sociable`, adjust values from 0 through 100, and use `auto` to inherit a
persona's value. Enter applies the draft; Esc cancels. `:w <name>` saves a named
persona, while `:wq <name>` saves and applies. Existing names need explicit `!`
overwrite. Style remains separate from cognition, tenacity, initiative, and tool
authority.

`/posture <name>` and `/settings posture <name>` are that tool-authority axis,
and they share one resolved skill/framing plus an optional permission floor.
Each accepted turn uses one snapshot for its prompt and enforced caveats.
Invalid bindings leave the previous posture intact and report an error; `off`
removes only the posture floor, never the underlying session restrictions. The
binding survives conversation and persona changes within the session.

See [personality and named personas](../docs/guide/personality.md) for tab-local
overrides, save/reload behavior, and the meaning of each preference.

## Reviewing a decision

When a shell call needs permission, **Command** starts open. Press **F2**
or click its header to fold it. If that call produced output, **F3** opens
**Previous output** in the same dialog. Reading these sections leaves the
response selection alone. The warning and scope belong to the decision.

For a proposed plan, **F2** folds or opens the checklist in the decision.
Scroll inside the decision to read the steps. With history visible, scroll
above it or use **Shift+Page Up** and **Shift+Page Down** to review the
explanation. Approval moves the checklist to the progress panel. Abandoning
the plan clears it.

The host binds these sections as [data](src/interaction_view/terminal/details.rs).
The [shared reading adapter](src/reading/sections.rs) projects NewtUI's
accordion into the [dialog layout](assets/window.yaml). The
[interaction laws](../formal/README.md#terminal-interaction) and their
Rust tests cover folding, scrolling, selection and approval.

### Reviewing a script or a Git loop

In the rich cockpit, short reviews open just tall enough to show the
request. Long reviews leave room for the conversation. Drag the top border
or use Shift-Up and Shift-Down to resize. Ctrl-Z toggles full height.
Page Up, Page Down and the mouse wheel scroll the command without changing
the decision. The choices stay visible when there is room. On a very short
screen the top border tells you what Enter will confirm.

F4 opens a read-only view. Use the arrow keys to scroll and `/` to search.
Drag the bottom scrollbar to read a wide line, or press Left and Right.
Home returns to the top left. Esc returns to the pending decision.

For a direct invocation such as `bash ./inventory.sh`, the interpreter prompt
shows a source preview. F4 opens the numbered file and Tab switches between
the source and the exact invocation, keeping your place in each view.
In the source inspector on macOS and Linux, F2 browses files under the script directory
when the current read grant covers it. Enter opens a file or folder,
Backspace goes up, and Esc backs out one level.
Previews require a literal script path and a readable UTF-8 file up to 256 KiB.
Newt checks the snapshot again after approval and binds a deferred one-time
retry to the reviewed content.

Interpreter approval defaults to one invocation. To offer **Session allow**
for a named interpreter in the terminal, set
`session_interpreters = ["python3"]` under `[tui.permissions]` in trusted
user configuration. This also matches `python3.13`. The web never offers
this choice, and neither does the terminal while web decisions are on.
The setting grants nothing by itself. A session approval can run arbitrary
code through the approved executable for the rest of that session. The
high-danger warning stays visible and the grant cannot be saved as
permanent. An untrusted project cannot enable this option.

Newt can also ask to run a read-only Git inventory loop such as
`for d in */; do git -C "$d" worktree list --porcelain; done`. The prompt
shows the command and working directory. **Allow once** is the first choice
and the default unless you configured `prompt_default = "deny"`. Enter
confirms the selected choice. Esc cancels the request. A second run asks
again. Paths expand during execution and can include linked worktrees
outside the current directory. The worker keeps the existing read and
execution limits, disables file writes and network access, and refuses to
run if it cannot enforce those restrictions.

One review can cover several read-only Git queries, including commands
joined by `&&` or `||`. Newt checks both sides before asking. For example,
this loop lists worktrees and previews stale registrations in ordinary
and hidden repositories.

```sh
for d in ./* ./.[!.]*; do
  [ -d "$d" ] || continue
  [ -e "$d/.git" ] || continue
  printf '\n=== %s ===\n' "${d#./}"
  git -C "$d" worktree list --porcelain 2>&1
  printf '%s\n' '--- prunable (dry run) ---'
  git -C "$d" worktree prune --dry-run --verbose 2>&1
done
```

Removing `--dry-run` blocks the entire loop before the first query runs.
Newt also checks each stage when a query feeds a filter such as
`grep -E '^(worktree|branch|prunable|HEAD)'`. The filter can read the
query's output. Extra file arguments and output files block the loop.
Press F4 to inspect the full command before deciding.

The loop can strip a trailing slash, check for a `.git` entry, or run
`git -C "$d" rev-parse --is-inside-work-tree`. It can spell `*/` with the
command's absolute working directory as a prefix. A heading such as
`echo "=== $(basename "$d") ==="` may use the directory name for display.
Newt checks the nested command before offering the loop for review.
The session still needs permission to run `basename`. A heading such as
`echo "=== ${d%/} ==="` works without an extra executable.
Git can discover a parent repository from an ordinary subdirectory.
To list only checkout roots, test for `[ -e "$d/.git" ]` instead.

Newt also recognizes worktree reports that capture `git worktree list
--porcelain`, format the output, and read each worktree's status, latest
commit and upstream counts. A `git worktree prune --dry-run --verbose`
preview can be part of that report. Newt checks the whole script, including
pipelines and command substitutions. Actual pruning, worktree removal
and commands outside the supported report forms require separate requests.

## Remembering permissions

Open `/settings` → **Permissions (OCAP)** to choose the terminal approval
default or **Make session allows permanent**. The default is **Allow once**;
save **Deny** to require an explicit approval choice each time. Enter confirms
the displayed choice. Closing the prompt, losing input, or running without an
interactive terminal does not approve a request. The setting grants no
authority by itself and is saved as `[tui.permissions].prompt_default`.
When that setting is absent, MCP connection prompts retain the older
`mcp_net_prompt_default` preference. Ordinary executable and filesystem
permission prompts use Allow once. Interactive GitHub publication previews
put **yes — Allow once** on the left and **no — Deny** on the right. They
follow the same approval default. Each push, remote branch deletion and
pull request still requires its own confirmation, even with network access.

Permanent promotion shows every current session allow and asks **Are you sure?**
with cancellation selected. Only that reviewed snapshot is saved; once-only
answers and previously loaded permanent approvals are excluded. The grant
kinds remain distinct: executable, file read, file write, network host, remote
tool, and git write. Recall checks current denials before applying permission
ceilings. A recalled directory or executable-basename grant that covers a denied
target is withheld entirely because the scope cannot express an exclusion;
independently configured authority is unchanged.
If any entry cannot become standing authority, Newt refuses the whole save
and explains why. Disabling new permission prompts still honors verified
permanent approvals; requests without an existing grant remain denied.

The hostname prompt's **[A] Allow permanently** remains a separate legacy
action: it appends that network host to TOML configuration. Use the Permissions
panel or `/permissions save` for the reviewed, signed and encrypted snapshot.

The encrypted store is `ocap/session-grants.age` beside the selected durable
configuration file. Its content-addressed payload is signed by the local
operator key and bound to the canonical workspace. Newt verifies the entire
existing store before merging a confirmed snapshot and atomically replacing
the ciphertext. Wrong keys, invalid signatures, damaged files, or missing
keys fail closed; existing data is not replaced with an empty policy. Startup
loads keys without creating them. A first confirmed save may create an
encryption identity only when no store exists.

`/ocap audit` lists the approvals saved for this workspace and can remove one
without touching the others.

Keep both the signing key and encryption identity: losing either prevents
loading existing approvals. Removing the encrypted store revokes its approvals
on the next load; restart running sessions to discard their cached approvals.
This does not remove grants from ordinary configuration or other policy files.
There is no automatic live revocation between processes or protection against
restoring an older, valid encrypted store. Anyone holding both private keys can
create valid records.

## Context summaries

Context summarization uses the shared progress row and can be interrupted while
a provider's compaction is pending. The summarizer streams its reply, and
`timeout_secs` in `summarizer.toml` is an idle bound: the longest it may go
without a stream frame (or, for the embedded engine, without a progress
checkpoint while loading or generating). A summary that keeps producing output
may run longer than `timeout_secs`; one HTTP attempt is capped at 5x that value
in total. It is not a deadline for an entire multi-chunk compaction. When
summarization fails and the static fallback marker is used, the marker keeps a
short digest of the removed span (files touched, and the commands run, with exit
codes for failures) so the conversation can resume. Embedded cancellation is
cooperative: the caller returns while a synchronous load or forward may still be
finishing, and another embedded generation is refused until that worker exits.

The turn footer reports `awaiting operator` when smart-harness adjudication
classifies a question, and `incomplete` when narration ends without an answer.
The question or observed reply remains available; these status notices stay
separate from model text.
The durable smart harness currently requires confined Linux execution with
Landlock. Native [macOS support](https://github.com/Gilamonster-Foundation/newt-agent/issues/2281)
and [Windows support](https://github.com/Gilamonster-Foundation/newt-agent/issues/2282)
are tracked separately; enabling it there currently fails startup.
On a supported host, enable `[smart_harness] enabled = true` to use durable frames
and an independent CPU auxiliary. Smart mode selects from retained originals and disables legacy
history and close-time summaries; each turn prints its frame head for inspection
or resume. See [configuration and limits](../docs/guide/smart-harness.md).

Each conversation retains its embedded auxiliary and the exact model/tokenizer
bytes pinned when that conversation opens. Later turns reuse those assets after
checking the current authority, configuration, and primary protocol. Replacing
or removing the original files does not change a live conversation; a new
conversation loads and pins the currently selected files. Changing the selection
or authority requires a new conversation. External auxiliaries continue to
revalidate configured credential availability on every turn.

## Tool output spills

Every completed tool call is rendered through the same bounded spill block;
`[tui] spill_lines` sets its row count and defaults to 3. The default
`newt-agent` build also enables a TTY-only live viewport for streaming shell
output. Each tool starts collapsed and follows the tail while it runs, with
Up/Down moving through retained output. Space or Enter toggles the boundary
control: `⧉` expands from the configured height up to the terminal's safe row
budget, and `▣` collapses it again. The thumb disappears whenever all retained
lines fit.

Click a completed result to expand or collapse it. Several results can stay
open together. If an expansion would push the top of an earlier result off
the screen, Newt folds that result first.

Scroll inside an open result to read it. Scrolling up outside it hands the
mouse to the terminal so you can read earlier history. The live footer
shows how to resume clicks.
At the chat prompt, press **Right Arrow** once to restore clicks without
moving the cursor, changing a draft or closing the result. Other keys and
pastes keep their usual actions. Use `/spill open <ID>` to read a result
that has scrolled off the screen.

`/spill <N>` changes the row count for the current session, `/spill reset`
restores configuration, and `/spill 0` disables the live viewport while
keeping unbounded completed output. Live interaction requires Unix plus both
stdin and stdout attached to terminals. Pipes, `TERM=dumb`, unsupported
platforms, and builds without the `live-spill` feature stay completion-only and
emit no viewport cursor controls.

Part of [Newt-Agent](https://github.com/Gilamonster-Foundation/newt-agent), a
free, friendly, local agentic coder.

## License

Apache-2.0

Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 22:44 EST | Date: 2026-12-27
