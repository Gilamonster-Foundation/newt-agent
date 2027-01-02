# Changelog

Notable changes to the newt-agent workspace. Format follows
[Keep a Changelog](https://keepachangelog.com); versioning is Semver
(`0.MINOR.PATCH`, pre-1.0). The workspace version in the top-level `Cargo.toml`
is inherited by all internal crates.

Each release also leaves a **witnessed benchmark record** under [`docs/releases/`](docs/releases/) (template: [`docs/releases/TEMPLATE.md`](docs/releases/TEMPLATE.md)) — the reproducible, digest-pinned scoreboard for that version.

## [Unreleased]

Next release: 0.9.2. Nothing in this section is in 0.9.1.

### Added

- `/flock on` and `/flock off` turn shepherding on and off. They are short
  for `/flock shepherd on` and `/flock shepherd off`.
- `/flock tui` opens one menu for shepherding and the coder and reviewer
  seats. It is a first step toward the seat screen (#4083).
- `newt-tui`, `newt-git`, `newt-identity`, `newt-inference` and `newt-mcp-client`
  can be built without agent-bridle by turning off their default `confine`
  feature. newt's own programs are unchanged (#4018).
- `newt headless --grants FILE` narrows what one run may read, write, execute
  and reach. `--require-fence` stops it where the system cannot hold child
  programs to the write grants (#4019).
- A program that embeds `TurnDriver` and draws its own screen can set
  `TurnDriverConfig::host_output` to receive the text of a turn. That turn then
  writes nothing to the terminal (#4020).
- The carried Brush accepts the options programs commonly pass to `bash`, such
  as `-l`, `-e`, `-o pipefail` and `--version` (#4024).
- A program that embeds newt can run shepherd members. It gives
  `WorktreeHost::with_program` a newt to start, and that newt confines the
  members and each step's checks (gilamonster-agent#138).
- `/flock shepherd on` says when the session has no way to run members (#4040).
- A program that embeds newt can show its own version with `NEWT_BRAND_VERSION`.

- `newt doctor` reports the request floor: what the system prompt and the tool
  schemas need before any task text. When the configured `num_ctx` is under
  it, doctor names the smallest window that fits and exits with an error
  (#3716).
- A long context summary shows which part it is on, for example
  `summarizing context… part 2 of 5` (#4010).

- `/plan` shows the plan the session is working on and what it waits for.
  `/plan run` asks for approval again, and `/plan clear` drops the plan, even
  when the model is stuck. `/plan` used to be another name for `/roadmap` (#4068).

- An Anthropic backend marks prompt cache breakpoints, so each turn reads
  the unchanged start of the prompt from the cache at the cache rate. The
  cost shown does not price cache tokens yet, so it is an upper bound (#4098).

### Fixed

- A message sent while a context summary is running no longer waits for it.
  The summary stops, compaction uses its marker, and the message is read next
  (#4010).
- The session header shows the name set by `NEWT_BRAND_NAME` instead of "Newt",
  unless your layout has its own label. The model is told that name too.
- A session on a current Claude model shows its cost instead of
  `cost unknown`. The built-in price table knew only Claude 3.
- Prompts, tool errors, help, settings and review notes call the agent by the
  name set with `NEWT_BRAND_NAME` instead of "newt" (#4039). Sessions saved under
  another name still open, and text that names a `newt` command is unchanged.

### Fixed

- Starting a chat with a context window under the request floor prints one
  warning that names the `num_ctx` that is needed (#3716).
- The preview of a file being written counts every line it hides, and its marker
  opens the whole file with F4 or `/spill open`. It used to say "1 line hidden"
  and offer no way to see it.
- A project's `.newt/config.toml` can no longer set `[intake]`. It could
  change which prompts are read as orders, for example by setting
  `question_mark_disposition = "act"`. Set `[intake]` in your own
  configuration (#3939).
- newt no longer warns about a summarizer that names its own `endpoint` in
  `summarizer.toml`. It still warns when the summary shares the session's server.

- Under `--ambient`, the two lines an interactive Bash prints when it has no
  terminal no longer appear in the live output of a running command. They were
  already left out of the result (#3997).

- After a flock run stops with nothing landed, a corrected plan can move to
  another repository. newt used to look for the stopped run's commit there and
  refuse every correction. If steps did land, the message says how to continue
  that run or leave it. Changing a plan's `cwd` also drops the old `base_ref`.
- A flock step that only runs a check, such as "Run cargo test", is sent back
  for its command before any member starts. Without one, three coders were
  turned down for changing nothing.
- The planner also gets one turn to correct a plan refused after a stopped run.

- A flock member whose configured model names no backend now uses the session's
  backend and model, and the approval says so. It used to stop the flock with a
  setup question. `newt plan --execute` still refuses such a setting (#4057).
- With the flock off, a plan that lists its files no longer ends in a refusal.
  newt asks whether to work in this session without the limit. Full-auto asks
  too (#4060).
- A plan made for a flock can be continued without one. Turning shepherding on
  or off asks again about the waiting plan, with its finished steps kept. The
  planner can ask to remove a plan's file list, and the operator decides. If the
  flock finished steps in a commit of its own, the question names it (#4062).

- Under `/mode plan`, a plan you said no to is asked about again when the
  planner submits it unchanged. It used to say it was ready for approval and ask
  nothing.
- A flock plan can end with a step that reports to the operator. The main
  session does that step, and it needs no check. The approval question now names
  every step the main session does outside the plan's file list. If the flock still can't start
  after the planner corrected the plan once, newt asks whether to do the work in
  this session, and no longer repeats the refusal (#4067).

- On the Responses backend, a request refused as too large, with no window
  named in the error, no longer lowers the context ceiling for the rest of the
  turn. The working budget drops and each accepted request raises it again.
  The other backends got this in 0.9.1 (#4010).

- In Docked mode, zooming or enlarging a pane fills it with the conversation
  again, wrapped for the new width. It used to leave most of the pane blank
  (#4093).

## [0.9.1] — 2027-01-01

### Added

- The planner can read the shepherd setting and ask to change it for this
  session (#3440). Only an explicit yes changes it. Use `/flock shepherd`
  to inspect the result and `/flock shepherd off` to turn it off.

- `/dock server` shares the current saved conversation with approved Agent Mesh
  peers, and `/dock client` connects to one. Only `/dock send` queues a remote
  prompt, and both sides must allow it. Release binaries include it. A Cargo
  build needs `--features mesh` (#3928).

- On Unix, `/venv` lists Python virtual environments. `/venv use <path>` selects
  one for the session and `/venv off` removes it (#3978).

- `session_interpreters` under `[tui.permissions]` lets the terminal offer a
  session approval for the interpreters you name. The default list is empty, and
  the web never offers it (#3972, #3974).

- `/vi`, `/emacs` and `/nano` switch the editor keys again, from the next prompt
  until the session ends. They used to print a pointer to `/settings edit-mode`
  (#3660).

- `guidance/publication.md` in the operator configuration directory replaces the
  built-in publication advice for the parent agent (#3983).

- `newt headless --mcp` connects the MCP servers you configured to a headless
  run. It is off by default and grants nothing on its own. A tool call without
  a grant is refused and the tool does not run (#4004).

- `newt headless --mcp-grant <server__tool>` lets that run call one MCP tool,
  named exactly. Repeat the flag for each tool. A name that no connected server
  offers stops the launch (#4006).

### Changed

- A configured model that the server no longer lists is not replaced with
  another one. Newt names the missing model and opens the `/model` picker, or
  refuses the turn when nobody can answer (#3503).

- A completed plan leaves the progress panel and becomes one collapsed
  **Completed plan** entry in the transcript (#3965).

- `newt_core::{mcp, mcp_catalog, mcp_probe}` are gone, with no re-export. Import
  the same modules from `newt_mcp_config` (#3932).
- Terminal capabilities, widths and frames are their own crate, `newt-tty`, and
  the pure OCAP verification and disclosure types are in `newt-ocap`. The
  `newt_core::tty` and `newt_core::ocap` paths still work (#3932).
- In `newt-skills`, `UserTool.parameters` is now a `yaml_serde::Value` and
  `SkillError::Yaml` holds a `yaml_serde::Error`. Both were `serde_yaml` types
  (#3932).

### Fixed

- A Plan turn can now record and clear session notes with `state_set` and
  `state_clear`. The planner used to see only `state_get` even when the turn
  instructions asked it to save a decision (#3440).

- A command addressed to another pane, host or person is no longer a required
  check for this workspace (#3577).

- `--backend-model` now takes precedence over the saved model in `settings.toml`
  when starting or resuming a conversation.

- An identical `grep` or `find` over a directory no longer walks it again while
  nothing has changed. The model is pointed at the earlier result (#3677).

- `/ocap audit` lists the grants saved with `/permissions save` for this
  workspace and can remove one without touching the others (#3700).

- Compaction on the Ollama backend keeps each tool call with its results.
  Strict models rejected the next request when the calls were removed (#3501).

- A context overflow reported by llama.cpp now compresses the conversation and
  retries. It used to end the turn (#3658).

- An empty reply while the plan has steps left gets the unfinished-plan nudge.
  It used to stop an unattended session (#3652).

- **Allow permanently** under `--config <file>` is saved where start-up reads it.
  The grant used to be gone at the next start, and saving it dropped your deny
  and ask rules for the rest of the session (#3699).

- The parse check after an edit no longer reports a valid attribute, such as
  `#[cfg]` on a struct-pattern field, as a syntax error (#3701).

- A plan you decline or leave unanswered is reported to Herdr as `blocked` until
  you settle it, and queued flock tasks wait. The session used to look idle and
  take the next task (#3674).

- `newt code .` without saved workspace profiles no longer fails because the
  worker's write grant is a relative path (#3927).

- A build command with `timeout_secs` and trimmed output, such as
  `cargo check 2>&1 | tail -20`, stays on the confined build path and keeps its
  exit status (#3966).

- A pause you asked for after a finished step is no longer mistaken for a missing
  plan update (#3967).

- `newt headless` without `--context-window` now asks the server for the model's
  window, as the TUI does, and applies a configured `num_ctx`. It used to
  compact early on models with a large window (#3501).

- A request refused as too large, with no window named in the error, no longer
  lowers the context ceiling for the rest of the turn. The working budget drops
  and each accepted request raises it again. This covers the Ollama, OpenAI
  Chat and Anthropic backends (#4000). The Responses backend is unchanged
  (#4010).

- When a `read_file` page does not fit, the second notice in a row for the same
  file says that reading again will not help. It used to ask for the same read
  again (#4007).

- Shell output from before Newt started stays in the terminal's own scrollback
  when the window is resized. It could appear under the banner (#3998).

- A saved write approval for a folder that no longer exists does not stop a Git
  commit. The terminal offers a review of saved approvals when it finds one, or
  when the same call is denied twice (#3999).

- The resume command printed on exit names the Git branch the conversation was
  started on (#4001).

- Clicking a spill marker that has scrolled into history opens its output, and
  `/spill open` accepts the handle with its brackets (#4002).

- With OCAP off, a `git commit` run through host Git keeps Newt's authorship
  (#4005).

- `newt mcp`, `newt-mcp-server` and `newt-mcp-data` send no reply to a JSON-RPC
  notification. They used to answer `notifications/initialized` with a
  `Method not found` error (#4013).

### Moved to 0.9.2

- Progress on a running summary, cancelling it with a queued message, and the
  refusal fix for the Responses backend (#4010).
- The rest of the self-verify work on commands addressed elsewhere (#3577).
- A nudge to add `Co-authored-by` lines outside harness-managed commits (#3520).
- `newt headless --grants` and `--require-fence` (#4019), building without
  agent-bridle (#4018), `TurnDriverConfig::host_output` (#4020) and the `bash`
  options of the carried Brush (#4024). They merged after the release commit and
  are listed under Unreleased.

## [0.9.0] — 2026-12-29

### Approve one change and check the result

Review the file a member can edit and the command that will check its
work. Dismiss the request to come back to it later. After the task,
reopen the result to inspect the diff, check status and review. In the
[release rehearsal](https://github.com/Gilamonster-Foundation/newt-agent/blob/v0.9.0/docs/releases/0.9.0.md),
only the approved parser edit landed, and only after its check passed.

- **Terminal.** Docked is the default on capable terminals. Scroll back
  and click an older prompt to expand it. Choose the experimental Framed
  view if you want a fixed header.
- **Plans.** Shepherd runs plans by default. Use `/flock` for members.
  Before upgrading, review the [migration guide](https://github.com/Gilamonster-Foundation/newt-agent/blob/v0.9.0/docs/guide/flock.md)
  for the removed crew settings and headless contract v3.
- **Tools.** Newt uses Agent Bridle 0.8.0. The release archives include
  a native Brush command for Linux, macOS and Windows. Confined Windows
  commands still use the restricted shell.

### Terminal fixes and `cargo install`

The prebuilt binaries include three fixes to crossterm, the terminal library newt uses. A crates.io install builds stock crossterm 0.28.1 without them. There, newt can hang at startup or when a panel opens if terminal input keeps failing, a keypress or resize can go unnoticed until the next one, and the prompt's position after a resize is estimated instead of measured.

To build from source with the fixes, install from the tag:

```sh
cargo install --git https://github.com/Gilamonster-Foundation/newt-agent --tag v0.9.0 --locked newt-agent
```

### Added

- Run `tools/brush` on Linux and macOS or `tools/brush.exe` on Windows
  to use the [bundled shell and commands](https://github.com/Gilamonster-Foundation/newt-agent/blob/v0.9.0/crates/newt-carried-tools/README.md).
  In confined sessions on Linux and macOS, `bash script.sh` and
  `bash -c 'commands'` now run inside Brush with the existing grants.
  Explicit interpreter paths keep their approval checks. Confined Windows
  commands still use the restricted shell.

- **`/herdr approve`** (#3548, #3573). Answer other agents' approval prompts in your Herdr
  panes within a grant you confirm. Use `/herdr approve reads local-writes all for 2h`,
  or describe it in words and confirm the grant the model drafts. A background
  watcher answers only prompts the grant covers; unrecognised prompts, remote
  writes you did not grant, and destructive, credential and privilege actions
  always wait for you (`/herdr audit held`, `/herdr approve yes N` answers one once).
  The model never approves a live prompt: a deterministic classifier in
  `newt_core::approve` decides, and pane text cannot change the grant. The
  watcher lives and dies with the session. `/herdr audit` shows the grant,
  waiting prompts and recent decisions by pane. `/herdr approve off` stops the watcher.
  The RichTUI shows a dock under the prompt (a summary row and one pulsing row
  per watched pane), and every decision is appended, redacted, as a chained journal line to
  `approve-ledger.jsonl` in the newt config directory (mode 0600).
- Use `/mcp auth` or `/auth` to pick an MCP server for browser sign-in.
  Choose all to work through servers one at a time. Signing in connects a
  server; in the RichTUI its tools stay hidden from the model until you grant
  it model access (see Changed).

- **DevOps runbook engine, part 1** (#3547). In DevOps mode the model gets
  `devops_read_pane` (no arguments, cannot type) and `runbook` (list, read and
  save runbooks under `.newt/runbooks/`, through the governed file tools).
  An operator-configured `[runbook] dir` inside a Git worktree requires
  `allow_git_worktree = true`. A new `[runbook.tools]` table names the MCP
  tools the model may use for triage and
  gives each a level: `read` runs unprompted, `ask` prompts on every call and is
  never remembered or skipped by full access. A tool not listed is not shown and
  is refused. The table is control-plane: a project config cannot set it.
- **DevOps runbook setup, metrics and notify** (#3547). `/devops runbook setup`
  lists the tools your connected MCP servers offer as a numbered list, proposes a
  default for each (lookups and metrics queries Read, anything that sends
  outward Ask first, everything else Off), lets you change them with `N=read`,
  `N=ask` or `N=off`, tries one with `test N` (a server that needs sign-in says
  so), and saves `[runbook.tools]`. A tool whose name sends outward (send, post,
  notify, reply, publish, broadcast) is never above Ask first, even if the file
  says `read`. An Ask first call shows you exactly what would leave the machine,
  with secrets, network addresses, host names and home paths already removed,
  and sends that cleaned copy. Setup also pins each tool to its definition and
  its server; a pinned `read` tool whose definition or server has changed is
  asked first, with a note, until setup is run again, and a level written by
  hand has no pin and is not checked.
- `/flock new [name]` starts a confined sub-agent with the session permissions
  and tools available at launch. Later session restrictions apply to new members.
  Use `/flock` to list members and `/flock stop <name>` to stop one. To exchange
  messages, press Ctrl+Space then A and select a member with Enter. Ctrl+Space
  then M returns to the main conversation.
- **Shepherd mode** (#3370). `/flock shepherd on|off` (default `off`,
  `[tui] shepherd`) decides who implements an approved plan. Under `on` the
  planner keeps its read-only clamp and the harness hands each open plan step to a fresh **coder** in its
  own worktree, runs the step's acceptance command, and hands the diff and the
  exit codes to a fresh read-only **reviewer**. A step that lands writes where
  it landed under that step in the plan the planner sees; the planner is handed
  a bounded, harness-written turn only when a step is blocked or out of
  attempts. Turning the setting off stops a run at the next step boundary. Each
  attempt is recorded as a chained trial in `shepherd-trials.jsonl`. A member
  is a `newt headless` process on a new hidden member lane whose authority is
  met with the session's and the role's.
- A shepherd run that lands every step now leaves a worktree on its branch
  and records it as the session's task worktree, so the session can push the
  branch, open one pull request, read its checks and merge from it. A run
  that stops with steps landed leaves one at its tip for the planner to read
  (not to publish from). `[tui] shepherd_worktree = false` turns it off.
- What a shepherd step lands is what was judged. The repository's formatters
  run before the change is read. The round then pins the change as a git tree,
  runs the acceptance commands and the reviewer on it, and commits that tree:
  nothing written to the worktree afterwards can reach the commit, and a
  change that differs once the commands or the reviewer have run stops the
  step. The trial records the tree. The host's git commands name the
  worktree's git directory themselves and do not follow the `.git` file
  inside the worktree, which a step's own code can rewrite.
- A reviewer's verdict comes only from an executed `submit_verdict` call;
  its reply text is never read for one, so no quoted or fenced
  `VERDICT: complete` can approve a step. Exactly one executed call is the
  verdict. Two or more stop the step and hand their reasons to the planner;
  none gets one re-ask, then stops the step, whether or not the reviewer role
  declares the verdict gate. A call whose arguments are not a single JSON
  object (a string holding one counts, but is never decoded twice) or carry an
  unknown verdict word is rejected and is not a verdict; a repeated key is
  decided by the wire's JSON decoding, the same on every wire. Only a
  reviewer's turn is offered the tool: to any other session it is an unknown
  tool. A reviewer that did not finish gave no verdict.
  A coder that did not finish is replaced without its change being judged,
  and a change that was sent back is not judged again until it changes.
- A run approved after one stopped continues it: its first step starts from
  the last commit the stopped run landed, unless the checkout already holds
  that commit, and what is left of a part-landed plan goes to members even
  when it is one step. A run never switches the checkout, so by itself the
  checkout does not hold what members landed. A step members landed stays
  done when the planner sends the plan again. The stopped run is forgotten
  with its conversation (`/new`, a tab switch, `/resume`) and on an explicit
  `/mode` choice.
- Stopping a run reaches whatever it is doing. An acceptance command has the
  member deadline and ends when the run is stopped; a stop during one starts
  no reviewer and lands nothing, and no member starts once a run is halted. A
  member is asked to end before it is killed:
  it cancels its turn, which ends the tool processes it started, and one still
  running ten seconds later is killed with its process group. On a plain
  terminal, Ctrl-C stops a CLI plan run through the same path, so its
  trials are still written.
- `newt plan <file> --execute` assigns a coder and reviewer to each leaf
  when you run a plan from a terminal.
  A seat that names no backend runs the backend the command selects
  (`NEWT_PROVIDER`, `default_backend` or its `--backend-*` flags), on an
  exported `NEWT_DGX_MODEL` or that backend's own model. A selection
  `newt headless` refuses, or one with no model, stops the command before any
  member starts; each member resolves the backend's card itself.
- `update_plan` accepts an optional `verify` command per step. The plan block shows a step's
  command under it, and a step keeps its command and its result when the model
  re-sends the plan.
- When members will carry out a plan, the approval question is preceded by the
  steps' acceptance commands, quoted. A person's yes approves those commands
  by name: the harness runs them on the build lane the session's own builds
  use (the operator's admitted toolchains, the step's worktree as the only
  place they may write), without network, even when the session's exec scope
  does not name them. They are never run by a member and add nothing to a
  member's authority. An automatic approval
  (`/mode full-auto`) approves no command; a step's command then runs only if
  the session's exec scope permits it.
- Shepherd roles are role profiles, `shepherd-coder.md` and
  `shepherd-reviewer.md`, shipped inside `newt-core` and each replaceable by a
  file of the same name in the operator's personas directory, with its own
  `backend`, and a `model` on it or not. Neither shipped role holds network,
  whatever the session holds: a member works unattended. It is one line of
  each role file (`[caveats] net = "none"`), so a role file of your own
  decides otherwise.
- **A backend and model per shepherd seat** (#3370).
  `/settings shepherd-coder` and `/settings shepherd-reviewer` take
  `backend=<name>`, with `model=<id>` or without (`reset` releases the seat),
  and `[tui] shepherd_coder` / `shepherd_reviewer` hold the durable form. A
  seat that names nothing runs on the backend and model the session is
  running when the run starts, however it chose them (`/backends`, `/model`,
  the model it adopted, the wire-kind row, the Codex `OPENAI_*` environment or
  the `--backend-*` flags). A member resolves the config the session did, so
  a backend the session chose from the config is told by name, with the
  session's model, wire kind and API, and the session's own `--backend-*`
  flags where they shaped it; its endpoint, key source and card are read from
  the config. A backend the config does not declare is told by its endpoint,
  with its key named by the variable it is read from, never the key itself.
  A seat on its own backend is told it the same way, with the session's flags
  where they shaped it. Members are not offered while such a seat follows a
  session with no model of its own, whose backend a member would know by a
  name the config gives another backend, or whose undeclared endpoint carries
  a credential in its userinfo or a query value the redactor hides; nor while
  the session's flags name no backend and say more than a model, or bind a
  card to another model than the member's. A seat on its own backend uses
  that backend's model unless it names one. A
  model is named with its backend: the session can move to a backend that
  does not serve a seat's model, so a seat never takes one from the session
  and the other from its setting. A backend the config does not define, or a
  model named with no backend, is refused when set, and members are not
  offered while a seat names one. Each trial already records the model every
  member ran on, so pairings can be compared on your own work.
- **A picker for each shepherd seat** (#3370). On a terminal,
  `/settings shepherd-coder` or `/settings shepherd-reviewer` alone lists
  `session` (what the session runs) and each configured backend a member can
  run, then the models the chosen backend serves, without load or unload.
  Enter on a seat's row in `/settings` opens it once `/settings` closes. When
  the models cannot be listed, type a model id, or press Enter for the
  backend's own model when it declares one. A pick a member could not start
  on, as a run would settle it now, is refused and the seat left as it was.
  `session` can also be typed, in any case: it follows the session's backend
  and model over `[tui]` and the role file until `reset`. A pick lasts for
  this session and is receipted like any `/settings` change; a seat with
  nothing set shows `role file`. The durable form is `[tui]`'s entry, which
  has no `session`: a seat follows the session there by naming nothing.
- **A shepherd run reports itself** (#3370). Each step outcome is a committed
  line (`✓ step 2 of 3 landed on … @ sha`, `step 2 of 3: attempt 1 of 3 not
  accepted: why`, `✗ step 2 of 3 stopped: why`). The `main` row says what the
  run is doing (`1 of 3 landed · step 2: attempt 1 of 3`). `main` takes no turn
  while sub-agents run, so anything typed then is answered at once by the
  harness with where each step stands, and is held for `main` until the run
  ends. No model writes any of it.
- A coder's brief carries what the harness already holds about the plan: the
  step's place in it, the plan's selected source file, and the other steps,
  marked as not its work. Planners write steps as titles even when told to
  name files; the coder no longer starts by rediscovering the plan.
- **A move that only copies is sent back** (#3370). Asked to move code out
  of a large file, coders wrote it into a new file and left it where it was
  (`+52 −0`, `+142 −0`). The step's check passed, because a new file nothing
  declares is never built, and the reviewer approved. The harness now reads
  it from the change: code the change adds that still stands, unchanged, in
  another file of the tree it would land, found by a search of that tree. A
  step that says it moves code (`move`, `extract`, `split`, `relocate`) is
  sent back before its commands run, and the next coder is told which file
  still holds the code and at which lines. For any other step the reviewer
  is shown it. The coder's and reviewer's roles now say a move deletes the
  code where it was, and that a new file is built only once its parent
  declares it.
- **A working sub-agent shows that it is working** (#3370, #3334). A member
  reports to its shepherd as it goes: a request waiting on the model, the
  model's reasoning, reply or tool call arriving, a command's output. Its row's `○` is
  lit each time a report arrives, in two colours that take turns, and fades
  when they stop, so a member streaming its reply strobes and a stalled one
  goes still; nothing animates on a clock. The row says what the member is
  doing (`waiting for the model`, `the model is thinking`, `the model is
  writing`, `the model is writing a tool call`, or the tool it is running),
  how much the model has sent (`3.4k chars`: reasoning, reply and tool
  calls; the token count is known only at the end, and `↓ 0` no longer
  stands in for it), and `quiet
  45s` once nothing has arrived for fifteen seconds. Enter on a member opens
  a view that is kept current while it is open: its log, then what is
  arriving now under a heading that says whose words they are, following
  the end unless the reader scrolls up. The model's words arrive as it
  writes them on the chat-completions and Anthropic wires. An Ollama or
  Responses reply arrives whole, so there the row says `waiting for the
  model` until the reply has been written. An error reply, such as a backend
  still loading its model, is not counted as the model at work. A backend
  that declares a leading reasoning block (`emits_leading_reasoning`) has
  that block shown as reasoning as it arrives, as the loop reads it.
- **Sub-agent list under the prompt** (#3334), on the rich surface: `main` and
  one row per sub-agent that is still working, with the model it runs on, a
  harness-written activity line, elapsed time and tokens. A sub-agent that has
  ended leaves the list; the line that says it ended names where its log was
  kept (`F4 inspect · /spill open [id]`). The list keeps one height for the
  whole run and is gone when the run ends. Down from the prompt's last row, or
  `prefix a`, gives the list the keys (Enter shows what a sub-agent was
  asked, its tool calls and its closing message, read-only; `x` stops it, `X`
  stops all, Up from `main` or Esc returns), and `prefix k` stops all
  from the prompt. While sub-agents exist the prompt's hint names the key. The list is absent with no sub-agents and is one line on a
  short terminal. A plain or piped surface gets one committed line when a
  sub-agent starts and one when it ends.
- **Guided toolchain admission** (#3371). `newt toolchain check` lists the
  programs a repository's build launches that the confined build lane cannot,
  found the way a build finds them: admitted toolchains first.
  `newt toolchain admit [program|dir]` (with no name: each program the
  repository's build needs that the lane cannot launch) copies the toolchain into a curated
  directory, pins it by its `newt caps digest` tree id, adds it to
  `ocap/toolchains.toml` (after the approved roots, or in `--replace <root>`'s
  place) and hands off to the existing signing step. The policy is written
  once, already signed. `newt doctor` names the command when a build program
  is outside the lane's read set. Setup offers the admission for each such
  program and runs it on an explicit yes; before the operator key exists it
  names the command to run after the first session. Tooling packs may
  declare `programs`; a built-in `node` pack names `node` and `npm` and adds no
  phase command.

### Changed

- **Shepherd runs CLI plans by default** (#3584, #3833).
  [Migration guide](https://github.com/Gilamonster-Foundation/newt-agent/blob/v0.9.0/docs/guide/flock.md). `newt plan <file>` still previews.
  Use `--execute` to approve a file and its checks. `--one-shot` on a file or
  `--goal` uses `--locked-verify`, the configured check or a project check.
  `--shepherd` remains a no-op for one release. Unchanged steps can pass.
- **Member commands and permissions.** Replace `newt crew` with `newt plan`.
  Use `/flock` in place of `/crew` and old `/team` guidance. Use
  `/flock shepherd on` for approved multi-step chat plans. Remove `NEWT_TEAM`.
  The `crew` and `compose_roster` tools have no model-callable replacements.
  `--obsessive` and `/psyche obsessive` set cognition and tenacity only.
- **Settings require manual migration.** Review restrictions before removing
  `[crew]`, `[crews.<name>]`, `crews/*.toml` or persona `crew` flags.
  Newt rejects these settings and points to member roles and permissions.
  Replace `newt crew --edit` with the coder and reviewer controls in
  `/settings`. Use `[tui]` for `shepherd_coder`, `shepherd_reviewer` and
  `shepherd_check`. Rename `NEWT_CREW_NORMALIZE` to `NEWT_FLOCK_NORMALIZE`.
- **Headless contract v3.** Read `effective_config.flock` and
  `receipt.features.flock` in place of the v1/v2 `crew` fields.
  `--require-feature flock` replaces `--require-feature crew` and stops
  before inference because headless has no member launcher.
- **Plan results and attribution.** Grade the final `flock/*` branch in
  place of `crew/*`. Steps use `shepherd/*`. Evaluation mode `crew` becomes
  `flock` and `/crew-autopsy` becomes `/flock-autopsy`. Member trailers use
  `(flock v…)` in place of `(crew v…)`. The shared interface is
  `FlockRunner` in place of `CrewRunner`. The `newt-scheduler` crate is retired.
- **MCP servers start with model access Off in the RichTUI** (#3589). A
  registration without a saved grant connects, but its tools stay hidden from
  the model until you grant access: choose Session or Always in `/mcp auth`,
  run `/mcp on <name>` for this session, or set `model_access = true` in the
  file that holds the server. Servers configured before this change have no
  saved grant, so each starts Off until you grant it. Signing in no longer
  enables a disabled registration. Lean, piped, headless and ACP sessions
  still expose every enabled server.
- **The model writes the clarification** (#3534). When a request leaves a
  decision open, the side call that reads it now words the question and
  offers two to four answers; the dialog lists them to pick from (↑↓ and
  Enter, Space to tick several, an option's number, or a typed answer with no
  ordinal). A sentence that already states its choice is no longer asked back:
  it is locked as a stated assumption, with `/undo-lock` to reopen. Decisions
  are asked one at a time and an answer locks the one it names, where every
  ordinal used to be required in one reply.
- Esc, an empty line, `/discuss` and the dialog's last row leave a pending
  decision open and return to chat. Esc used to reopen the same dialog, and
  `/discuss` ran one side call and reopened it. After `/discuss` the model
  talks the choice through and is told not to make it.
- The model is told what each decision settled. A reply such as `1` reached
  it as that bare text and nothing else.
- **`/flock shepherd on|off`** (#3370) replaces `/settings shepherd off|ask|on`.
  Shepherding is off by default; while it is off, the approval question says
  what shepherding is whenever turning it on would shepherd that plan.
  `/flock shepherd on|off`, typed in the approval's discussion field, asks about
  the same plan again at once; at the chat prompt it only changes the setting. The
  `ask` state and its `shepherd` answer are gone: a config or `NEWT_SHEPHERD`
  value of `ask` reads as `off`. `/psyche` shows the state, and its rich panel toggles it.

- With `[tui] mouse_viewport` on, the cockpit selects text itself (#3474).
  A drag over the transcript on the screen highlights a selection, and the
  release copies its plain text: through `pbcopy` in a local macOS session,
  and through OSC 52 elsewhere and over SSH. As the pointer moves, the
  excerpt a click would fold or unfold is highlighted. A click now acts on
  release, so a press that becomes a drag folds nothing.
- `[tui] mouse_viewport` defaults to **on**: a click folds or unfolds a spill
  excerpt, the excerpt under the pointer is highlighted, and a drag selects
  and copies text inside the cockpit. Set `mouse_viewport = false` under
  `[tui]`, or start newt with `NEWT_MOUSE=0`, to give the mouse back to the
  terminal. In Rich, wheel up outside an open result to browse recent rows.
  Press End or Esc to return to the draft. Alt+wheel up gives the terminal
  control of older history. Press Right at the prompt to restore clicks.
- The workspace version is 0.9.0. Two independent packages move to 0.1.1.
  `agent-toolchain` adds commit attribution hooks and `newt-carried-tools`
  adds `date`.
- A spill excerpt still on the screen unfolds where it sits, into a scrolling
  window with a scrollbar, and folds back to the same rows. F4 unfolds and
  focuses the newest one: ↑↓ and PgUp/PgDn scroll it, Tab and Shift+Tab move to
  another excerpt on the screen, Space or a second F4 folds it, Esc returns to
  the prompt. With `[tui] mouse_viewport` on, a click folds or unfolds an
  excerpt and the wheel scrolls an open one. The window's state machine is
  `newtui`'s `fold_list` component.
- F4 no longer opens the full-screen list of spills (#3023): it is the in-place
  unfold above. An excerpt that has scrolled into the terminal's history is
  reopened with `/spill open <id>`, and its marker now reads
  `F4 unfolds · /spill open [id]`.

- `newt-core`'s three agent-bridle dependencies are optional behind its default-on
  `confine` feature (#3160). Without it, core's selected normal/build closure contains
  no agent-bridle-core, agent-bridle-tool-shell or agent-bridle facade; small leaf
  crates may be shared. External `default-features = false` consumers must
  enable `confine` explicitly to retain the backend. Repository consumers still
  take core defaults; this does not make a bridle-free `newt` binary.

- `newt-mcp-client` has a `confine` feature, on by default (#3160). Without it the crate names
  no direct agent-bridle facade dependency: stdio servers are spawned advisory (environment scrubbed, inherited
  descriptors denied on Unix, no OS sandbox, `SandboxKind::None`, refused for a
  workspace-protected session) and HTTP uses the DNS-pinned client alone, so no loopback
  egress proxy is started. A default build behaves as before; only the wording of the
  advisory warning on Windows changes.
- `newt_mcp_client::SandboxKind` is `newt_core::sandbox_seam::SandboxKind`, a newt-core enum
  with bridle's six variant names; it was `agent_bridle::SandboxKind`, with no alias (#3160).
  Its variant names and `Debug` text are unchanged; it has no `Default`, `Serialize` or
  `Deserialize`.
- `newt_core::confined_exec::ConfinedOutput::sandbox_kind` is
  `newt_core::sandbox_seam::SandboxKind`, a newt-core enum with bridle's six variant names; it
  was `agent_bridle::SandboxKind`, with no alias. Convert with `SandboxKind::from` (#3160).
- `newt-mcp-server` has a `confine` feature, on by default (#3160). Without it the crate names
  no agent-bridle crate: `shell_run` and `web_fetch`, the two tools it dispatches through
  agent-bridle's registry, are neither listed nor dispatched (a call gets `unknown tool`), and
  the startup banner names the file and git tools. A default build behaves as before.
- `web_fetch` runs through `newt_core::web_fetch` (`fetch`, `WebFetchError`), a copy of
  agent-bridle-tool-web 0.8.0-rc.7, instead of agent-bridle's `WebFetchTool` (#3160). Its
  requests send the user agent `newt-agent/<version>` where they sent
  `agent-bridle-web/<version>`; its refusals keep their text.
- `newt_core::workspace_protection::WorkspaceProtection::validate_with_sandbox_policy` is
  renamed `validate_with_sandbox_roots` and takes `newt_core::sandbox_seam::SandboxRoots`,
  with no alias (#3160). Convert a launcher's policy with `SandboxRoots::from(&policy)`.
- The policy layer is its own crate, `newt-policy` (#3160). `newt_core::{caveats, danger, fs_aliases, netguard, paths, permission_challenge, permissions, posture}` are gone, with no re-export, and so are the crate-root names taken from `caveats` and `permissions` (`PermissionGate`, `DenialKind`, `CaveatsExt`, `permits_path` and the rest); import them from `newt_policy`, which supersedes the `newt_core::permissions` and `newt_core::caveats` paths named in the entries below. `CaveatProfile`, `ScopeSpec`, `ScopeKeyword` and `NamedPermissionPreset` moved from `newt_core::role_profile` to `newt_policy::preset`, and `ModeConfig` from `newt_core::config` to `newt_policy::posture`. `posture::build_posture` takes the `[modes]` and `[permission_presets]` tables instead of `&Config`, and its skill loader may return any `Display` error. `git_caveats` and `redact` stay in `newt-core`.
- The tier router is its own crate, `newt-router`. `newt_core::router` (with `router::Classification`), `newt_core::Router` and `newt_core::Tier` are gone, with no re-export; import them from `newt_router` (#2234).
- The descriptor guard uses `agent-bridle-fdguard` 0.8.0 from crates.io.
  `newt_core::fs_cap::WorkspaceDir::from_granted_root` takes
  `agent_bridle_fdguard::GrantedRoot`. Builds without `confine` may share
  leaf crates but exclude the Bridle facade, core and shell.
- The confined steps of the staging broker are a child module, `newt_core::git_staging::confined`
  (#3160): `newt_core::git_staging::{confined_fetch, confined_git, run_confined_git}` are gone,
  with no re-export; use `newt_core::git_staging::confined::` instead. They behave as before.
- The permission gate moves out of `agentic`: `newt_core::agentic::{PermissionGate, PermissionRequest, PermissionDecision, PermissionRecord, PermissionAction, HumanQuestionOutcome, DenialKind, ChoiceSpec, PersistentDenial, Verdict, widen_caveats, append_denial, load_denials, BOUND_REASON_PREFIX}` are gone, with no re-export. Use `newt_core::permissions::`; the crate-root names (`newt_core::PermissionGate` and the rest that had one) are unchanged (#3140).
- `newt_core::store::Verdict` is gone; the enum now lives beside `PermissionAction`, and `newt_core::Verdict` is unchanged (#3140).
- `newt_core::caveats::apply_cli_fs_grants` and `newt_core::git_hardening::OwnGitGrant` are gone, with no re-export. Use `newt_core::git_hardening::apply_cli_fs_grants` and `newt_core::caveats::OwnGitGrant`; `caveats::apply_cli_fs_grants_with` takes the git-metadata discovery as a parameter (#3140).
- The boxed free-text question (`request_user_input`, for one) says each thing once (#3119).
  Its border names it, one legend lists the keys, and the question appears in the dialog and
  then once in the transcript, no longer on the tool-call line too. Its rows follow the
  theme. A question longer than the box shows a line range, a scrollbar and, in its legend,
  the keys that scroll. A headless run with no operator no longer prints the question text.
- A debug build writes most of its debug info to `.dwo` files beside the objects, once per
  crate, and no longer copies it into every executable (`split-debuginfo = "unpacked"` in
  `[profile.dev]`). On a 16-core Linux machine a cold build of every test target went from
  499 s to about 200 s, and `target/` from 62 GB to 22 GB. A backtrace keeps file and line. A
  debugger finds the `.dwo` files while `target/` stays where it was built. Windows builds
  produce the same output as before.
- `newt_core::confined_exec::CgroupHandle` (Linux) is no longer public; it had no public
  constructor or method. The executor moved to a private child module of `confined_exec`,
  and `ConstrainedExecutor`, `kernel_fs_fence_available`, `net_guard_available` and
  `cgroup_subtree_kill_available` are re-exported where they were (#3160).
- `newt_core::confined_exec::BACKEND_COMPILED` says whether newt-core was built with its
  `confine` feature, which is on by default. Without it `ConstrainedExecutor::run` and
  `run_async` refuse every call with `ExecRefused::ConfinementUnenforceable`, and the three
  fence probes report no fence (#3160). A default build behaves as before.

### Fixed

- When a model gets stuck repeating a promise to call a tool, Newt can
  interrupt the stream and retry without replaying the loop. Resuming an
  affected conversation keeps the original transcript and leaves the
  looping reply out of the model's context.
- Markdown tables in chat word-wrap cells that do not fit, instead of cutting
  them off with `…`.
- `just clean` no longer needs the sccache cache. It runs `cargo clean` without the
  `RUSTC_WRAPPER`, so an unreachable cache or rejected credentials cannot block it. Before,
  `just clean` failed whenever the sccache probe failed, and Cargo 1.99 also stored the failed
  `rustc -vV` probe in `target/.rustc_info.json` and replayed the error on every later command
  in that project.
  If a build still shows a stale sccache error, delete `target/.rustc_info.json`.
- Previously, the published `newt-core` required code available only in
  the workspace, and the Python source distribution referred to missing
  paths (#3163). Release checks now hold both source uploads for a local
  path patch. A Git patch needs an approved revision and a successful
  build of affected crates without the patch.
- On a llama.cpp router, newt took the training context the router lists in
  `/v1/models` as the model's context window. So a long session overran the
  window the server runs and failed with a 400. Newt now also asks `/props`
  for the model and keeps the smaller window (#3659).
- The session showed nothing while the harness asked the model whether a
  flagged sentence needed your input, or which decision an answer without a
  number was about. On a slow backend that looked like a hang. A spinner now
  says what is happening for as long as the call runs, and tools that watch the
  session (herdr) see it as busy (#3546).
- `newt auth` could not sign in to a server whose authorization server only
  accepts a fixed callback path. Newt registers a callback path of its own per
  issuer, the browser answered `redirect_uri not allowed for this client`, and
  newt kept waiting for a callback that could never arrive. A server entry may
  set `oauth_callback_path` (for example `"/callback"`) to register that path
  instead. It applies to dynamic registration only, and it gives up the
  per-issuer separation that guards against a mix-up (RFC 9700 §4.4) when the
  server does not advertise `iss` support (RFC 9207), so only newt's own
  configuration can set it (`mcp.toml`, or the user's `config.toml`): a
  borrowed Claude or Codex config cannot, a catalog entry that sets it is
  refused at install, an import that would move the endpoint of an entry that
  sets it is refused instead of sending it to the new endpoint, and an import
  that supplies a static client ID is refused for an entry that pins it. A
  saved client is reused only while its redirect still suits the setting:
  adding it registers a client for that path, and removing it registers a new
  one again unless the server advertises `iss` support, in which case the
  saved client keeps serving. The login says which setting to try, and says so
  when one is in force. Unset keeps the per-issuer default (#3491).
- `newt auth` could never sign in to an MCP server behind a gateway whose
  protected-resource metadata advertises a `resource` other than the URL
  newt dials, and every such server then started as `HTTP 401`. The check that
  refuses a mismatch is right (RFC 9728 uses exact identity, and it is what
  stops a server naming someone else's resource), but the refusal gave the
  operator nothing to do. It now names both identifiers, the metadata URL and
  the remedies. A server entry may set `oauth_resource` to approve the
  advertised identifier: newt still dials `url`, accepts the metadata only
  when its `resource` equals that value exactly, and asks the authorization
  server for it (RFC 8707), at login and on every refresh. The saved login
  stays bound to the URL newt dials, so editing `url` still withholds it. Only
  newt's own configuration can set it (`mcp.toml`, or the user's `config.toml`):
  a borrowed Claude or Codex config cannot, an entry from a project file (an
  ambient `./newt.toml` or a project `.newt/config.toml`) is never admitted for
  login, and a catalog entry that sets it is refused at install. A saved
  approval keeps applying to refresh until the next login replaces it.
  Unset keeps the strict default (#3489).
- An acceptance command that gave no exit code (refused before it ran, its
  runner failed, or it was killed) was treated as a failed check, so the coder
  was sent back to fix something no coder could, to the retry limit. The step
  now stops after that one run and says the command could not be run.
- A coder whose backend refused its request, as with a 404 for a model the
  backend does not serve, was replaced, so the step spent every attempt on the
  same refusal. A coder refused before it called any tool, with a
  client-error status the retry policy treats as final (not a 408, a 429 or a
  context overflow), now stops its step at once, naming what the seat is set
  to and the error. A coder that failed any other way, or that the host ended
  at its deadline, is still replaced (#3370).
- Shepherd members were offered, and `newt plan --execute --shepherd` started,
  on a host with no kernel fence (Windows today), where every acceptance
  command is refused. Members are not offered there and the command says why.
  `newt toolchain check`, `newt toolchain admit` and `newt doctor` no longer
  call every build program missing on such a host: they say it has no
  confined build lane.
- The end-of-run notice and each landed step's result in the plan now say the
  work is on a branch and not in the checkout, which a run never switches.
  Live, a planner told only where a step had landed read the unchanged
  checkout and planned the same step again.
- A 2.7 MB coverage profile committed by accident is removed, and
  `*.profraw` / `*.profdata` are ignored in every directory.
- A shepherd member ran the backend's configured model instead of the model
  the session had switched to with `/model`: a member is a fresh headless
  process, which does not read that choice. The session's model is now passed
  to it. Found in a live run where the planner and its coder were two models
  by accident.
- The confined crew build lane could not compile anything on macOS: its
  shared target directory was granted for writing only, and was created by the
  fenced child through a sibling the fence does not cover, so `cargo` exited
  101 with `Operation not permitted`. The lane now creates the directory first
  and may read it. Build temp files go inside it instead of into the step's
  worktree, where they entered the step's diff.
- A shepherded step's landing commit has a subject of at most 72 characters,
  with the full task as the body; a member's start line is bounded the same
  way.
- Cargo no longer rebuilds `newt-core`, and every workspace crate that depends on
  it, on each invocation when nothing changed. Its build script watched a file that
  exists only in a packaged crate, and Cargo treats a missing watched path as
  changed. The script now watches only paths that exist: `HEAD`, its reflog,
  the index, and the tracked top-level entries that decide the `-dirty` mark.

### Security

- RUSTSEC-2026-0545 and RUSTSEC-2026-0548 (zip 1.1.4, via candle-core 0.8.4) are accepted.
  candle takes zip without its AES feature, so the code -0545 names is not compiled in,
  and it never uses the `ZipStreamReader` that -0548 names.

## [0.8.6] — 2026-11-16

### Added

- `mcp_status` (#3036, #3048): a read-only tool that reports each MCP server's state
  (connected, skipped, rejected or disabled), its last error and its tool count, with
  secrets redacted. It is offered only when MCP servers are configured.
- `newt caps digest <dir> [--json]` (#3034, #3053) prints the content id of a tool tree,
  so an approval can name exact bytes. It refuses a tree holding a symlink, a hard link,
  or a fifo, socket or device, and every tree on a platform that cannot detect hard links.
- The flight recorder (`$NEWT_FLIGHT_RECORDER`) records each MCP connect and auth outcome
  on a new `mcp` axis. `ocap propose` never turns it into policy (#3037, #3049).
- `--net <host>` grants a network host for the session at launch, and may be repeated, as
  `--read` and `--write` do for paths (#3089, #3093). A granted host skips the prompt; any
  other host still asks.
- In a confined session, read-only `gh` commands run through a host-side broker (#3093):
  `gh issue view|list|status` and `gh pr view|list|status|diff|checks`. The forge and its
  API host must both be granted or approved, and every request `gh` makes is checked
  against them. Other `gh` verbs, apart from `gh pr create`, still have no network in a
  confined session (#905). The broker reads the token from `gh`'s `hosts.yml`, which must
  be inside a `--read` grant; a keyring-only login is not supported. It does not run on
  Windows.

### Changed

- newt-mesh checks peers against the operator's revocation log (agent-mesh 0.8.3, #3067).
  `newt-mesh announce` and `ask` refuse to start without `revocation.json` beside the user
  key, as `amesh` does. Docking (the newt-web hub and responder, `newt-mesh dock`) creates
  a genesis log in the state dir of an install that has none.
- The Terminal-Bench (Harbor) adapter drives the TUI instead of `newt headless` (#3070):
  `newt --disable-ocap --full-access` in tmux, with switches only `newt headless` has
  refused. The TUI writes no run trace yet (#3069).
- `git fetch` in a confined session runs through a host-side broker (#3099): the host's
  git downloads with your credentials or SSH agent, and confined copies require a
  deny-all network fence. macOS admits audited, unprivileged Seatbelt launches
  with a kernel network witness; without that fence the copy refuses before spawn
  and before downloading. It asks for the remote's
  host, so a session grant covers later fetches; SSH works where the copy fence is
  available. A failed delivery reports that repository refs or objects may have changed. With unrestricted network (`--ambient`) git
  fetches directly as before. When a host tool fails its trust check the broker steps
  aside, and a notice names the `chmod` fix.

### Fixed

- macOS: a brokered `git fetch` no longer reports the Xcode tool locator's warnings as its
  result, and says so when nothing changed (#3109). The broker runs the toolchain git that
  `/usr/bin/git` forwards to, which also removes an `xcodebuild` launch per confined call.
- `newt mcp import --force`, `newt mcp remove` and `/mcp enable|disable` act on the file
  that owns the MCP entry discovery uses. A forced import merges into that entry and keeps
  its comments and layout; it refuses before writing when a local header, env value,
  argument or OAuth client setting would follow a moved endpoint or a changed program. A
  malformed MCP file is reported by file and position instead of looking empty (#2915,
  #2979, #3062).
- `/mcp` asks for the exact-host approval ("OCAP network approval needed for <host>")
  instead of a login when an OAuth discovery hop, an authorization-server endpoint or a
  token refresh is on a host outside the network grant. A hostname that resolves to a
  private address asks for a hostname grant (#2914, #2924).
- File tools expand a leading `~` to your home directory instead of reading
  `<workspace>/~/…`. `~user` is refused, and a not-found error says where the path
  resolved (#3039, #3045).
- A window you open with a `/command` (`/settings`, `/mcp`, a form) draws on the alternate
  screen, so closing it restores the screen exactly. Prompts and clarifications the
  session raises stay inline. A long `/settings` value keeps a space before its
  annotation (#3056, #3057).
- An unmeasured resize no longer leaves blank rows above the prompt or erases output
  after a narrow (#3041, #3061).
- The `lifecycle` tool says when it picked the pyo3 pack only because the root has both
  `Cargo.toml` and `pyproject.toml`, and names the `[lifecycle]` override (#3040, #3050).
- On Windows, loading the drift cache while a save replaces its head no longer falls back
  to a rebuild (#3055).
- `git fetch`, `pull`, `clone` and `ls-remote` in a confined session ask for one command's
  network access instead of failing at the sandbox with no prompt. An approved command can
  run Git's own http(s) transport helper under a restricted exec scope (#3097).
- Dragging a pane edge no longer blanks the transcript above the prompt, and a shrink no
  longer erases the last transcript row. A pane shrunk and grown again repaints the
  transcript rows the shrink scrolled away (#3097).
- Closing the `/` command palette on a full screen returns the prompt to the bottom rows
  instead of leaving it mid-screen (#3097).
- On macOS, the headless coder's file apply (`apply_whole_files` and `apply_patch`) could
  write outside the workspace through a symlinked directory inside it. Those writes and the
  reads before them now resolve beneath the workspace root, as they already did on Linux.
  macOS refuses any path that passes through a symlink, including one that stays inside
  the workspace (#3095).
- `/model` in a confined session no longer drops other projects' saved models from
  `settings.toml`. Settings saves now hold a file lock, so concurrent saves keep each
  other's entries (#3090, #3094).
- On Windows, `git` in a confined session runs instead of being refused before it starts
  (#3108). `git status`, `git add` and `git config --get` are the commands tested. It needs
  the AppContainer launcher from agent-bridle 0.8.0-rc.7;
  `docs/guide/windows-prerequisites.md` covers the install and four known limits. Two of
  them: Git reports "dubious ownership" for a repository owned by the Administrators
  group, as an elevated process creates (#3107), and on some hosts Git cannot read its
  working directory on a second drive. Use a repository owned by your own account, on the
  system drive.
- `just install` builds without sccache when the sccache set through `RUSTC_WRAPPER`
  cannot start (#3088).

### Security

- RUSTSEC-2026-0429 (zip 1.1.4, via candle-core 0.8.4) is accepted: candle reads and
  writes zip archives in memory and never calls the affected `extract()` (#3071).
- rusqlite 0.41 bundles a SQLite with the fix for RUSTSEC-2026-0459 (#3092).
- agent-bridle 0.8.0-rc.7 brings hickory 0.26.3, clearing the open hickory advisories
  (#3096).
- quinn-udp 0.5.16 fixes RUSTSEC-2026-0538 (#3100).

## [0.8.5] — 2026-10-27

### Added

- `--ambient` (#978, #3005): the operator's login shell and full environment. Where `run_command`
  runs on the host shell it runs your login shell (`$SHELL -l -i -c`, so zsh functions,
  aliases and rc-set `PATH` work; an unset or relative `$SHELL` falls back to `/bin/sh` and
  the banner says so), and child processes and stdio MCP servers get your full environment
  (`DISPLAY`, `WAYLAND_DISPLAY`, `DBUS_SESSION_BUS_ADDRESS`, `XDG_RUNTIME_DIR` reach a
  browser launch); newt's own secrets and switches are still withheld. Alone it changes only
  that axis. Interactive `newt` / `newt code`, unix shells.
- Prompt components (#2933): `[prompt] preset` (`default` or `pi`) and
  `[prompt] components = { on = [...], off = [...] }`, with `/settings system-prompt
  components | on <id> | off <id> | preset <name>` and a `[prompt: …]` footer badge
  (#2989, #2990, #2991, #2992, #2993). `/context request` labels each piece by id.
- `/settings skills [on|off <name>]` and `[skills] off` (#3002). An off skill is left out of
  the skill index and refused by `use_skill`, postures and personas.
- `propose_config_edit` (#3004): newt proposes a `config.toml` edit as a diff; only the
  operator's `apply` writes it.
- MCP servers with a static OAuth public client id (Claude `oauth.clientId`) can log in (#3000).
- `newt auth --all` and `/mcp login-all` log in every HTTP server that needs it (#3030).
- `[context] index = "off"` (and `/settings index on|off`) skips the navigator warm-up (#3029).
- F4 opens a fold list of spills: Space toggles one in place, Enter opens the inspector (#3023).

### Changed

- `--yolo` is now everything off: `--disable-ocap --full-access --ambient`, no longer an
  alias of `--disable-ocap` (#3005). If you used `--yolo` for approvals-off alone, use
  `--disable-ocap`; `--yolo` now also lifts confinement and runs your login shell with
  your full environment, and its banner lists what is off.
- The soul is retired (#2997). `soul.md` and `[memory] soul_file` are ignored, with a
  one-time notice pointing at `[prompt] file`. The `present-findings`, `commit-attribution`
  and `three-cs` rules moved to bundled skills. `newt headless` now sends the TUI's
  component prompt (`--prompt-preset headless` keeps the bare one), so headless
  requests and eval baselines grow.
- A config that does not resolve is refused at startup instead of falling back to
  defaults (#2990).
- `--full-access` pre-approves MCP tool calls for the session (#2996).
- Spill handles are content ids: `/spill open <cid | tail>`; numeric ids are gone (#3022).
- The drift cache uses content-addressable ids and atomic per-save writes, and the
  navigator warm-up reads it (#3031).
- A turn that observed nothing gets no Observed frame; on the Rich surface the report
  folds behind `/spill` (#3010).
- agent-bridle 0.8.0-rc.6 and agent-mesh 0.7.1 / 0.8.1 (RUSTSEC-2026-0387) (#3007).
- CI and the commit-msg hook refuse placeholder commit identities such as `x@y` (#3008);
  the real-PTY tier runs when `newt-tui/src/lib.rs` changes (#3001).

### Fixed

- `run_command` under `--ambient` / `--yolo` no longer hangs: host-shell children start in
  a new session (#3025).
- A resize measures where the terminal put the prompt block instead of guessing (#3021);
  a narrow-then-widen resize no longer erases transcript rows (regression test #3044).
- Each prompt-block frame is one synchronized write, so the cursor no longer flickers
  out under a compositor (#3017).
- Closing an inline panel reclaims the rows it scrolled out, leaving no blank band (#3020).
- The navigator warm-up walk is bounded (50,000 entries) and reports itself incomplete (#3029).
- MCP: a refused OAuth bearer is recorded so `newt auth --all` and `/mcp login-all` select
  the server, and `invalid_grant` is typed (#3032); only a refused grant or a missing
  refresh token records the rejection, not a transient failure (#3035).
- `/mcp` Test, Reconnect and Login outcomes reach scrollback (#3018); the vi NORMAL hint
  no longer stacks in scrollback (#3019).
- The patched crossterm builds without warnings (#2994).

## [0.8.4] — 2026-10-22

### Added

- `/settings tools` and `/settings read-only` (#2932): choose which tools the
  model sees (checklist panel on a rich TTY, `all|pi|none|a,b,c` typed), with a
  `[tools: …]` footer segment and a `$TOOLS` prompt token. A write that a
  pinned `NEWT_CONFIG` or project overlay overrides is refused, naming the layer.
- TUI `/context request` previews the next request's system messages and tools
  without sending anything or touching the session (#2959). It resolves the
  working style and disposition as an ordinary turn would (so `/mode plan`, an
  allow list and read-only narrow the preview like the request). The report is
  labelled partial: it omits the turn-head blocks and the observed-report text.
- A system prompt you can prune by hand (#2938). `[prompt] file = "…"` (or
  `newt headless --system-prompt-file FILE`, which wins) makes that file's
  bytes the whole system message: newt builds no prompt of its own and adds no
  active-prompt card or observed-facts note behind it. A missing or empty file
  fails a headless run; the TUI says so and sends its own prompt. In the TUI,
  `/settings system-prompt edit` opens the prompt newt would send (or your
  file) in `$VISUAL`/`$EDITOR` and saves what you change; `/settings
  system-prompt <path>` and `reset` set it for the session. The footer shows
  `[prompt: <file>]` while an override is in force.

### Changed

- One file-tool implementation (#2956). The MCP server now serves newt-core's
  `read_file` / `write_file` / `edit_file` / `list_dir` / `find` / `grep`,
  with newt-core's schemas, through its governed executor under the granted
  `[caveats]` leash. Before, `code_read` / `code_edit` / `code_search` /
  `fs_list` ran unconfined `newt-tools` primitives; those tools and the
  `newt_agent.tools.read` / `edit` / `search` Python bindings are removed.
  `find` / `grep` now refuse (rather than walk) a read scope narrower than the
  workspace, and `find show_lines` no longer follows a symlink to count lines.
  MCP file tools print nothing on stdout (it is the JSON-RPC wire) and report
  refusals such as `user declined to write` as tool errors.
- Per-PR CI now compiles every test target under the feature combinations the real-resource
  tiers run (`newt-tui`: `native-permission-test`, `rich-tui`, `rich-tui,live-spill`;
  `newt-core`: `ast`), so a struct change can no longer break a feature-gated test unseen (#2971).

### Fixed

- `plan_approval_turn` no longer fails under a narrow terminal: the child runs in its
  own session, so crossterm cannot read the test runner's PTY width (#2972).

## [0.8.3] — 2026-10-20

### Security

- `rustls-webpki` 0.103.16 and `webpki-roots` 1.0.10: certificate verification
  could accept distrusted intermediates (RUSTSEC-2026-0382), and the bundled
  roots trusted distrusted emSign intermediates (RUSTSEC-2026-0381) (#2968).

### Added

- `newt headless --dump-request FILE` writes the first provider request as a
  Markdown report — the system messages, every tool schema as sent with its
  size, and the totals — then exits before any inference. The same
  session-owned capture records each round's provider body in all four wire
  loops, summary sends included (#2937).

### Changed

- Tool descriptions state what each tool does and its arguments. Guidance a
  model only needs after a failure now lives in the result that failure
  returns: the capability-denied result names the exact `request_permissions`
  call, the timed-out result carries the literal `lifecycle action=build`
  call, and the `render_report` acknowledgement carries the correction rules.
  `find` no longer advertises its `code` alias (use `category=source`) or
  `show_size`; both are still accepted. For the measured 30-tool headless request,
  the serialized tool schemas drop from 26,296 to 19,057 characters (#2949).
- The READMEs of `newt-git`, `agent-toolchain` and `newt-tools` are short
  pointers: what the crate is, who uses it, where it sits and where it is
  heading. `newt-git`'s behaviour and grant rules moved unchanged to
  `docs/design/newt-git.md` (#2957).

### Fixed

- `--altitude coach` replaced the whole system-prompt addition with the coach
  identity, so coach mode silently lost AGENTS.md / CLAUDE.md, notes, the
  memory index and the project map. Altitude now replaces only the identity;
  project context is always appended, in its usual place before the
  `Workspace:` line (#2934).
- `--persona coder` sent the built-in identity twice, as the identity and
  again as the persona overlay (about 5 kB per request). `coder` is now seeded
  from `personas/coder.md`, a three-line placeholder. An installed `coder.md`
  that matches the old seed after trimming surrounding whitespace is migrated
  on the next start; other edits are preserved. The prompt builder no longer injects the default
  identity on its own when no soul provider is installed (#2935).

### Release/CI

- The native Git broker real tier also runs on pull requests that touch
  `newt-core`, `agent-toolchain`, `Cargo.lock` or its workflow, with a
  30-minute job timeout; before, only the weekly run and `v*` tags exercised
  it, so a break on `main` surfaced only at the next weekly run (#2947).
- The dock hub-restart test binds the old port once, straight after `close`,
  instead of polling it for up to five seconds; agent-mesh#156 makes `close`
  return only after the socket is released (#2946).

## [0.8.2] — 2026-10-18

### Security

- A cloned repository can no longer supply inference endpoints. A project's
  `.newt/backends/*.toml` and `.newt/dgx/*.toml` drop-ins are no longer merged
  (before, one could replace an operator backend of the same name, endpoint
  included); newt warns that they are ignored. `newt doctor` no longer parses
  or probes them with the operator's credentials, and a project's
  `.newt/providers/` presets no longer replace built-in or operator ones
  (#2929).
- A project config can no longer set `[context.semantic].embeddings_endpoint`,
  `intake.adjudicator` or `smart_harness.backend`, in any shape TOML accepts.
  Each names an endpoint that receives source text or a credential (#2930).

### Fixed

- Commit attribution credits the model that actually served each round, not
  the model the request named. With a router such as `openrouter/auto`, commits
  now name the routed model (#2936).
- `newt mcp import` respects the config locks it already holds instead of
  contending with itself, and migrates an old config before taking its
  snapshot (#2911).
- `newt mcp import` names each rejected server and never offers it a runnable
  command (#2912).
- Import, `newt doctor`, `newt auth` and `/mcp` share one readiness
  classification. It never resolves a secret or runs a command, follows the
  runtime's precedence between an explicit Authorization header and a saved
  OAuth login, and never tells a stdio server to run `newt auth` (#2913).
- A reply cut off at the output limit is recovered up to twice in a row
  instead of stopping the turn. A capped tool batch is never partly run: it is
  retried with a raised cap, or with guidance when no headroom is left, and
  truncated text is continued. A reasoning-only stop still ends the turn
  (#2874). On Anthropic the raised cap is bounded by the model card's new
  `output_ceiling_tokens` or the probed `max_tokens`, else the existing
  default; on every wire it is clamped to the context window when the window
  and input size are known (#2907).
- OpenAI-compatible streams accept a repeated finish chunk that only adds
  usage, as OpenRouter sends for some providers (#2908).

### Added

- Commits that land through `run_command` are reviewed when newt can read the
  repository's Git metadata: a deterministic check of newt's trailers and a
  leak scan, plus a model content review when the smart harness and its review
  budget are available. Up to 16 commits are checked per command, with model
  review for up to four. Findings are flagged in the tool result, never
  rejected (#2905).
- Groundwork, read but not yet acted on: an optional `[meter]` block on
  backends (#2909) and the `[inference] pin` policy for sovereign inference
  (#2927).

### Release/CI

- `cargo audit` accepts three `zip` advisories reached only through
  `candle-core`, which never calls the affected `extract()` (#656).

## [0.8.1] — 2026-10-14

### Added

- Each release now ships an SPDX 2.3 SBOM of the Rust dependency graph
  (`newt-agent-<tag>.spdx.json`), attested to the release binaries and attached
  to the GitHub Release. Every `release.yml` run, including a manual dry run,
  builds it as a workflow artifact.
- The repository is REUSE-compliant: `REUSE.toml` and `LICENSES/` declare the
  SPDX license of every file, and CI runs `reuse lint`.

### Security

- Bumps `rustls` to 0.23.46, which fixes RUSTSEC-2026-0346 through 0349. The
  fixes cover TLS secrets leaking through `Debug` output, early application
  data sent after an ECH rejection, a 1 GiB allocation from Brotli certificate
  decompression before authentication, and a classical key-exchange downgrade
  from an unauthenticated ServerHello (#2889).

### Fixed

- Commands run by `run_command` no longer inherit `NEWT_CONFIG_DIR` or
  `NEWT_CONFIG`. Your code under test, and any nested `newt`, now resolve their
  own configuration. To keep a config redirect in a nested `newt`, pass
  `--config-dir` explicitly (#2887).
- On Linux and macOS, a host-shell command that times out or is interrupted now
  kills its whole process group, not just the direct `bash`. Output already
  captured is kept, and a timeout carries a timed-out note. Descendants that
  leave the group can survive, and on Windows the `cmd` route still kills only
  `cmd.exe` (#2892).
- Context compaction no longer stalls on a slow summarizer. The summary request
  streams, so the timeout bounds the gap between frames rather than the whole
  generation; one attempt is still capped at five times the timeout (#2878).
- When compaction falls back to its static marker, the marker now keeps a
  digest of the removed work: touched files, and the commands run, with exit
  codes for failures. The newest entries survive if the digest has to be
  trimmed (#2878).
- When an unapproved plan from an earlier turn keeps the next turn read-only, the
  model is now told that a plan is awaiting approval. Before, it was told the
  operator had set a session mode (#2895).

### Release/CI

- CI now gates pull requests to `release/**` the same way it gates PRs to
  `main`, so backport PRs get full checks before merge (#2888).
- Every registry publish job now waits for every release gate, so a failing gate
  holds crates.io, npm and PyPI together (#2891). An npm trust/auth preflight is
  still to come (#2873).
- The release preflight fails when a published crate depends on a git
  dependency that is not on crates.io (#2871).
- Config tests pin `NEWT_CONFIG_DIR`, so they pass when run under newt
  (#2877).

## [0.8.0] — 2026-10-12

### Fixed — release blockers found by the first v0.8.0 publish run

- Native Git commits no longer fail when `/etc/gitconfig` exists as a regular
  file: held read roots now bind exact files as files (no-follow, regular-file
  only, no parent access) instead of as directories. CI now runs the native
  file-read-root proof on Linux and macOS, which the regular test job had
  skipped (#2865).
- Every workspace crate is now publishable to crates.io in dependency order.
  The `agent-harness` crate is published as **`newt-harness`** (the name
  `agent-harness` belongs to an unrelated project); Rust code still imports it
  as `agent_harness`. The test-only helpers `tests-common` and `tests-pty` stay
  unpublished (#2866).
- On Windows, `newt mcp import` again warns when a stdio server's bare command
  is not on `PATH` (it now tries the usual `.exe`/`.cmd`/`.bat`/`.com`
  extensions). The release-tier MCP import acceptance test now expects the
  SSRF refusal for its loopback review URL that agent-bridle 0.8.0-rc.5
  introduced; that weekly tier had been failing unnoticed since 2026-09-27.
- First run now honors an explicit `NEWT_DGX_OLLAMA_URL`: setup probes it
  first, so the config it writes points at that endpoint instead of
  localhost. Previously the written config silently overrode the variable.
  This also turns the newt-web dock E2E green again, after it had been red
  since 2026-08-23.

### Changed — plan approval defaults to yes

- Plan approval offers yes, no, then discuss, with `[Y/n/discuss]` guidance.
  Submitting a blank answer approves the displayed plan. Cancellation, exit,
  unavailable input, and closed or failed input keep the plan clamp in place.

### Fixed — the line after a permission frame, a clarification frame or a panel prints directly under the transcript

- A frame that was shifted above something holding the bottom rows used to
  be parked rows below the transcript, and when it closed the cursor stayed
  there: the next committed line landed near the bottom of the screen under
  a band of blank rows (seen live on 2026-10-06 and 2026-10-07). The tty
  arbiter now places those rows itself: `Terminal::lease_below_cursor`
  queries the cursor once, with stdin's other reader quiesced, leases the
  rows under it (scrolling the transcript by the deficit when the frame
  would not fit), hands them out blank, and erases exactly them and puts the
  cursor back when the lease drops. The permission modal, the clarification
  modal and every operator panel open on that lease as a `Fixed` viewport,
  with no cursor query inside ratatui and no cursor-relative erase of their
  own; a terminal that does not answer the query gets the bottom-anchored
  placement it had before, never a guessed row. A resize closes and re-opens
  a placed frame instead of ratatui's `resize`, whose `ESC[J` ran through
  the rows below.
- The live tool-output viewport (and the completed frame it becomes) now
  takes its rows from the same placement: one cursor query with the stdin
  watcher quiesced, the transcript scrolled by the deficit when the frame
  does not fit, rows painted at absolute positions and repainted in place
  on every chunk, and an erase of exactly those rows with the cursor
  returned to where the transcript ended. The cursor-relative `MoveUp`
  rewind that stranded rows when its count was wrong (a stale width, a
  stray line, a scroll) survives only for a frame whose width changed under
  it, where the terminal has reflowed it. A terminal that fails to answer
  the cursor query is not asked again for a minute, and gets no frame
  rather than a guessed one.

### Changed — a repeated plain `read_file` delivers the next unread page

- The second plain read of a long file still serves the whole-file outline
  once; a third identical read now advances to the first unread page instead
  of serving the same outline again. Measured on 2026-10-07, a model that
  never passed the offset the outline named re-read one file seven times
  after a failed edit and spent its last round-cap grace window on seven
  identical outlines. No refusal and nothing new for the model to learn: the
  read it already makes delivers the page.

### Fixed — the tool-round-cap handoff shows one plan step per line

- "Captured working state: Plan:" rendered its ✓/→/☐ steps as one wrapped
  paragraph on the styled surface, because the ledger's single newlines are
  Markdown soft breaks. The captured block now ends each line with a
  CommonMark hard break (two trailing spaces). The plain surface is visually
  unchanged, but its lines now carry those trailing spaces; the model-facing
  bytes are unchanged.

### Added — the operator sees what the model is doing, and approves its first plan

- The prose a model sends together with a tool call is now shown as `▹`
  rows above that batch's `⚙` headers, in a new themeable `narration` role
  (magenta by default), folded like tool output (the first `[tui]
  spill_lines` rows, the rest behind `/spill open N`), on every wire and on
  the piped path; it used to be replayed into history and shown to nobody. A tick of an
  existing plan shows as `step 3 of 7: …` instead of the whole `<plan>` block.
- Plan-before-act: under initiative `patient` or `measured` (the default),
  the first multi-step `update_plan` of an acting turn enters the Plan phase
  on the model's behalf and ends the turn at `Approve this plan? [y/N/discuss]`;
  later calls in that batch are clamped. `decisive` and `eager` set the plan
  silently; `/mode full-auto` approves without asking. The question is the
  same selection form a permission prompt uses (no / yes / discuss, `n` the
  default), and `discuss` opens one free-text follow-up fed back to the
  model; on a text-only surface `y`, `yes`, or a bare continuation (`go`,
  `do it`, `proceed`) approves. Approval seeds the implementing turn with
  the ledger plan when no draft was presented. Each plan asks once; the
  next task's plan asks again.
- A Plan turn whose multi-step plan was recorded this turn now hands off to
  the operator after one idle round instead of after the no-progress brake;
  and an exact repeat of a `use_skill` load is steered ("already in your
  context above") instead of re-serving the body — a 35B model re-loaded the
  same two skills 41 times in one measured turn.
- A long or multi-line tool-call detail (a `request_user_input` question, a
  script) now renders as a block under the tool name at the glyph margin
  instead of a hanging column, and a free-text question's modal says
  "question — type your answer" with no selection hints.
- A prompt whose asks open collaboratively ("let's …", "we should …") is
  classified Plan before the action needles; bare continuations ("let's go")
  and direct verbs ("let's commit this", "let's run the tests") still act.
  Both lists live in `DispositionLexicon` and the `[intake]` table.
- `[tui] narration_intent_line` (default false) appends one sentence asking
  the model to state its intent before each tool call, in the same reply as
  the call.
- Design: `docs/design/narration-and-plan-before-act.md`.

### Fixed — a governed commit is no longer refused in a default-permission Linux session (#2693)

- The native commit broker's own `git` re-dispatch (`NativeGitBroker`) minted
  under a scalar `Kernel` strength floor that demanded `Kernel` on every
  axis, including `exec`. Under Landlock a restricted `exec` axis can only
  ever report `Interceptor` (the loader-trampoline residual is a documented,
  permanent limitation, not a bug), so the dispatch refused unconditionally
  on every Linux host, and a governed commit could never land. It now mints
  under a new `ExecOrigin::BrokerMediated`, a per-axis floor
  (`agent_bridle::EnforcementFloor::CONFINED`) that keeps `fs`/`net` at
  `Kernel` (unchanged, fail-closed) while accepting `Interceptor` for `exec`
  — used only at this broker's two fixed-program re-dispatch sites, never by
  a raw model `run_command`. Recorded as a named deviation:
  `docs/security/ocap-deviations.md` § `native-git-broker-exec-floor`.

### Changed — prompt-draw readers no longer republish runtime settings (#2488)

- A hand edit to `config.toml` is no longer picked up by the next prompt
  draw; it takes effect where the session publishes settings on purpose.
  The edit-mode, gutter, footer, prompt-template and preview readers in
  `newt-tui/src/prompt.rs` now resolve without publishing the process-global
  runtime settings, so a prompt draw cannot rewrite what a running turn has
  already captured.

### Changed — tenacity split into tenacity and initiative (psyche effort dials, slice 1b)

- **Initiative (`patient` / `measured` (default) / `decisive` / `eager`) is
  the read-before-acting dial**: the read-only rounds before the nudge to
  edit, and whether `exit_plan_mode` must hand off to an edit
  (`decisive`/`eager`). It carries the per-model-family default
  (`[initiative.families]`) and takes `--initiative`, `/psyche initiative`,
  a persona's `initiative`, and a conversation pin. The rounds are config:
  `[initiative.rounds]`, built-in 12/3/2/1.
- **Tenacity is now `normal` (default) / `relentless`**: pursuit only.
  Explicit `relentless` still lifts the tool-round cap. Persona and config
  tenacity are gone; tenacity is set only by `--tenacity`, `/psyche tenacity`,
  a pin, or obsessive. `--tenacity relaxed|standard|insistent` is refused
  with the `--initiative` level that replaces it.
- **Behaviour changes.** The bottom level nudges after 12 read-only rounds
  (old `relaxed`: 6). `--obsessive` and `/psyche obsessive` no longer move
  initiative, leaving its nudge and plan-exit edit rule unchanged. The bundled
  `obsessive` persona retains its explicit `eager` initiative. The headless
  contract is `contract_version: "2"`: `effective_config`
  gains `initiative`, and `tenacity` reads `normal`/`relentless`.
- **Existing state migrates.** Persona files and the operator's own config
  are rewritten once on load (`tenacity` → `initiative`; relaxed → patient,
  standard → measured, insistent → decisive, relentless → eager; `[tenacity]`
  default/families → `[initiative]`); project, ambient, `/etc` and explicitly
  named configs are translated in memory with a warning. Conversation pins
  are rewritten when the store opens (an old `relentless` pin gains `eager`
  once). Old settings receipts still decode and verify.

### Changed — cognition levels renamed (psyche effort dials, slice 1a)

- **Cognition is now `zen` / `rational` / `thoughtful` (default) /
  `meticulous`**, replacing `glancing` / `pondering` / `deliberating` /
  `contemplating`. The `reasoning.effort` mapping (minimal … high) is
  unchanged, and so is the headless contract version. `--cognition` and
  `/psyche cognition` reject an old label and name its replacement.
- **Existing files are rewritten once, on load.** A persona whose front-matter
  names an old label is rewritten in place (only that value changes) and newt
  prints one line saying so. A conversation's pinned cognition is rewritten
  whenever the store opens, so a pin an older newt writes later is caught
  too. See
  [`docs/design/psyche-effort-dials.md`](docs/design/psyche-effort-dials.md).

### Fixed — a hosted model with a local family name is no longer priced as free (#2313)

- A model id starting with a local family name (qwen, llama, mistral,
  deepseek, …) is free only when the call was served locally: in-process, or
  an endpoint whose host the operator owns (`owned_hosts::inference_is_local`,
  now also the retry policy's locality rule). The same id at a hosted API
  (`deepseek-chat`) now shows `cost unknown`, not `free (local)`.
  `[pricing.overrides]` still wins in both directions. Known limit: a gateway
  on the operator's own network that proxies to a paid provider counts as
  local, so give it an override with the provider's real rate.

### Changed — inference usage is retained at the summarizer boundary; unpriced cost is unknown (#2313, PR 1)

- **`SummarizeFuture` now yields `(text, Option<TokenUsage>)`.** The external
  smart-harness auxiliary, the TUI HTTP compaction summarizer (Ollama and
  OpenAI shapes) and the embedded summarizer keep the usage their backend
  reported instead of discarding it while adapting the reply to text. Missing
  usage stays `None`. Recording it per attempt is PR 2.
- **Usage without a price renders `cost unknown`, not `free (local)`.** Only a
  confirmed zero rate (a known local model family, or an override) is free, and
  `cost_usd` stays omitted when unknown.

### Added — output allowance independent of cognition (#2312, PR 1)

- **`[[model_tuning]] output_allowance`** sets a per-model output-token
  allowance while cognition, thinking and sampling stay unchanged. The
  allowance is resolved once, with precedence explicit value > cognition table >
  wire default. The wire default is Anthropic's `NEWT_ANTHROPIC_MAX_TOKENS`,
  else 8192, and that env var now ranks lowest. The resolved value feeds the
  Chat Completions policy, the Responses budget state, the Ollama, Chat and
  Anthropic ceilings, and `initial_context_input_budget`. The cap is sent only
  where the endpoint declares it: cognition-capable Chat as `max_tokens`, and
  Anthropic, which requires the field. Elsewhere, including the Responses API,
  it is a local reserve only. Defaults are unchanged when the key is unset.
  Reporting the allowance in the solve contract is a follow-up.

### Added — smart harness: durable frames, host-validated adjudication, `newt frame` forensics (#2246, #2251, #2260, #2263)

- **`agent-frame` incubates here as a workspace leaf (#2246).** A unit's
  address is self-validating: its id is the id of its derivation, and
  `verify_unit` recomputes every claim from the source bytes. `Unit` and
  `Packet` admit foreign bytes only through `RawUnit`/`RawPacket` `TryFrom`.
  `newt frame explain|parents|verify|replay` inspects a frame directory and
  adds no capability the library lacks. ADR:
  [`docs/decisions/agent-frame-v0-monorepo.md`](docs/decisions/agent-frame-v0-monorepo.md).
- **`agent-harness` and `agent-harness-py` (#2260).** Host-controlled context
  projection, bounded navigation, exclusive run ownership (run-scoped OS locks,
  expected-head checks) and restoration over `agent-frame`, with no inference,
  HTTP, async, or terminal dependency; the PyO3 crate exposes the same
  admission boundaries to Python. Contract:
  [`docs/design/smart-harness-implementation.md`](docs/design/smart-harness-implementation.md)
  (D1–D13, each mapped to code and a named test).
- **`newt headless` classifies the final reply before it exits.** An answer is
  `status: completed`; a question is `awaiting_operator`. An exhausted
  narration rescue is `incomplete` in every mode (#2251); with
  `--smart-harness`, a narration-only final round is too (#2260). Both keep
  their bench row as `outcome: model_error`. The exit code reports invocation
  errors only. A completed status still does not verify the claimed work: the
  judge sees the reply, not its effects.
- **The auxiliary may share the primary model's origin (#2263).** D10's
  origin-independence assertion is reversed; the manifest records
  `shares_primary_origin` so runs stay comparable. Placement (`cpu`, `cuda`,
  …) is a declared label recorded verbatim with
  `placement_evidence: "operator-declared"`, never verified. The embedded
  auxiliary stays CPU-only and refuses any other declaration before loading
  assets.
- **Harbor runner grows a plain/smart A/B path (#2260).** `NEWT_BENCH_SMART`
  in `scripts/eval/harbor/newt_agent.py`, `smart-ab.sh`, and `cross-tab.py`
  grade both arms by the external verifier and tabulate false completions.
  Guide: [`docs/guide/smart-harness.md`](docs/guide/smart-harness.md).

### Changed — the denial journal is a chain, and `newt ocap denials` verifies it (#2085)

- **Denial records are content-addressed and linked.** `~/.newt/denial-journal.jsonl`
  had no address of any kind: a record could be edited, deleted or reordered and
  nothing could tell. Each record is now a `MerkleNode` whose parent is the
  previous record's `ContentId` — reusing `event_journal`'s chain machinery
  rather than copying its shape — with a head ref in `denial-journal.head`.
- **`newt ocap denials` reports integrity before evidence.** It re-derives the
  chain and prints either `chain: N record(s) verified, anchored to the stored
  head` or a `CHAIN BROKEN` block naming the record each break was found at.
  Removal from the *end* is only detectable against the head ref, and the
  command says so when there is none.
- **Migration:** a pre-chain journal is moved to `denial-journal.pre-chain` on
  the first chained append and a fresh chain starts. The old bytes are kept and
  the command points at them; they are not parsed by a second decode arm.

### Added — the content-addressable ratchet now counts journals that address NOTHING

- **The gate could only see a bad identity, never a missing one.**
  `content_addressable_ratchet.rs` counted hand-rolled digests and bare
  canonical decodes — both failures of *minting the wrong id*. The opposite
  and more common failure, minting none at all, was structurally invisible to
  it: `newt-core/src/denial_journal.rs` persists `DenialRecord` as JSON lines
  with zero occurrences of `ContentId`, `MerkleNode`, `content_addressable`,
  `blake3`, or `hash`, and every gate in the file was green on it. A human
  found it by reading the file. **That row has since been paid** — #2088
  moved `denial_journal` onto `event_journal`'s chain while this change was in
  flight — so the ratchet ships at 3 and its real-tree anchor is
  `flight_recorder`, with a standing assertion that `denial_journal` does not
  come back.
- **Journals are now enumerated in two tiers, each with a count that may only
  go DOWN.** A *journal* is a production source that appends a
  `serde_json::to_string` record to a handle opened with `.append(true)` —
  this repo's durable-evidence idiom. Tier 1 (**unaddressed**, 3):
  `flight_recorder`, `agentic/permissions`, `metrics`. Tier 2
  (**addressed but unchained**, 1): `settings_receipt`. `event_journal` is the
  one conformant journal. The monotone bound that matters is on their sum, so
  promoting a journal from tier 1 to tier 2 is allowed to raise tier 2 rather
  than being forbidden by it.
- **Built against the way an absence check fails, which is OPEN.** A scan for
  "files lacking X" passes trivially when it scans nothing, and anything that
  narrows the input makes a pass *more* likely. So the scan asserts it read
  something before it may report clean, a seeded fixture proves the detector
  detects (and discriminates in three other directions), a named test asserts
  the real `denial_journal` row is seen, and pointing the scan at an empty
  directory is a `#[should_panic]` test rather than a silent green.
- Both rows now read one walker: `sites_matching` (presence of a bad
  construct) and the journal scan (absence of a required one) share
  `production_sources`, so a directory exclusion cannot apply to one and not
  the other.

### Fixed — every interrupt press is acknowledged at press time (#2010)

- **Repeated Ctrl-C / Esc is heard, not absorbed.** The 2nd and Nth press used
  to set a `hard` flag whose only reader ran *after* the turn returned, to pick
  the wording of a note — so a repeat was indistinguishable from the first
  press until the turn yielded on its own. The interrupt acknowledgment in
  `newt_core::tty` is now a **press count** both surfaces (the classic watcher
  and the cockpit) bump on every press, and the spinner label renders it
  within a tick: `interrupting…` on the first, `interrupting… (×N heard —
  already stopping)` after. The `hard` flag is deleted: the first press already
  drops the in-flight request and any running tool future (`cancellable`), so a
  second press had nothing left to force — it is now advertised honestly.
- **Ctrl-D during a turn is answered, and the hint stops promising it.** The
  cockpit's status hint said `^D exit` while a turn ran, but a mid-turn exit
  key was dropped on the floor. The `^D exit` half is now idle-only (the same
  rule `^C` follows since #2006), and a mid-turn exit key earns a scrollback
  note saying where interrupt and exit actually live. Its during-turn
  *meaning* is unchanged — inert on the cockpit, half-page-down in the classic
  vi nav tier — pending the operator's call on escalation.

### Security — OCAP enforcement-floor (epic #749)

Hardening on the still-unreleased 0.8.0 line: closing the remaining OPEN
deviations in
[`docs/security/ocap-deviations.md`](docs/security/ocap-deviations.md) toward
*"zero deviations = full OCAP"*.

- **`noninteractive-launch-policy` closed** (#1620). Launch authority
  (`--disable-ocap`/`--yolo`, `--full-access`, `--unsafe-host-exec`) is now a
  typed, immutable value (`newt_core::launch_authority::LaunchAuthority`)
  resolved once at startup and frozen: deep libraries read the frozen value, so
  a `NEWT_*` authority env var that appears *after* startup can no longer widen
  a running process's authority. A source-inventory CI gate
  (`ocap_check.py`) forbids any deep `env::var` authority read outside the sole
  resolver. Register: 11 CLOSED / 4 OPEN.

### Changed — tenacity family attribution is card-evidence only (#1820)

- **Deliberate behavior loss.** Per-family `[tenacity]` defaults no longer
  attach by model-NAME matching. Previously a cardless model whose name merely
  contained a configured family key (e.g. model `qwen3-coder_30b` with
  `[tenacity.families] qwen3`) picked up that family's level by
  case-insensitive containment; now the family comes ONLY from typed
  resolved-card metadata (the route-gated capability decision feeding
  `tenacity::set_active_model_family`), and such a model falls to the
  configured `default` level. Opt back in by writing a drop-in model card that
  names the family. Names are labels, never evidence (#1818/#1819); a source
  ratchet (`newt-core/tests/tenacity_exact_family_ratchet.rs`) keeps the
  inference channel from returning.

### Added — splash-first startup, open provider roster, Hermes compatibility

- **Splash first, always a spinner.** The splash now precedes the first-run
  wizard (its menus roll underneath in normal scrollback after the splash
  drops) and always shows a spinner + status from the shared frame set, so a
  launch never looks hung. Background work starts at splash entry: configured
  boxes pre-warm the backend probe during the splash beat and session start
  consumes the in-flight result when the resolved endpoint still matches.
  Non-TTY / `--no-splash` paths are byte-identical to before.
- **Open hosted-provider roster.** The wizard's hosted door is now a
  filterable picker over a pure-data preset roster: OpenAI, Anthropic, Ollama
  Cloud, OpenRouter, NVIDIA NIM, Hugging Face router, Moonshot (Kimi),
  LM Studio (local, keyless), Venice.ai — plus operator drop-ins at
  `~/.newt/providers/*.{toml,yaml,yml}` (merge-by-name over the builtins).
  Unsupported presets (oauth auth, Bedrock mode, unroutable base URLs) stay
  visible as "(unavailable: reason)" rows. First-menu doors 1–2 unchanged;
  the hosted entries moved behind door 3 (scripted-setup note).
- **Hermes Agent compatibility.** Preset fields mirror Hermes
  `ProviderProfile` 1:1; the drop-in loader reads newt TOML AND Hermes YAML —
  including a full copied `~/.hermes/config.yaml` (`custom_providers:` blocks
  expand to presets; inline `api_key` values are NEVER loaded — export the
  env var or paste at setup, stored encrypted). `newt providers
  import-hermes` converts Hermes model-provider *plugins* (Python) to preset
  drop-ins via a whitelist literal-extractor that never executes plugin code;
  hook-bearing plugins are skipped with the reason printed. `newt providers
  list` shows the merged roster. See docs/provider-presets.md.

### Added — the unboxing workflow

- **First run opens the wizard immediately.** A fresh box (no config file AND
  no backend from any source — the new `Config::is_unconfigured()` provenance
  check) lands in the interactive wizard at a TTY; Esc/Ctrl-C falls back to
  localhost defaults and the session still starts. Non-TTY invocations keep
  the silent probe path byte-identical. The 10-second countdown is gone.
- **The wizard menu is now** local Ollama / another machine (auto-probe) /
  OpenAI / Anthropic / Ollama Cloud — the hosted rows are a pure-data preset
  table. **Breaking for scripts piping answers into interactive `newt setup`:**
  the old choice 2 (DGX flavour menu) and 3 (free-form remote URL) are
  subsumed by the auto-probing "another machine" door; `newt setup <target>
  --yes` remains the supported automation surface.
- **Engine fingerprinting + warm-model adoption.** Probes now tell llama.cpp
  and vLLM apart behind the shared OpenAI wire (`/props` → `/version` →
  `/models` load states) and report which models are loaded (`/api/ps`,
  llama.cpp load states, vLLM's resident model). Adoption prefers a WARM
  model over install order everywhere no explicit choice exists — session
  start, the wizard's Enter default, and probe write-backs (which now persist
  the fingerprinted `engine`).
- **Native Anthropic support, end to end.** `kind = "anthropic"` speaks
  `/v1/messages` with `x-api-key` + `anthropic-version` on every seam: the
  interactive agentic loop (SSE streaming, tool_use/tool_result round-trips,
  refusal/max_tokens/pause_turn semantics, 529-overloaded retries, cw-400
  compaction recovery), the ACP worker, crew dispatch, probing (`/v1/models`
  paginated), and `newt doctor`. `NEWT_ANTHROPIC_STREAM=off` disables
  streaming; `NEWT_ANTHROPIC_MAX_TOKENS` overrides the 8192 default.
- **Ollama Cloud.** The bearer token now reaches Ollama's native API
  everywhere (`/api/tags`, `/api/ps`, `/api/chat`), so `https://ollama.com`
  works as a first-class backend; probe auth failures on the Ollama side are
  classified ("check the bearer token") instead of "unsupported endpoint".
- **Tokens are encrypted at rest.** Keys pasted into setup are typed with
  echo off and stored as age ciphertext (`backends/<name>.token.age`) —
  blank passphrase = machine-local X25519 identity (transparent decryption,
  honestly key-beside-lock), passphrase = age scrypt with
  `NEWT_TOKEN_PASSPHRASE` for headless unlock (excluded from child-process
  environments). Legacy plaintext `.token` files keep working; `newt doctor`
  reports each backend's credential state. New dependency: `age` 0.11.
- **`/setup`** slash command (in-session `newt setup`), an agent-identity
  question at the end of the wizard, and hidden input for `newt setup`'s
  existing token prompts.
- **Build hygiene:** the compiled-in gila skill moved out of the repo-local
  `.newt/` into `newt-tui/assets/`, so moving a `.newt` dir aside (e.g. to
  rehearse unboxing) can never break `cargo build` again.

## [0.7.6] — 2026-07-31

### Benchmarks

- **Confined (OCAP-on) tb-30 baseline, digest-pinned.** Establishes the per-model
  confined scoreboard under a stricter, *honesty-classified* methodology: a run is
  scored only if the model made a real tool-call attempt on >=25/30 tasks
  (otherwise **quarantined**, not recorded), and each local score is pinned to the
  served GGUF sha256. Confined champions: ornith 36.7%, qwen3.6 26.7%,
  qwen3-coder 13.3%, kimi-linear 10.0%, glm-4.7-flash 3.3%. Three models
  (granite4.1, nemotron-3-nano canonical + bare) were quarantined for
  under-engagement (tracked in #1500). This is a *re-baseline under stricter
  measurement*, not a raw champion-defeat; tb-30 is a 30-task sample, so per-model
  numbers carry ~+/-10pp run-to-run variance.


### Security

- **Trust boundary on MCP secret resolution (#1301 review).** `${…}`
  interpolation and `{ env | file | cmd }` references now resolve host-side
  **only for newt-owned (TRUSTED) config** — `config.toml`'s `[[mcp_servers]]`
  and `~/.newt/mcp.toml`. A **discovered Claude/project overlay**
  (`~/.claude.json`, `<workspace>/.mcp.json`) is **UNTRUSTED**: its literal
  env/header values pass to the child **verbatim** (no interpolation, no
  `cmd:`/`file:` execution — the pre-#1301 behavior, which also restores
  Claude-overlay compatibility), and a structured `{ env | file | cmd }`
  reference is **rejected**. This closes a host-RCE / confinement bypass: a
  cloned repo's `.mcp.json` with `env = { Y = "${cmd:…}" }` (or a `{ cmd = … }`
  ref) can no longer run a command on the host, unconfined, at MCP connect.
  Provenance is stamped at discovery (`McpServerEntry::trust`); `newt mcp
  import` writes into `~/.newt/mcp.toml`, so an imported server is adopted as
  trusted by explicit operator gesture.
- **Conservative interpolation contract.** For trusted values, a `${…}`
  interpolates only when it is a known scheme (`${env:…}`/`${file:…}`/`${cmd:…}`)
  or a bare `${IDENT}`; any other `${…}` (`${VAR:-default}`, `${.field}`) passes
  through **verbatim** instead of hard-failing (fixes an upgrade regression on
  pre-existing configs). `$${` escapes a literal `${`. A recognized reference
  that resolves to nothing stays a loud error.
- **Redaction hardening.** `newt config`'s `to_redacted_toml` now also redacts
  credentials embedded in an MCP `url` (userinfo `user:pass@`, sensitive query
  params) and in `args` (`--token`/`--api-key`/… values). Interpolation errors
  (e.g. an unterminated `${`) no longer embed the raw value in the message.
- **`newt mcp import` correctness.** Import now checks name clashes against the
  full merged config: a name already defined in `config.toml` (which outranks
  `~/.newt/mcp.toml`) is a loud error instead of a silently-shadowed write. A
  plain `newt mcp import` always targets `~/.newt/mcp.toml`, never an ambient
  `./newt.toml` in the current directory.

### Added

- **Denial repair journal.** Confined `run_command` refusals are now appended
  to `~/.newt/denial-journal.jsonl` with a secret-redacted replay command,
  working directory, structured reason, and whether the refusal recurred after
  an operator grant. `newt ocap denials` folds repeated targets and presents
  them as policy review, shell/parser implementation work, or a broken
  grant-retry path. The journal is evidence only and is never read back into
  authority; set `NEWT_DENIAL_JOURNAL=off` to opt out.
- **`~/.newt/mcp.toml` + Claude-JSON import + secret references on MCP
  `env`/`headers` + scrybe.ai smart-install (#1301).** MCP config is now
  first-class and secret-safe:
  - **`~/.newt/mcp.toml`** — a dedicated newt-owned source (same
    `[[mcp_servers]]` schema as `config.toml`), discovered by
    `newt_core::mcp::discover` as a newt-owned layer ranked with `config.toml`
    `[[mcp_servers]]`, above the borrowed `~/.claude.json` / `<ws>/.mcp.json`
    overlays; missing/malformed is non-fatal. `newt mcp add|install|import`
    prefer it once it exists (else keep writing `config.toml`, #1291's
    behavior, honoring `--config`/`$NEWT_CONFIG`/`./newt.toml`/`--project`);
    `newt mcp list` attributes each row to its source (`newt mcp.toml`).
  - **`newt mcp import <path>` / `--from-claude`** — reads a Claude-Code
    `mcpServers` JSON (via `parse_claude_mcp`) and writes the equivalent
    `[[mcp_servers]]` TOML through the comment-preserving writer, breaking
    config out to `~/.newt/mcp.toml` (created if absent). Dedup-by-name:
    error on a clash by default, `--force` overwrites, `--merge` skips
    existing. Secret-bearing values (incl. Claude's `${VAR}`) import verbatim.
  - **Secret references on every `env` and `headers` value — both syntaxes.**
    A value is now a `SecretValue`: a plain string (`Literal`, backward-compatible
    with every existing config and with Claude JSON) or a `{ env | file | cmd }`
    table (`Ref`, the existing `SecretRef` scheme). In **trusted** (newt-owned)
    config a literal may embed `${...}` interpolation tokens —
    `${VAR}`/`${env:VAR}` (env), `${file:~/p}` (first non-empty line),
    `${cmd:vault kv get -field=token secret/x}` (command stdout — the Vault
    path) — with literal text around tokens preserved (see **Security** above
    for the trust boundary that gates this). A recognized but
    missing/empty reference is a hard error at spawn (never a silent empty).
    Resolution happens **host-side, wrapped in `Secret`**, right before the
    confined stdio child's env is built (`newt-mcp-client`) and the HTTP
    headers are built — never inside the confined child, never into newt's own
    process env. `newt config`'s `to_redacted_toml` redacts literal values
    (incl. `${cmd:…}` strings) and keeps `{ env|file|cmd }` references (they
    name a location, not a secret).
  - **`newt mcp install scrybe`** resolves the `scrybe-mcp-server` binary
    across `PATH` → `~/venv/bin` and registers it by **absolute** path (survives
    PATH changes); a missing bundled-scrybe binary is a clear error naming
    `pip install scrybe.ai` (a hint, never an auto-`pip`).

- **`newt mcp probe` — derive a server's registration by asking the server
  (#1292).** Probing is verify-and-enrich, never discovery-by-scanning: the
  operator names a stdio command or an `http(s)://` URL. A stdio candidate is
  spawned under the **shared confined probe leash** (`Config::mcp_probe_caveats`
  — doctor's policy, never `top()`; exec widened by exactly the probed
  command, #1256), trying the pure-data arg-spelling rules (`stdio`, none,
  `mcp`, `serve`; overridable via `mcp-probe-rules.toml`) when `--arg` is
  omitted. A URL is dialed as streamable-HTTP through the egress proxy with
  the `net` axis widened by exactly the typed host (#1267); non-loopback
  plain-http needs `--allow-http` and still warns, HTTP 401/403 reports "run
  `newt auth <name>`", and a rejected initialize is flagged as a likely
  legacy-SSE-only server. The report carries the server's self-reported
  identity (`newt-mcp-client` now captures the `initialize` result —
  serverInfo + instructions — instead of discarding it), tools, and the
  honest sandbox/net posture; `--json` is machine-readable. `--save` writes
  through the `newt mcp add` path; `--to-catalog` upserts a comment-preserving
  `mcp-catalog.toml` entry that `newt mcp install` can replay. Execution and
  writes confirm `[Y/n]` (`--yes` to skip; non-TTY fails closed).
- **`newt mcp` management verbs — no more hand-editing `[[mcp_servers]]`.**
  `newt mcp add <name> --command … [--arg …] [--transport stdio|sse|http]
  [--url …] [--env K=V] [--timeout-secs N]` and `newt mcp remove <name>` edit
  the same config file `Config::resolve()` reads as its base (`--config` >
  `$NEWT_CONFIG` > `./newt.toml` > user config; `--project` → the nearest
  ancestor `.newt/config.toml`) through pure, comment-preserving `toml_edit`
  writers — duplicate adds, absent removes, and an unreadable existing config
  error loudly (never rewriting a file that cannot be read back). `newt mcp list` renders the merged discovery view (newt config
  + Claude Code overlays) with per-row source attribution, flagging entries
  discovery would drop. `newt mcp install <name>` resolves a curated pure-data
  catalog (bundled `scrybe` entry; overridable via `~/.newt/mcp-catalog.toml`
  and project `.newt/mcp-catalog.toml` drop-ins, merged by name). Bare
  `newt mcp` still serves newt-as-an-MCP-server over stdio, unchanged.

## [0.7.3] — 2026-07-11

**Theme: release-pipeline repair.** v0.7.2's crates.io publish stage broke at
`newt-core` — its `newt-tuner` dependency (new in Step 19.6) was path-only
(no version requirement), which `cargo publish` rejects, and `newt-tuner` was
missing from the publish matrix entirely. Only `newt-skills`, `newt-data`, and
`plugins-protocol` reached crates.io at 0.7.2; the tag can't be reused, so
0.7.3 re-ships 0.7.2's content with the pipeline fixed. No functional changes.

### Fixed

- **`newt-tuner` now publishes** (#1091): inherits the workspace version,
  carries a `=` pin in the workspace dependency block, and sits in the publish
  matrix ahead of `newt-core`.
- **`check-publish-order` blind spot closed** (#1091): the pre-flight treated
  every `req == "*"` dependency as a stripped dev-dep; it now errors on
  path-only NORMAL/BUILD deps (a hard `cargo publish` failure), keeps
  version-pinned dev-deps in the ordering graph, and flags wildcard reqs
  pointing outside the workspace.

### Changed

- **Dependency refresh via the lock**: agent-mesh 0.6.3 (fail-closed
  causal-generation enforcement §9.1, proof-of-possession for external-pubkey
  certification §9.2, atomic 0600 UserKey creation) and agent-bridle 0.7.2 —
  both semver-compatible with the existing `"0.6"` / `"0.7"` pins.
- Stray top-level `newt-tuner/` scaffold removed; the crate README now lives
  in `crates/newt-tuner/` (#1092).

## [0.7.2] — 2026-07-11

**Theme: plans within plans — a durable multi-conversation workspace and the
#1030 roadmap tree, made portable as repo-owned data.** newt gains a real
notion of multiple conversations per workspace and an objective, git-grounded
roadmap it can drive node by node — then `/roadmap export`/`import` lift that
tree out of the per-machine store into a checked-in file.

### Added

- **Multi-conversation workspace (#1030).** Each `newt` process mints and claims
  its own conversation; a `live_owners` table enforces one live owner per
  conversation (unix `kill(pid,0)` / Windows `OpenProcess` liveness, a crashed
  owner's stale claim reclaimed on next attempt). New verbs: `/start [title]`,
  `/rename <title>`, `/end` (finalize & continue in place), and `/resume
  [query|n|id]` — an MRU list annotated `● live` / `○ open` / `✓ ended` with
  FTS5 search. Fresh-on-launch by default (no more auto-glomming onto a folder's
  latest transcript). (#1036–#1039)
- **The "Plans within Plans" roadmap tree (#1030).** A persisted `roadmaps`
  table holds a `Roadmap → Phase → Plan → Task` tree (a serialized `plan.rs`
  `Plan`); `conversations` gains thin nullable `roadmap_id`/`node_id` pointers
  (additive migration; the §6 hash chains still verify). `/roadmap`
  (`new`·`list`·`show`·`use`·`add`·`next`·`bind`·`done`·`eval`·`drive`) and
  `/tree` author and render it, with a DFS cursor and resume-to-cursor. (#1038,
  #1039)
- **Objective node evaluators (#1030).** A pure reducer decides done-ness from
  *objective* state, never self-report: Task = commit-on-branch + verify; Plan =
  children-done + verify; Phase = children-done + PR merged; Roadmap =
  children-done + CI green. Missing remote facts degrade to `Unsupported` — never
  a false `Done`. Local git truth via `newt-git`; forge/CI via `gh`. (#1040,
  #1043) Plus the headless **`TreeDriver`** (`/roadmap drive`): evaluate the
  cursor, ripple completion up the tree, halt at the first node that still needs
  work. (#1044)
- **Roadmap-as-code (#1082).** `/roadmap export [path]` / `import [path]`
  (default `.newt/roadmap.toml`) move the tree between the store and a checked-in
  file — the repo is the authority, the store a working copy; a fresh checkout
  bootstraps with one command.
- **Issue-close forge-fact eval gate (#1083).** `/roadmap issue <node> <#>` binds
  a node to the forge issue it realizes; `/roadmap eval` then additionally
  requires that issue **closed** before the node may be `Done` (a verdict input,
  never a direct `Done`), via `gh issue view`.
- **Personas & MCP.** A personal-assistant persona and a `/persona` switch verb,
  an MCP toolset connector, a headless persona loader + headless MCP persona, a
  `skills` field on `RoleProfile`, and the `gila` / `gila-personal-assistant`
  skills with untrusted-MCP-result wrapping. (#1045–#1058, #1021/#1042)
- **DGX.** An interactive vLLM model switcher (`newt dgx models`) and the DGX
  unboxing plan. (#1032, #1055)

### Fixed

- **Roadmap import could steal a roadmap across workspaces (#1086).** The
  `roadmaps` primary key is now composite `(id, workspace_key)` (with an
  idempotent, lossless rebuild migration), so an import of an id that exists
  under another workspace inserts a separate row instead of replacing it — the
  write path is now workspace-fenced like the read path. (#1087)
- **`pid_is_alive` liveness probe** gated its `libc::kill` call to unix and added
  a Windows `OpenProcess` path. (#1037)

## [0.7.1] — 2026-07-06

**Theme: harness-graded correctness, an honest shell-authority story, and
first-class OS installers.** Opens the 0.7.x line by adopting agent-bridle 0.7.1
wholesale (OCAP shell engine seam + carried coreutils) and shipping the
result-oracle evaluator.

### Added

- **Result-oracle evaluator (`output_matches`, epic #957).** newt-eval can now
  grade *what a program prints*, not just its diff. A case declares
  `expected_output` + an `[output_match]` run command; the oracle executes it and
  compares stdout through a pure-data **normalization pipeline** (`trim`,
  `collapse_whitespace`, `trailing_newline`, `regex_extract`, `numeric_tolerance`
  with `epsilon`). Behind an injected `CommandRunner` seam: mocked in the per-PR
  unit tier, real `SubprocessRunner` (hard timeout, honest "runtime not found")
  in a new weekly/release tier (`output-oracle-real.yml`). Opt-in per case; the
  graded-code trust boundary is documented (see #887). (#958, #959, #960)
- **Selectable `run_command` shell engine** — `safe-subset` / `host` / `brush`
  behind the agent-bridle ADR-0005 D2 seam; `--full-access` auto-selects `host`
  (`brush` on Windows for internal-tooling compatibility). Carried coreutils are
  enabled cross-platform via dispatch-capable binaries. (#868, #951)
- **OS installers.** brew formula, Chocolatey `.nupkg`, RPM, and DEB packages of
  the `newt` + `newt-mcp-server` binaries, built in the release workflow and
  attached to the GitHub release.

### Changed

- **`--full-access` prose reworked** (#926). The help text now states plainly
  that `--full-access` lifts the permission preset but is a *distinct* switch from
  `--yolo` (the shell still honors the active exec floor), and that it does not by
  itself grant Codex/Claude-Code-style ambient authority. `newt doctor` explains
  engine selection.
- **`gather_code_files` honors the language-pack extension allowlist** instead of
  a hardcoded `rs`/`py` filter (#956).

### Deferred

- Async TUI steering + live command output + Ctrl+T transcript (#952) → 0.7.2.

## [Unreleased] — targeting 0.6.9

**Theme: the crew / team / overseer orchestration stack + honest, attenuating
authority.** A conversational overseer plans, composes a roster, dispatches crews
per step, and reviews — under capability leashes that only ever *attenuate*.

### Added — multi-LLM orchestration (`newt-scheduler`, ROADMAP Phase 23)

- **crew / panel / team / roster** — `run_crew` (role-routing loop, #425), `run_panel`
  (N decorrelated voices, verify-gate each, anti-groupthink, #468), `run_team` (a lead
  decomposes a goal → a crew per subtask, per-subtask verify, #474/#477), and the
  `compose_roster` composer (survey live models → propose role→model with a rationale,
  #480).
- **hosted-LLM dispatch** — `BackendKind::Openai` over `/v1/chat/completions` + bearer
  `api_key`, so crews/teams run on a hosted model, not just local Ollama (#478).
- **agent-callable crew/team tools** — the async `CrewRunner` trait + `compose_roster`
  / `crew` tools behind the `NEWT_TEAM` toggle; `LocalCrewRunner` injected into the
  scheduler-free TUI loop (the inversion: newt-cli owns the scheduler) (#479/#482/#484).
- **verified work lands as a git branch** — a passing crew commits to a `crew/<id>`
  branch in the shared object store (review/merge with the embedded `git` tool);
  unverified work is isolated and discarded (#489).
- **per-member fs_write leash** — `run_crew`/`run_team` enforce `Caveats` at the apply
  step: a member's out-of-leash edits are refused (attenuation, never amplify) (#494).
- **crew step-up authority (23.2)** — `crew_attest` decision surface (`crew_step_up_policy`
  + `crew_authz → {Allow, NeedsAttest}`, #508) wired onto the live dispatch path:
  `LocalCrewRunner` consults it before any effect, so a crew/team dispatch (an *amplify*,
  §7.5) is held for a human attestation (#517). Structure now — the `/team` enable maps to
  `Presence::Prompt`, so it allows today; real passkey teeth arrive with BOOT (#472).
- **MCP git dev-kit** — a `git` tool on `newt-mcp-server`, so any MCP client can drive
  a full coder out-of-band (#469).
- **tiered verify gate** — `VerifyTier` + one honest cap-exit banner (#470).
- **architecture doc** — `docs/design/crew-swarm-overseer.md`; ROADMAP Phase 23.

### Changed — dependencies

- **agent-bridle `[patch.crates-io]` advanced `feat/stub-shell` →
  `feat/step-up-decision-mvp`** (newt#497): the agent-bridle branch that **actually
  carries** the human-presence `step_up` Gate (agent-bridle#24) ROADMAP 23.2 builds
  on, and is brush-free (crates.io-safe). `feat/stub-shell` *and*
  `brush-stub/publish-unblock` both lack `step_up`; `main` has it but carries the real
  brush shell (dev-only, forbidden by the CI stub guard, so the pin can't sit there).
  The `just shell-stub`/`shell-real` toggle now targets this branch. **Interim
  (Path B)** — it's a feature branch; revisit before release; the canonical fix is
  folding `step_up` into the durable stub branch `feat/stub-shell`. Full workspace
  green, no API drift.

### Fixed

- **backendless config** no longer re-grows a synthesized `ollama` backend when only
  per-file drop-ins are present; amber harness notices (#492, recovering a regression
  the #473 squash dropped).
- **flaky pre-push gate** (#516, closing the primary cause of #507) — the cw-400 recovery
  test swapped the process-global `$HOME` to isolate the probe cache, racing ~20
  HOME-reading tests (intermittent EACCES under the workspace-wide instrumented run). The
  cache now redirects via a `#[cfg(test)]` thread-local, touching no global state. Residual
  `set_var`/`getenv` test-isolation work is tracked in #514 (the CLAUDE.md testing tiers).

### Release action when cutting 0.6.9

- Bump `[workspace.package] version` 0.6.8 → 0.6.9.
- The `[patch.crates-io]` agent-bridle block is still **git-pinned** (`branch =
  "feat/step-up-decision-mvp"` — a **feature branch**, so the most interim of the
  pins). When agent-bridle 0.1.0 is indexed on crates.io, drop the block and
  `cargo update -p agent-bridle` (agent-bridle#20). **Decide before release (Path B is
  interim):** fold `step_up` into the durable stub branch `feat/stub-shell` (the
  canonical fix) and revert the convention. Do **not** revert the pin to
  `feat/stub-shell` as-is (it lacks `step_up`).

## [0.6.8] — 2026-06-14

**Theme: an honest, measurable, family-aware harness.** This release turns the
harness from something we *tuned by hand* into something we can *measure* — and
the first measurement (below) is the milestone: the "fabricate an entire API
surface under context overflow" failure is **model-family-specific, not
structural**. That reframes the project's goal as a harness that adapts its
support per model family.

### Milestone result

- **Cross-family confabulation finding** (`docs/findings/2026-06-14-cross-family-confabulation.md`).
  Driving the identical "one Python example per PyO3 crate" task through the new
  ground-truth rig: **both nemotron models fabricate the entire import surface
  (score 0.0)** while **`qwen3-coder:30b` resolves it correctly (1.0)** — same
  harness, same corpus, same prompt. Evidence that newt's *support harness*
  should be tuned per family. Seeds the paper *"Newt-agent: an agent for Nemotron."*

### Added — the verify / measurement program (#332, #75)

- **Verify oracle** (`newt-core::symbols`): a language-agnostic symbol index with
  `resolve`/`classify` and a two-stage *not-built* vs *fabricated* discriminator;
  **Python and Rust adapters** (general-first). Catches the fabricated-reference
  class a blind `py_compile` cannot see (#339, #341).
- **`python_imports` evaluator** + **`newt-eval score`**: score any workspace's
  Python output against a declared module surface, standalone of the case fixture
  framework (#340, #342).
- **Ground-truth stress rig** (`docs/testing/results/scripts/`): `pack_pyo3_corpus.sh`
  (assemble N PyO3 crates into a working-set corpus — the overflow knob) +
  `rig_pyo3_examples.sh` (snapshot → drive newt headless → score → scorecard, with
  a DGX-free dry-run) (#343, #344).
- **Canonical `Plan`/`Subtask` serde struct** (`newt-core::plan`): one shared
  source of truth for `/plan` and the swarm scheduler — fragment-valid,
  default-deny `caveat_policy`, resumable status/result (#338).
- **Agent commit identity** (`.newt/agent-identity.toml` + `newt identity`):
  configurable per-agent committer (`newt-agent[bot]` default), secrets-by-reference,
  never inline (#329).
- **Progressive-disclosure memory** (`memory_fetch` + budgeted index) — the #319
  follow-through (#328).
- **#319 re-read breadcrumb**: summarized file reads are no longer silently
  hallucinated — compression names the dropped files and instructs a re-read (#321).

### Added — memory, recall & continuity (Phases 17–19)

- SQLite conversation store with §6 causal ordering; one-time JSON import (#261, #265).
- FTS5 recall index + `recall`/`save_note` tools + memory nudge (#268, #271, #262).
- Compression v2 — *summarize, don't discard* — structural prune, continuity
  restore, `/compress` + anti-thrash visibility (#267, #251, #275, #280).
- Auto-resume, `--ephemeral`, `NEWT_CONVERSATION_ID`; tool-event + token-usage
  recording (#273, #272).
- Write-time security scan for agent notes; NoteStore v2 (#259, #250).

### Added — self-tuning (Phase 20) & data co-pilot (Phase 21)

- Model self-tuning from observed usage + active `/probe` capability discovery —
  the seed of a per-family auto-tuner (#313, #320).
- `newt-data` engine (SQLite EDA), `newt-mcp-data` server, PyO3 `newt_data`
  submodule, live Jupyter-kernel co-pilot, notebook persistence, dataframe
  introspection (#326, #327, #330, #331, #333, #336).

### Added — platform

- Agentic loop extracted to `newt-core::agentic` (reusable beyond the TUI) (#253).
- `AGENTS.md`/`CLAUDE.md` loaded into the system prompt (#242).
- Streamable-HTTP MCP transport (#241); OpenAI provider plugin (#252).
- Personas / `RoleProfile`; named permission presets + `/mode` (authority floor);
  reusable cowork turn-driver (#227, #312, #310).
- Project-local `.newt/config.toml` overrides; per-session plan files (#236, #239).
- ADR: plain-scroller TUI, amphibious by design (#304).

### Fixed

- Context-window: first-turn requests respect the `num_ctx` ceiling; graceful
  400 recovery; trailing-group protection survives interleaved messages (#284,
  #235, #295).
- Dev/release: `install-hooks` rewrites pushes to HTTPS + drains stdin;
  topological publish order + pre-flight check; lockfile dep sync (#286, #287, #296).
- Test deflaking: mDNS announce window, mock-plugin ETXTBSY race (#293, #290).

### Notes for packagers

- All internal `newt-*` crates inherit `version.workspace = true`; the `newt-mesh`
  sub-workspace is versioned in lockstep.
- crates.io publish requires the agent-bridle **stub-shell** toggle (`just
  shell-stub`); `main`/release must not carry the brush git dep.

Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 14:48 EST | Date: 2026-12-29
